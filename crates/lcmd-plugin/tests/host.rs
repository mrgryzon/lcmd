//! The host (`lcmd-plugin-host`) with real processes: the test plugin in Rust
//! (`test_plugin/main.rs`) and the one in Python (`tests/python/`).

mod support;

use std::collections::BTreeSet;
use std::io::{self, Read as _};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lcmd_plugin_host::protocol::frame::{self, FrameKind};
use lcmd_plugin_host::protocol::message::{PasswordParams, stream_byte};
use lcmd_plugin_host::protocol::{ErrorCode, ErrorReply};
use lcmd_plugin_host::{Callbacks, Event, NoCallbacks, PluginError, PluginHost, Problem};
use lcmd_vfs::CancelToken;
use lcmd_vfs::secret::Password;
use serde_json::{Value, json};
use support::{Fixture, PYTHON, RUST, call, eventually, manifest, pid, runs};

fn open(host: &PluginHost, id: &str, method: &str, params: Value) -> lcmd_plugin_host::Call {
    host.open(
        id,
        method,
        params,
        Arc::new(NoCallbacks),
        &CancelToken::default(),
    )
    .unwrap()
}

fn problem<T: std::fmt::Debug>(result: Result<T, PluginError>) -> Problem {
    result.unwrap_err().problem
}

#[test]
fn a_plugin_answers_and_keeps_running() {
    let fixture = Fixture::new();
    for id in fixture.both() {
        let host = fixture.host();
        assert!(!host.status(id).running);
        let value = json!({"a": [1, 2.5, null, "zażółć \u{1f600}"], "b": {}});
        assert_eq!(call(&host, id, "echo", value.clone()).unwrap(), value);
        assert!(host.status(id).running);
        let first = pid(&host, id);
        assert_eq!(pid(&host, id), first);
        assert_eq!(
            problem(call(&host, id, "test.nothing", json!({}))),
            Problem::Reply(ErrorReply::new(ErrorCode::UnknownMethod, "unknown method"))
        );
        // Its text is made safe to show.
        let error = call(&host, id, "test.fail", json!({})).unwrap_err();
        assert_eq!(error.code(), Some(ErrorCode::NotFound));
        assert_eq!(error.to_string(), "Plugin “Test”: no such thing");
        assert_eq!(pid(&host, id), first);
        assert_eq!(host.status(id).last_error, None);
    }
}

