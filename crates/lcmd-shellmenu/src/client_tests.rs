//! The helper is played by this test program itself: `stand_in` below, which
//! is started with the part in an environment variable. What the test harness
//! prints on the same output is noise the client has to ignore.

use super::*;
use crate::protocol::{Anchor, Kind};

const PART: &str = "LCMD_SHELLMENU_STAND_IN";
/// For what must come, however busy the computer is.
const PATIENCE: Duration = Duration::from_mins(1);

/// Not a test by itself: without the variable it does nothing.
#[test]
fn stand_in() {
    let Ok(part) = std::env::var(PART) else {
        return;
    };
    let say = |message: Message| {
        let mut output = io::stdout().lock();
        let _ = output.write_all(message.encode().as_bytes());
        let _ = output.flush();
    };
    let sleep = |millis| std::thread::sleep(Duration::from_millis(millis));
    let (part, file) = part.split_once('|').unwrap_or((&part, ""));
    if part == "deaf" {
        // Does not even read the request.
        sleep(600_000);
    }
    let request = Request::read(&mut io::stdin().lock());
    match part {
        "good" => {
            let request = request.unwrap();
            assert_eq!(request.paths().len(), 5000);
            say(Message::Shown);
            say(Message::Chosen);
            say(Message::Done);
        }
        "closed" => {
            say(Message::Shown);
            say(Message::Closed);
            // After the last word nothing is listened to, nor waited for.
            say(Message::Chosen);
            sleep(3000);
        }
        "crash" => std::process::abort(),
        "crash-shown" => {
            say(Message::Shown);
            std::process::abort();
        }
        "crash-chosen" => {
            say(Message::Shown);
            say(Message::Chosen);
            std::process::abort();
        }
        "hang" => {
            // Out of turn: no sign that there is a menu.
            for _ in 0..6000 {
                say(Message::Done);
                sleep(100);
            }
        }
        "garbage" => {
            let mut output = io::stdout().lock();
            let mut noise: Vec<u8> = (0..=255).cycle().take(3_000_000).collect();
            noise.retain(|byte| *byte != b'\n');
            let _ = output.write_all(&noise);
            let _ = output.write_all(b"\nshown\nlcmd-shellmenu: shown!\n");
            drop(output);
            say(Message::Failed(Trouble::Items, 0x8007_0002));
        }
        "slow" => {
            say(Message::Shown);
            sleep(1500);
            say(Message::Chosen);
            sleep(1500);
            std::fs::write(file, "finished").unwrap();
            say(Message::Done);
        }
        other => panic!("no part {other}"),
    }
    std::process::exit(0);
}

fn helper(part: &str) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", "client::tests::stand_in", "--nocapture"])
        .env(PART, part);
    command
}

fn request(count: usize) -> Request {
    let paths = (0..count)
        .map(|index| format!(r"C:\dir\file {index}").encode_utf16().collect())
        .collect();
    Request::new(Kind::Items, Anchor::Pointer, paths).unwrap()
}

fn begin(command: Command, limit: Duration) -> (Helper, Receiver<Event>) {
    let (sender, events) = channel();
    let helper = start(command, &request(5000), limit, move |event| {
        sender.send(event).unwrap();
    })
    .unwrap();
    (helper, events)
}

/// Every event until the channel closes.
fn play(part: &str, limit: Duration) -> Vec<Event> {
    let (_helper, events) = begin(helper(part), limit);
    all(&events)
}

fn all(events: &Receiver<Event>) -> Vec<Event> {
    let mut found = Vec::new();
    loop {
        let event = events.recv_timeout(PATIENCE).expect("an event");
        found.push(event);
        if matches!(found.last(), Some(Event::Ended(_))) {
            return found;
        }
    }
}

#[test]
fn a_choice_is_reported_step_by_step() {
    assert_eq!(
        play("good", PATIENCE),
        [Event::Shown, Event::Chosen, Event::Ended(Ending::Done)]
    );
}

#[test]
fn a_closed_menu_is_the_end_even_if_the_helper_stays() {
    let (_helper, events) = begin(helper("closed"), PATIENCE);
    assert_eq!(all(&events), [Event::Shown, Event::Ended(Ending::Closed)]);
    assert_eq!(
        events.recv_timeout(Duration::from_millis(300)),
        Err(RecvTimeoutError::Timeout)
    );
}