/// Checks the next data of a test stream; `false` after its result.
fn check_stream(call: &mut lcmd_plugin_host::Call, position: &mut u64) -> bool {
    match call.next_event().unwrap() {
        Some(Event::Data(bytes)) => {
            for byte in bytes {
                assert_eq!(byte, stream_byte(*position), "at {position}");
                *position += 1;
            }
            true
        }
        Some(Event::DataEnd) => true,
        Some(Event::Done(value)) => {
            assert_eq!(value, json!({ "size": *position }));
            false
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn two_streams_at_once_and_a_reader_that_does_not_read() {
    const SIZE: u64 = 3_000_001;
    let fixture = Fixture::new();
    for id in fixture.both() {
        let host = fixture.host();
        let mut stalled = open(&host, id, "stream", json!({ "size": SIZE }));
        // Both run although nobody reads the first.
        let mut a = open(&host, id, "stream", json!({ "size": SIZE }));
        let mut b = open(&host, id, "stream", json!({ "size": SIZE }));
        let (mut at_a, mut at_b) = (0, 0);
        let (mut more_a, mut more_b) = (true, true);
        while more_a || more_b {
            more_a = more_a && check_stream(&mut a, &mut at_a);
            more_b = more_b && check_stream(&mut b, &mut at_b);
        }
        assert_eq!((at_a, at_b), (SIZE, SIZE));
        assert_eq!(call(&host, id, "echo", json!(1)).unwrap(), json!(1));
        let mut at = 0;
        while check_stream(&mut stalled, &mut at) {}
        assert_eq!(at, SIZE);

        let mut reader = open(&host, id, "stream", json!({ "size": SIZE })).into_reader();
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes.len() as u64, SIZE);
        assert_eq!(reader.result(), Some(&json!({ "size": SIZE })));
    }
}

#[test]
fn data_goes_to_the_plugin_and_long_lists_come_in_parts() {
    let fixture = Fixture::new();
    for id in fixture.both() {
        let host = fixture.host();
        let mut upload = open(&host, id, "test.upload", json!({}));
        let chunk = vec![3; 700_000];
        for _ in 0..4 {
            upload.send(&chunk).unwrap();
        }
        upload.finish_input().unwrap();
        assert_eq!(
            upload.result().unwrap(),
            json!({ "size": 2_800_000, "sum": 8_400_000 })
        );

        let mut list = open(&host, id, "test.list", json!({ "count": 2500 }));
        let mut count = 0;
        while let Some(event) = list.next_event().unwrap() {
            if let Event::Partial(value) = event {
                assert_eq!(value[0], json!(count));
                count += 1;
            }
        }
        assert_eq!(count, 2500);
    }
}

#[test]
fn many_requests_at_once_all_get_their_own_answer() {
    let fixture = Fixture::new();
    let id = fixture.both().pop().unwrap();
    let host = fixture.host();
    std::thread::scope(|scope| {
        for thread in 0..50 {
            let host = &host;
            scope.spawn(move || {
                for number in 0..5 {
                    let value = json!([thread, number]);
                    assert_eq!(call(host, id, "echo", value.clone()).unwrap(), value);
                }
            });
        }
    });
}

#[test]
fn an_answer_to_the_handshake_that_does_not_fit_is_final() {
    for (argument, text) in [
        ("--wrong-id", "id \"other\""),
        ("--wrong-version", "version \"2.0\""),
        ("--wrong-kinds", "provides []"),
    ] {
        let fixture = Fixture::new();
        fixture.rust(&[argument]);
        let host = fixture.host();
        match problem(call(&host, RUST, "echo", json!(1))) {
            Problem::Handshake(reason) => assert!(reason.contains(text), "{reason}"),
            other => panic!("{other:?}"),
        }
        assert!(host.status(RUST).gave_up);
        assert!(matches!(
            problem(call(&host, RUST, "echo", json!(1))),
            Problem::GaveUp(last) if matches!(*last, Problem::Handshake(_))
        ));
        // Repaired on disk.
        fixture.rust(&[]);
        host.rescan();
        assert_eq!(call(&host, RUST, "echo", json!(1)).unwrap(), json!(1));
    }
}

/// The plugin answers, from another process than `first`.
#[track_caller]
fn started_anew(host: &PluginHost, id: &str, first: u64) {
    let now = pid(host, id);
    // Windows soon gives the number of a process that ended to a new one.
    if !cfg!(windows) {
        assert_ne!(now, first);
    }
}

#[test]
fn a_crash_fails_every_open_request_and_the_next_one_starts_it_again() {
    let fixture = Fixture::new();
    for id in fixture.both() {
        let host = fixture.host();
        let first = pid(&host, id);
        let mut other = open(&host, id, "test.wait", json!({}));
        let error = call(&host, id, "test.crash", json!({})).unwrap_err();
        assert_eq!(error.problem, Problem::Ended(Some(3)));
        assert_eq!(error.output, "about to crash");
        assert!(error.to_string().contains("“Test”"));
        assert_eq!(problem(other.next_event()), Problem::Ended(Some(3)));
        // It stays an error, never the end of the answer.
        assert_eq!(problem(other.next_event()), Problem::Ended(Some(3)));
        assert_eq!(host.status(id).last_error, Some(error));
        started_anew(&host, id, first);
        assert!(!runs(first));
    }
}

#[test]
fn a_crash_loop_has_growing_pauses_and_an_end() {
    let fixture = Fixture::new();
    fixture.rust(&["--crash"]);
    let mut options = fixture.options();
    options.times.pause = Duration::from_millis(20);
    options.failure_limit = 4;
    let host = PluginHost::new(options);
    let begin = Instant::now();
    for _ in 0..4 {
        assert!(!host.status(RUST).gave_up);
        let error = call(&host, RUST, "echo", json!(1)).unwrap_err();
        assert_eq!(error.problem, Problem::Ended(Some(7)));
        assert_eq!(error.output, "no luck today");
    }
    // 20, 40 and 80 ms.
    assert!(begin.elapsed() >= Duration::from_millis(140));
    let error = call(&host, RUST, "echo", json!(1)).unwrap_err();
    assert_eq!(
        error.problem,
        Problem::GaveUp(Box::new(Problem::Ended(Some(7))))
    );
    assert_eq!(error.output, "no luck today");
    host.retry(RUST);
    assert_eq!(
        problem(call(&host, RUST, "echo", json!(1))),
        Problem::Ended(Some(7))
    );
}

#[test]
fn a_plugin_that_only_shakes_hands_is_not_started_for_ever() {
    let fixture = Fixture::new();
    fixture.rust(&["--leave"]);
    let mut options = fixture.options();
    options.times.pause = Duration::from_millis(1);
    let host = PluginHost::new(options);
    eventually("giving up", || {
        call(&host, RUST, "echo", json!(1)).unwrap_err();
        host.status(RUST).gave_up
    });
}

#[test]
fn a_pause_can_be_cancelled() {
    let fixture = Fixture::new();
    fixture.rust(&["--crash"]);
    let mut options = fixture.options();
    options.times.pause = Duration::from_secs(3600);
    options.times.pause_limit = Duration::from_secs(3600);
    let host = PluginHost::new(options);
    call(&host, RUST, "echo", json!(1)).unwrap_err();
    let cancel = CancelToken::default();
    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| host.call(RUST, "echo", json!(1), &cancel));
        cancel.cancel();
        assert_eq!(problem(waiting.join().unwrap()), Problem::Cancelled);
    });
}

#[test]
fn silence_has_a_limit() {
    let fixture = Fixture::new();
    fixture.rust(&["--silent"]);
    let mut options = fixture.options();
    options.times.start = Duration::from_millis(100);
    let host = PluginHost::new(options);
    assert_eq!(
        problem(call(&host, RUST, "echo", json!(1))),
        Problem::TimedOut
    );

    let fixture = Fixture::new();
    fixture.rust(&[]);
    let mut options = fixture.options();
    options.times.reply = Duration::from_millis(100);
    options.times.cancel = Duration::from_millis(50);
    let host = PluginHost::new(options);
    // One that reacts to the cancelling goes on.
    let first = pid(&host, RUST);
    assert_eq!(
        problem(call(&host, RUST, "test.wait", json!({}))),
        Problem::TimedOut
    );
    // One that does not is ended.
    assert_eq!(
        problem(call(&host, RUST, "test.hang", json!({}))),
        Problem::TimedOut
    );
    eventually("the end of the hanging plugin", || !runs(first));
    eventually("the note of the failure", || {
        host.status(RUST)
            .last_error
            .is_some_and(|error| error.problem == Problem::TimedOut)
    });
    started_anew(&host, RUST, first);
}

#[test]
fn progress_is_a_sign_of_life() {
    let fixture = Fixture::new();
    fixture.rust(&[]);
    let mut options = fixture.options();
    options.times.reply = Duration::from_secs(1);
    let host = PluginHost::new(options);
    let mut call = open(
        &host,
        RUST,
        "test.slow",
        json!({ "steps": 6, "pause": 250 }),
    );
    let mut seen = 0;
    loop {
        match call.next_event().unwrap() {
            Some(Event::Progress(progress)) => {
                assert_eq!(progress.message.as_deref(), Some("ab"));
                seen += 1;
            }
            Some(Event::Done(_)) => break,
            other => panic!("{other:?}"),
        }
    }
    assert!(seen > 0);
}

#[test]
fn cancelling_reaches_the_plugin() {
    let fixture = Fixture::new();
    for id in fixture.both() {
        let host = fixture.host();
        let first = pid(&host, id);
        let cancel = CancelToken::default();
        let mut call = host
            .open(id, "test.wait", json!({}), Arc::new(NoCallbacks), &cancel)
            .unwrap();
        cancel.cancel();
        assert_eq!(problem(call.next_event()), Problem::Cancelled);
        // Dropping a request cancels it, also one whose data is on its way.
        drop(open(&host, id, "test.wait", json!({})));
        let mut stream = open(&host, id, "stream", json!({ "size": 5_000_000 }));
        stream.next_event().unwrap();
        drop(stream);
        assert_eq!(pid(&host, id), first);
    }
}

/// Answers to requests that were given up cross with the end: they must not
/// look like a fault, for which the plugin would be killed before it cleaned up.
#[test]
fn a_plugin_ends_in_peace_when_its_last_answers_come_late() {
    let folder = lcmd_vfs::temp::dir("lcmd-farewell").unwrap();
    for round in 0..40 {
        let file = folder.path().join(round.to_string());
        let fixture = Fixture::new();
        fixture.rust(&[&format!("--farewell={}", file.display())]);
        let host = fixture.host();
        let given_up: Vec<_> = (0..4)
            .map(|_| open(&host, RUST, "test.wait", json!({})))
            .collect();
        drop(given_up);
        host.shutdown();
        assert!(file.exists(), "killed in round {round}");
    }
}

#[test]
fn a_plugin_that_ignores_cancelling_is_ended() {
    let fixture = Fixture::new();
    fixture.rust(&[]);
    let mut options = fixture.options();
    options.times.cancel = Duration::from_millis(50);
    options.failure_limit = 1;
    let host = PluginHost::new(options);
    let first = pid(&host, RUST);
    let mut other = open(&host, RUST, "test.wait", json!({}));
    let mut hanging = open(&host, RUST, "test.hang", json!({}));
    // Its progress: it is at work, past the last look at the cancelling.
    hanging.next_event().unwrap();
    drop(hanging);
    assert_eq!(problem(other.next_event()), Problem::Killed);
    // The user's cancelling does not count as a failure of the plugin.
    started_anew(&host, RUST, first);
    assert!(!runs(first));
}