#[test]
fn a_crash_is_reported_at_every_stage() {
    let crashed = |chosen| Event::Ended(Ending::Crashed { chosen });
    assert_eq!(play("crash", PATIENCE), [crashed(false)]);
    assert_eq!(
        play("crash-shown", PATIENCE),
        [Event::Shown, crashed(false)]
    );
    assert_eq!(
        play("crash-chosen", PATIENCE),
        [Event::Shown, Event::Chosen, crashed(true)]
    );
}

#[test]
fn a_helper_that_shows_nothing_is_given_up_and_ended() {
    for part in ["hang", "deaf"] {
        let begun = Instant::now();
        assert_eq!(
            play(part, Duration::from_secs(2)),
            [Event::Ended(Ending::NoAnswer)],
            "{part}"
        );
        assert!(begun.elapsed() >= Duration::from_secs(2));
    }
}

#[test]
fn garbage_on_the_output_changes_nothing() {
    assert_eq!(
        play("garbage", PATIENCE),
        [Event::Ended(Ending::Failed(Trouble::Items, 0x8007_0002))]
    );
}

/// The time limit is for the menu to appear, not for what follows, and a helper
/// with a menu is not ended for another one.
#[test]
fn a_helper_that_has_shown_its_menu_is_left_alone() {
    let folder = std::env::temp_dir().join(format!("lcmd-shellmenu-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("result");
    let (helper, events) = begin(helper(&format!("slow|{}", file.display())), PATIENCE);
    assert_eq!(events.recv_timeout(PATIENCE), Ok(Event::Shown));
    helper.abandon();
    assert_eq!(all(&events), [Event::Chosen, Event::Ended(Ending::Done)]);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "finished");
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn a_helper_without_a_menu_is_ended_for_the_next_one() {
    let (helper, events) = begin(helper("hang"), PATIENCE);
    std::thread::sleep(Duration::from_millis(300));
    helper.abandon();
    // The sender goes with the helper, and nothing was sent.
    assert_eq!(
        events.recv_timeout(PATIENCE),
        Err(RecvTimeoutError::Disconnected)
    );
}

#[test]
fn a_program_that_cannot_start_is_reported() {
    let (_helper, events) = begin(Command::new("/nowhere/lcmd-shellmenu"), PATIENCE);
    assert!(matches!(
        all(&events)[..],
        [Event::Ended(Ending::NotStarted(_))]
    ));
}

#[test]
fn the_helper_is_found_only_beside_the_program() {
    let folder = std::env::temp_dir().join(format!("lcmd-shellmenu-find-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let exe = folder.join("lcmd.exe");
    assert_eq!(beside(&exe), None);
    let program = folder.join(PROGRAM);
    std::fs::write(&program, "").unwrap();
    assert_eq!(beside(&exe), Some(program));
    assert_eq!(beside(Path::new("lcmd.exe")), None);
    std::fs::remove_dir_all(folder).unwrap();
}

#[test]
fn shares_and_long_lists_get_more_time() {
    let limit = |path: &str| {
        time_limit(
            &Request::new(
                Kind::Items,
                Anchor::Pointer,
                vec![path.encode_utf16().collect()],
            )
            .unwrap(),
        )
    };
    assert!(limit(r"\\server\share\a") > limit(r"C:\dir\a"));
    assert!(limit(r"C:\dir\a") > Duration::from_secs(10));
    assert!(time_limit(&request(5000)) > time_limit(&request(1)) + Duration::from_secs(20));
}

#[test]
fn answers_out_of_turn_do_not_count() {
    let mut conversation = Conversation::default();
    for early in [Message::Chosen, Message::Closed, Message::Done] {
        assert_eq!(conversation.hear(early), None, "{early:?}");
    }
    assert_eq!(conversation.hear(Message::Shown), Some(Event::Shown));
    assert_eq!(conversation.hear(Message::Shown), None);
    assert_eq!(conversation.hear(Message::Done), None);
    assert_eq!(conversation.hear(Message::Chosen), Some(Event::Chosen));
    assert_eq!(conversation.hear(Message::Chosen), None);
    assert_eq!(conversation.hear(Message::Closed), None);
    assert_eq!(
        conversation.hear(Message::Done),
        Some(Event::Ended(Ending::Done))
    );
}