/// Callbacks that keep the host alive, as those of lcmd do.
struct Holder(#[allow(dead_code)] Arc<PluginHost>);

impl Callbacks for Holder {}

/// The host ends its plugins when the last reference to it goes, also when that
/// is in the callbacks of a request that the host itself drops.
#[test]
fn a_host_that_goes_with_a_request_ends_its_plugin() {
    for answered in [false, true] {
        let fixture = Fixture::new();
        fixture.rust(&[]);
        let host = Arc::new(fixture.host());
        let plugin = pid(&host, RUST);
        let method = if answered { "echo" } else { "test.wait" };
        let call = host
            .open(
                RUST,
                method,
                json!({}),
                Arc::new(Holder(Arc::clone(&host))),
                &CancelToken::default(),
            )
            .unwrap();
        if answered {
            eventually("the answer", || call.is_answered());
        }
        let kept = Arc::downgrade(&host);
        drop(host);
        // Given up before its answer, the request is dropped by the thread that
        // reads it; with its answer there, by this call, on a thread of its own
        // so that a hang fails the test.
        let dropping = std::thread::spawn(move || drop(call));
        eventually("the call is dropped", || dropping.is_finished());
        eventually("the host is gone", || kept.strong_count() == 0);
        eventually("the plugin ends", || !runs(plugin));
    }
}

fn raw(kind: FrameKind, id: u32, payload: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    frame::write_frame(&mut bytes, kind, id, payload).unwrap();
    bytes
}

fn message(id: u32, value: &Value) -> Vec<u8> {
    raw(FrameKind::Message, id, value.to_string().as_bytes())
}

/// Name, bytes the plugin writes, and a part of the reason lcmd gives.
type Case = (&'static str, Vec<u8>, &'static str);

#[allow(clippy::too_many_lines)]
fn broken_frames() -> Vec<Case> {
    // The request that makes the plugin write is number 2 (1 is the handshake).
    let asks = |count: u32, parent: u32| -> Vec<u8> {
        (0..count)
            .flat_map(|index| {
                message(
                    0x8000_0000 + index,
                    &json!({"type": "request", "method": "password", "for": parent}),
                )
            })
            .collect()
    };
    let result = json!({"type": "result", "result": 1});
    let window: Vec<u8> = (0..5)
        .flat_map(|_| raw(FrameKind::Data, 2, &vec![0; frame::MAX_DATA]))
        .collect();
    vec![
        (
            "message too long",
            b"\x01\0\x10\0\x01\x02\0\0\0".to_vec(),
            "not a frame",
        ),
        (
            "data too long",
            b"\x01\0\x04\0\x02\x02\0\0\0".to_vec(),
            "not a frame",
        ),
        (
            "huge",
            b"\xff\xff\xff\xff\x01\x02\0\0\0".to_vec(),
            "not a frame",
        ),
        (
            "empty data",
            b"\0\0\0\0\x02\x02\0\0\0".to_vec(),
            "not a frame",
        ),
        (
            "end with payload",
            b"\x01\0\0\0\x03\x02\0\0\0x".to_vec(),
            "not a frame",
        ),
        (
            "unknown kind",
            b"\x01\0\0\0\x09\x02\0\0\0x".to_vec(),
            "not a frame",
        ),
        (
            "no JSON",
            raw(FrameKind::Message, 2, b"hello"),
            "invalid message",
        ),
        (
            "not UTF-8",
            raw(FrameKind::Message, 2, b"{\"type\":\"\xff\"}"),
            "invalid message",
        ),
        (
            "deep",
            raw(FrameKind::Message, 2, &[b'['; 100_000]),
            "invalid message",
        ),
        (
            "unknown type",
            message(2, &json!({"type": "hug"})),
            "invalid message",
        ),
        ("request 0", message(0, &result), "not open"),
        ("another request", message(77, &result), "not open"),
        (
            "answered twice",
            [message(2, &result), message(2, &result)].concat(),
            "not open",
        ),
        (
            "lcmd's own id",
            message(2, &json!({"type": "request", "method": "read", "for": 2})),
            "wrong message",
        ),
        (
            "cancels lcmd",
            message(2, &json!({"type": "cancel"})),
            "wrong message",
        ),
        ("too much data", window, "more data"),
        (
            "too much credit",
            message(2, &json!({"type": "credit", "bytes": u32::MAX})),
            "credit",
        ),
        (
            "no end of data",
            [raw(FrameKind::Data, 2, b"x"), message(2, &result)].concat(),
            "before the end",
        ),
        (
            "data after its end",
            [raw(FrameKind::End, 2, b""), raw(FrameKind::Data, 2, b"x")].concat(),
            "after its end",
        ),
        (
            "long part",
            message(
                2,
                &json!({"type": "partial", "result": "x".repeat(frame::MAX_DATA)}),
            ),
            "partial",
        ),
        (
            "nothing to ask for",
            message(0x8000_0000, &json!({"type": "request", "method": "read"})),
            "\"for\"",
        ),
        ("asks for a closed request", asks(1, 1), "not open"),
        ("asks too much", asks(17, 2), "too many"),
        ("asks twice", [asks(1, 2), asks(1, 2)].concat(), "in use"),
        (
            "answers itself",
            message(0x8000_0000, &result),
            "own request",
        ),
    ]
}

/// Never answers, so that the requests of the plugin stay open.
/// A host whose plugin in Rust has a cancelled request it will never answer;
/// its process id.
fn hung(fixture: &Fixture, cancel: Duration) -> (PluginHost, u64) {
    fixture.rust(&[]);
    let mut options = fixture.options();
    options.times.cancel = cancel;
    // A crash would be followed by a long pause, and by no new start at all.
    options.times.pause = Duration::from_mins(1);
    options.failure_limit = 1;
    let host = PluginHost::new(options);
    let first = pid(&host, RUST);
    let mut hanging = open(&host, RUST, "test.hang", json!({}));
    hanging.next_event().unwrap();
    drop(hanging);
    (host, first)
}

#[test]
fn a_request_after_a_hung_one_goes_to_the_next_process() {
    let fixture = Fixture::new();
    let begin = Instant::now();
    let (host, first) = hung(&fixture, Duration::from_millis(500));
    // All of them at once: none is sent to the process that is about to end.
    let answers = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..24).map(|_| scope.spawn(|| pid(&host, RUST))).collect();
        threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect::<BTreeSet<_>>()
    });
    assert_eq!(answers.len(), 1, "{answers:?}");
    assert!(!answers.contains(&first));
    let taken = begin.elapsed();
    assert!(taken >= Duration::from_millis(500), "{taken:?}");
    assert!(taken < Duration::from_secs(20), "{taken:?}");
}

#[test]
fn a_cancelled_request_that_is_answered_keeps_the_process() {
    let fixture = Fixture::new();
    for id in fixture.both() {
        let host = fixture.host();
        let first = pid(&host, id);
        for _ in 0..20 {
            drop(open(&host, id, "test.wait", json!({})));
            assert_eq!(pid(&host, id), first);
        }
    }
}

#[test]
fn waiting_for_a_cancelled_request_can_be_cancelled() {
    let fixture = Fixture::new();
    let (host, _) = hung(&fixture, Duration::from_mins(1));
    let cancel = CancelToken::default();
    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| host.call(RUST, "echo", json!(1), &cancel));
        std::thread::sleep(Duration::from_millis(100));
        assert!(!waiting.is_finished());
        cancel.cancel();
        assert_eq!(problem(waiting.join().unwrap()), Problem::Cancelled);
    });
    host.stop(RUST);
}

/// Reads a source by asking the same plugin, once told to.
struct Nested {
    host: Arc<PluginHost>,
    go: Arc<AtomicUsize>,
}

impl Callbacks for Nested {
    fn read(&self, _: u32, _: u64, buffer: &mut [u8], cancel: &CancelToken) -> io::Result<usize> {
        self.go.fetch_add(1, Ordering::SeqCst);
        while self.go.load(Ordering::SeqCst) < 2 {
            std::thread::sleep(Duration::from_millis(1));
        }
        let answer = self
            .host
            .call(RUST, "echo", json!(7), cancel)
            .map_err(io::Error::other)?;
        assert_eq!(answer, json!(7));
        buffer.fill(1);
        Ok(buffer.len())
    }
}

#[test]
fn what_lcmd_needs_to_answer_the_plugin_does_not_wait() {
    let fixture = Fixture::new();
    fixture.rust(&[]);
    let mut options = fixture.options();
    options.times.cancel = Duration::from_mins(1);
    let host = Arc::new(PluginHost::new(options));
    let go = Arc::new(AtomicUsize::new(0));
    let nested = Arc::new(Nested {
        host: Arc::clone(&host),
        go: Arc::clone(&go),
    });
    let params = json!({"source": {"id": 1, "name": "x"}, "offset": 0, "length": 10});
    let mut reader = host
        .open(RUST, "test.read", params, nested, &CancelToken::default())
        .unwrap()
        .into_reader();
    eventually("the source is asked for", || go.load(Ordering::SeqCst) == 1);
    let mut hanging = open(&host, RUST, "test.hang", json!({}));
    hanging.next_event().unwrap();
    drop(hanging);
    go.store(2, Ordering::SeqCst);
    let begin = Instant::now();
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, [1; 10]);
    assert!(begin.elapsed() < Duration::from_secs(20));
    host.stop(RUST);
}

struct Never;

impl Callbacks for Never {
    fn password(&self, _: &PasswordParams, cancel: &CancelToken) -> Result<Password, ErrorReply> {
        while !cancel.is_cancelled() {
            std::thread::sleep(Duration::from_millis(1));
        }
        Err(ErrorReply::cancelled())
    }
}

#[test]
fn a_broken_protocol_ends_the_plugin() {
    let fixture = Fixture::new();
    fixture.rust(&[]);
    for (name, bytes, text) in broken_frames() {
        let host = fixture.host();
        let mut call = host
            .open(
                RUST,
                "test.raw",
                json!({}),
                Arc::new(Never),
                &CancelToken::default(),
            )
            .unwrap();
        call.send(&bytes).unwrap();
        call.finish_input().unwrap();
        // Not read before the end: reading would give credit back.
        eventually(name, || host.status(RUST).last_error.is_some());
        let error = host.status(RUST).last_error.unwrap();
        match error.problem {
            Problem::Protocol(reason) => assert!(reason.contains(text), "{name}: {reason}"),
            other => panic!("{name}: {other:?}"),
        }
    }
}

#[test]
fn printing_to_standard_output_is_explained() {
    let fixture = Fixture::new();
    for id in fixture.both() {
        let host = fixture.host();
        let answer = call(&host, id, "test.print", json!({}));
        if id == PYTHON {
            // The helper keeps it out of the protocol.
            assert_eq!(answer.unwrap(), json!("printed"));
            let error = call(&host, id, "test.crash", json!({})).unwrap_err();
            for line in ["print statement", "descriptor", "a child"] {
                assert!(error.output.contains(line), "{}", error.output);
            }
            continue;
        }
        match problem(answer) {
            Problem::Protocol(reason) => assert!(reason.contains("Hello fro"), "{reason}"),
            other => panic!("{other:?}"),
        }
    }
    let fixture = Fixture::new();
    fixture.rust(&["--talk-first"]);
    assert!(matches!(
        problem(call(&fixture.host(), RUST, "echo", json!(1))),
        Problem::Protocol(_)
    ));
}

#[test]
fn chatter_on_standard_error_is_read_and_cut() {
    let fixture = Fixture::new();
    fixture.rust(&[]);
    let host = fixture.host();
    call(&host, RUST, "test.chatter", json!({ "lines": 50_000 })).unwrap();
    let error = call(&host, RUST, "test.crash", json!({})).unwrap_err();
    assert!(error.output.len() <= 8 * 1024);
    assert!(error.output.starts_with("line "));
    assert!(
        error.output.ends_with("line 49999\nabout to crash"),
        "{}",
        error.output
    );
}

#[test]
fn a_bug_in_a_python_plugin_is_an_error_with_a_traceback() {
    let fixture = Fixture::new();
    if !fixture.python() {
        return;
    }
    let host = fixture.host();
    let error = call(&host, PYTHON, "test.bug", json!({})).unwrap_err();
    assert_eq!(error.code(), Some(ErrorCode::Internal));
    assert!(error.to_string().contains("KeyError"));
    assert!(host.status(PYTHON).running);
}

#[test]
fn an_idle_plugin_is_stopped() {
    let fixture = Fixture::new();
    for id in fixture.both() {
        let mut options = fixture.options();
        options.times.idle = Duration::from_millis(50);
        let host = PluginHost::new(options);
        let first = pid(&host, id);
        eventually("the idle stop", || !host.status(id).running);
        eventually("the end of the process", || !runs(first));
        assert_eq!(host.status(id).last_error, None);
        started_anew(&host, id, first);
        // Not while something is open.
        let call = open(&host, id, "test.wait", json!({}));
        let running = pid(&host, id);
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(pid(&host, id), running);
        drop(call);
    }
}

#[test]
fn no_process_is_left_behind() {
    let fixture = Fixture::new();
    for id in fixture.both() {
        let host = fixture.host();
        let process = pid(&host, id);
        assert!(cfg!(not(target_os = "linux")) || runs(process));
        let mut call = open(&host, id, "test.wait", json!({}));
        std::thread::scope(|scope| {
            let waiting = scope.spawn(move || problem(call.next_event()));
            host.shutdown();
            assert_eq!(waiting.join().unwrap(), Problem::Stopped);
        });
        assert!(!runs(process));
        assert_eq!(
            problem(support::call(&host, id, "echo", json!(1))),
            Problem::Stopped
        );
    }

    // One that does not end by itself.
    fixture.rust(&["--ignore-end"]);
    let mut options = fixture.options();
    options.times.stop = Duration::from_millis(50);
    let host = PluginHost::new(options);
    let process = pid(&host, RUST);
    drop(host);
    assert!(!runs(process));
}

#[test]
fn a_program_left_behind_does_not_hide_the_end() {
    let fixture = Fixture::new();
    fixture.rust(&[]);
    let host = fixture.host();
    // It holds the plugin's standard streams open.
    let error = call(&host, RUST, "test.child", json!({})).unwrap_err();
    assert_eq!(error.problem, Problem::Ended(Some(4)));
    let child = error
        .output
        .strip_prefix("child ")
        .unwrap()
        .parse()
        .unwrap();
    // Its input ends with the connection.
    eventually("the end of the child", || !runs(child));
}

/// Answers the requests of the test plugins.
#[derive(Default)]
struct Answers {
    asked: Mutex<Vec<PasswordParams>>,
    decline: bool,
    reads: AtomicUsize,
}

impl Callbacks for Answers {
    fn password(&self, params: &PasswordParams, _: &CancelToken) -> Result<Password, ErrorReply> {
        self.asked.lock().unwrap().push(params.clone());
        if self.decline {
            return Err(ErrorReply::cancelled());
        }
        Ok(Password::new(if params.wrong {
            "zażółć"
        } else {
            "guess"
        }))
    }

    fn read(
        &self,
        source: u32,
        offset: u64,
        buffer: &mut [u8],
        _: &CancelToken,
    ) -> io::Result<usize> {
        const SIZE: u64 = 4_000_000;
        if source != 9 {
            return Err(io::ErrorKind::NotFound.into());
        }
        self.reads.fetch_add(1, Ordering::Relaxed);
        // Short reads must not matter.
        let count = SIZE
            .saturating_sub(offset)
            .min(buffer.len() as u64)
            .min(100_000);
        for (index, byte) in (offset..offset + count).zip(buffer) {
            *byte = stream_byte(index);
        }
        Ok(usize::try_from(count).unwrap())
    }
}

#[test]
fn a_plugin_can_ask_for_a_password() {
    let fixture = Fixture::new();
    for id in fixture.both() {
        let host = fixture.host();
        let answers = Arc::new(Answers::default());
        let call = host
            .open(
                id,
                "test.password",
                json!({}),
                answers.clone(),
                &CancelToken::default(),
            )
            .unwrap();
        assert_eq!(call.result().unwrap(), json!("opened"));
        let asked = answers.asked.lock().unwrap().clone();
        assert_eq!(asked.len(), 2);
        assert_eq!(asked[0].prompt.as_deref(), Some("For the test"));
        assert!(!asked[0].wrong && asked[1].wrong);

        let declines = Arc::new(Answers {
            decline: true,
            ..Answers::default()
        });
        let call = host
            .open(
                id,
                "test.password",
                json!({}),
                declines,
                &CancelToken::default(),
            )
            .unwrap();
        assert!(call.result().unwrap_err().is_cancelled());
        // Where nobody can be asked.
        assert_eq!(
            support::call(&host, id, "test.password", json!({}))
                .unwrap_err()
                .code(),
            Some(ErrorCode::Unsupported)
        );
    }
}

#[test]
fn the_time_a_user_takes_does_not_count() {
    struct Slow;
    impl Callbacks for Slow {
        fn password(&self, _: &PasswordParams, _: &CancelToken) -> Result<Password, ErrorReply> {
            std::thread::sleep(Duration::from_millis(1500));
            Ok(Password::new("zażółć"))
        }
    }
    let fixture = Fixture::new();
    fixture.rust(&[]);
    let mut options = fixture.options();
    options.times.reply = Duration::from_secs(1);
    let host = PluginHost::new(options);
    let call = host
        .open(
            RUST,
            "test.password",
            json!({}),
            Arc::new(Slow),
            &CancelToken::default(),
        )
        .unwrap();
    assert_eq!(call.result().unwrap(), json!("opened"));
}

#[test]
fn a_plugin_reads_files_lcmd_holds() {
    let fixture = Fixture::new();
    for id in fixture.both() {
        let host = fixture.host();
        let read = |source: u32, offset: u64, length: u64| {
            let answers = Arc::new(Answers::default());
            let mut reader = host
                .open(
                    id,
                    "test.read",
                    json!({"source": {"id": source, "name": "x"}, "offset": offset, "length": length}),
                    answers,
                    &CancelToken::default(),
                )
                .unwrap()
                .into_reader();
            let mut bytes = Vec::new();
            reader.read_to_end(&mut bytes).map(|_| bytes)
        };
        let bytes = read(9, 1_000_003, 2_500_000).unwrap();
        assert_eq!(bytes.len(), 2_500_000);
        assert!(
            bytes
                .iter()
                .zip(1_000_003..)
                .all(|(&byte, index)| byte == stream_byte(index))
        );
        // Over the end of the file, and beyond it.
        assert_eq!(read(9, 3_999_990, 100).unwrap().len(), 10);
        assert_eq!(read(9, 5_000_000, 100).unwrap().len(), 0);
        let error = read(8, 0, 10).unwrap_err();
        let error = error.get_ref().unwrap().downcast_ref::<PluginError>();
        assert_eq!(error.unwrap().code(), Some(ErrorCode::NotFound));
    }
}

#[test]
fn a_request_can_be_too_long() {
    let fixture = Fixture::new();
    fixture.rust(&[]);
    let host = fixture.host();
    let text = "x".repeat(frame::MAX_MESSAGE);
    assert_eq!(
        problem(call(&host, RUST, "echo", json!(text))),
        Problem::TooLong
    );
    assert!(!host.status(RUST).running);
}

#[test]
fn a_changed_plugin_is_stopped_and_started_anew() {
    let fixture = Fixture::new();
    fixture.rust(&[]);
    let host = fixture.host();
    let first = pid(&host, RUST);
    host.rescan();
    assert_eq!(pid(&host, RUST), first);
    fixture.rust(&["--ignore-end"]);
    host.rescan();
    started_anew(&host, RUST, first);
    host.stop(RUST);
    // Windows keeps the file of a program until its process has ended, and
    // `stop` does not wait for that.
    let folder = fixture.path().join(RUST);
    eventually("the folder is gone", || {
        std::fs::remove_dir_all(&folder).is_ok() || !folder.exists()
    });
    host.rescan();
    assert_eq!(
        problem(call(&host, RUST, "echo", json!(1))),
        Problem::Unknown
    );
}

#[test]
fn plugins_are_found_and_broken_ones_listed() {
    use lcmd_plugin_host::{Origin, PluginFolder, find_plugins};

    let user = Fixture::new();
    let system = Fixture::new();
    let good = |id: &str| manifest(id, "file = \"x\"", &[]);
    user.write("both", &[("plugin.toml", &good("both")), ("x", "")]);
    user.write("broken", &[("plugin.toml", "id = ")]);
    user.write("empty", &[]);
    user.write("moved", &[("plugin.toml", &good("other"))]);
    user.write(".hidden", &[("plugin.toml", &good(".hidden"))]);
    std::fs::write(user.path().join("a file"), "").unwrap();
    std::fs::create_dir(user.write("odd", &[]).join("plugin.toml")).unwrap();
    system.write("both", &[("plugin.toml", &good("both"))]);
    system.write("broken", &[("plugin.toml", &good("broken"))]);
    system.write("only", &[("plugin.toml", &good("only"))]);
    let folder = |fixture: &Fixture, origin| PluginFolder {
        path: fixture.path().to_path_buf(),
        origin,
    };
    let folders = [
        folder(&user, Origin::User),
        PluginFolder {
            path: user.path().join("missing"),
            origin: Origin::User,
        },
        folder(&system, Origin::System),
    ];
    let found: Vec<_> = find_plugins(&folders)
        .into_iter()
        .map(|plugin| (plugin.id.clone(), plugin.origin, plugin.manifest.is_ok()))
        .collect();
    let expected = [
        ("both", Origin::User, true),
        ("broken", Origin::User, false),
        ("empty", Origin::User, false),
        ("moved", Origin::User, false),
        ("odd", Origin::User, false),
        ("only", Origin::System, true),
    ];
    assert_eq!(
        found,
        expected.map(|(id, origin, usable)| (id.to_owned(), origin, usable))
    );
    let mut options = user.options();
    options.folders = folders.to_vec();
    let host = PluginHost::new(options);
    let error = call(&host, "moved", "echo", json!(1)).unwrap_err();
    assert!(error.to_string().contains("“moved”"), "{error}");
    assert!(matches!(error.problem, Problem::Manifest(_)));
}

#[test]
fn only_a_program_in_the_folder_is_started() {
    let fixture = Fixture::new();
    let outside = fixture.rust(&[]).join("plugin.exe");
    let start = |id: &str, file: &str| {
        let host = fixture.host();
        assert!(host.plugins().iter().any(|plugin| plugin.id == id));
        fixture.write(
            id,
            &[(
                "plugin.toml",
                &manifest(id, &format!("file = \"{file}\""), &[]),
            )],
        );
        host.rescan();
        problem(call(&host, id, "echo", json!(1)))
    };
    fixture.write("x", &[("text", "no program")]);
    assert!(matches!(start("x", "missing"), Problem::Manifest(_)));
    assert!(matches!(
        start("x", "../test.rust/plugin.exe"),
        Problem::Manifest(_)
    ));
    #[cfg(unix)]
    {
        // Not executable.
        assert!(matches!(start("x", "text"), Problem::Start(_)));
        std::os::unix::fs::symlink(&outside, fixture.path().join("x/link")).unwrap();
        match start("x", "link") {
            Problem::Manifest(reason) => assert!(reason.contains("leads out"), "{reason}"),
            other => panic!("{other:?}"),
        }
    }
    let _ = outside;
}

#[test]
fn python_and_rust_plugins_have_different_processes() {
    let fixture = Fixture::new();
    let ids = fixture.both();
    let host = fixture.host();
    let pids: BTreeSet<u64> = ids.iter().map(|id| pid(&host, id)).collect();
    assert_eq!(pids.len(), ids.len());
}
