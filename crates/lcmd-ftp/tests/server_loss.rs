//! Jobs on a server that goes away at any step: no source of a move goes
//! before the server has the whole file, an old file survives, what is left
//! on the server is named, and Retry, Skip, Abort and Cancel end the job.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::fake::{Die, Rules, Server, Style, What};
use common::{TempFolder, names, options, pattern, registry, remote};
use lcmd_core::jobs::{JobEvent, JobManager, JobState, Operation, Outcome};
use lcmd_core::{Answer, BasicPlatform, ConflictPolicy, Copy, CopyOptions, Delete, Location, Move};
use lcmd_ftp::FtpVfs;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Job {
    Upload,
    MoveUp,
    MoveDown,
    Delete,
}

#[derive(Clone, Copy, Debug)]
enum Then {
    /// Retry with the server back; a second question gets Skip.
    Retry,
    Skip,
    Abort,
    Cancel,
}

const OLD: &[u8] = b"the old content";

fn overwrite() -> CopyOptions {
    CopyOptions {
        conflict_policy: ConflictPolicy::Overwrite,
        ..CopyOptions::default()
    }
}

/// Runs `job` on the file `f` while the server does `die` at `verb` (or
/// answers it with `full`), and checks what is left on both sides.
#[allow(clippy::too_many_lines)]
fn check(job: Job, verb: &'static str, die: Option<Die>, then: Then) {
    let case = format!("{job:?} at {verb} {die:?} {then:?}");
    let new = pattern(200_000);
    let server = Server::start(Rules::default());
    let vfs = FtpVfs::new(options()).unwrap();
    let local = TempFolder::new("loss");
    let file = local.0.join("f");
    let there = remote(server.uri("ftp", "/f"));
    match job {
        Job::Upload | Job::MoveUp => {
            std::fs::write(&file, &new).unwrap();
            server.put("/f", What::File(OLD.to_vec()));
        }
        Job::MoveDown => {
            std::fs::write(&file, OLD).unwrap();
            server.put("/f", What::File(new.clone()));
        }
        Job::Delete => server.put("/f", What::File(new.clone())),
    }
    // Connected before anything goes wrong.
    names(&vfs, &remote(server.uri("ftp", "/")));
    server.rule(|rules| match die {
        Some(die) => rules.die = Some((verb, die)),
        None => rules.answers = vec![(verb, b"452 No space left\r\n".to_vec(), 1)],
    });
    let outcome = match job {
        Job::Upload => run(&vfs, &server, then, {
            let sources = vec![Location::local(&file)];
            Copy::with_options(sources, remote(server.uri("ftp", "/")), overwrite())
        }),
        Job::MoveUp => run(&vfs, &server, then, {
            let sources = vec![Location::local(&file)];
            let mut job = Move::new(sources, remote(server.uri("ftp", "/")));
            job.options.copy_options = overwrite();
            job
        }),
        Job::MoveDown => run(&vfs, &server, then, {
            let mut job = Move::new(vec![there.clone()], Location::local(&local.0));
            job.options.copy_options = overwrite();
            job
        }),
        Job::Delete => run(&vfs, &server, then, Delete::new(vec![there.clone()])),
    };

    assert!(
        server.rules.lock().unwrap().die.is_none(),
        "{case}: not reached"
    );

    let here = std::fs::read(&file).ok();
    let remote_file = server.file("/f");
    let parts: Vec<(String, Vec<u8>)> = {
        let state = server.state.lock().unwrap();
        state
            .nodes
            .iter()
            .filter(|(path, _)| path.as_slice() != b"/f")
            .map(|(path, node)| {
                let content = match &node.what {
                    What::File(content) => content.clone(),
                    _ => Vec::new(),
                };
                (String::from_utf8_lossy(path).into_owned(), content)
            })
            .collect()
    };
    let said = format!("{outcome:?}");
    match job {
        Job::Upload | Job::MoveUp => {
            let old_there = remote_file.as_deref() == Some(OLD)
                || parts.iter().any(|(_, content)| content == OLD);
            let new_there = remote_file.as_deref() == Some(&new[..]);
            assert!(old_there || new_there, "{case}: both gone, {said}");
            if job == Job::Upload {
                assert_eq!(here.as_deref(), Some(&new[..]), "{case}: source");
            } else {
                assert!(
                    here.as_deref() == Some(&new[..]) || new_there,
                    "{case}: the source went, {said}"
                );
            }
        }
        Job::MoveDown => {
            let arrived = here.as_deref() == Some(&new[..]);
            assert!(arrived || here.as_deref() == Some(OLD), "{case}: {said}");
            assert!(
                arrived || remote_file.as_deref() == Some(&new[..]),
                "{case}: both gone, {said}"
            );
        }
        Job::Delete => {}
    }
    if outcome == Outcome::Ok {
        match job {
            Job::Upload | Job::MoveUp => {
                assert_eq!(remote_file.as_deref(), Some(&new[..]), "{case}");
            }
            Job::MoveDown => assert_eq!(here.as_deref(), Some(&new[..]), "{case}"),
            Job::Delete => assert_eq!(remote_file, None, "{case}"),
        }
    }
    // What is left beside the file is named, unless a Cancel is all the
    // user asked for and nothing is there.
    for (path, _) in &parts {
        let name = path.trim_start_matches('/');
        assert!(said.contains(name), "{case}: {path} is not named: {said}");
    }
}

fn run(vfs: &FtpVfs, server: &Server, then: Then, operation: impl Operation + 'static) -> Outcome {
    let manager = JobManager::with_services(1, registry(vfs), Arc::new(BasicPlatform));
    let events = manager.subscribe();
    let id = manager.submit(operation);
    let mut asked = 0;
    loop {
        let event = events
            .recv_timeout(Duration::from_secs(30))
            .expect("the job goes on");
        match event {
            JobEvent::Question { reply, .. } => {
                asked += 1;
                assert!(asked < 10, "asked over and over");
                let answer = match then {
                    Then::Retry if asked == 1 => {
                        server.rule(|rules| {
                            rules.down = false;
                            rules.login = None;
                        });
                        Answer::Retry
                    }
                    Then::Retry | Then::Skip => Answer::Skip,
                    Then::Abort => Answer::Abort,
                    Then::Cancel => {
                        manager.cancel(id);
                        continue;
                    }
                };
                let _ = reply.send(answer);
            }
            JobEvent::State {
                id: finished,
                state: JobState::Finished(outcome),
            } if finished == id => return outcome,
            _ => {}
        }
    }
}

#[test]
fn nothing_is_lost_when_the_server_goes_away_at_any_step() {
    let jobs: [(Job, &[&str]); 4] = [
        // The first, a middle and the last steps.
        (
            Job::Upload,
            &["MLST", "STOR", "SIZE", "MFMT", "RNFR", "RNTO"],
        ),
        (Job::MoveUp, &["MLST", "STOR", "SIZE", "RNTO"]),
        (Job::MoveDown, &["MLST", "RETR", "DELE"]),
        (Job::Delete, &["MLST", "DELE"]),
    ];
    let thens = [Then::Retry, Then::Skip, Then::Abort, Then::Cancel];
    std::thread::scope(|scope| {
        for (job, verbs) in jobs {
            for die in [Die::Stops, Die::LosesReply, Die::RefusesLogin] {
                scope.spawn(move || {
                    for verb in verbs {
                        for then in thens {
                            check(job, verb, Some(die), then);
                        }
                    }
                });
            }
        }
        // A full disk, at the upload and at the new name.
        scope.spawn(move || {
            for job in [Job::Upload, Job::MoveUp] {
                for verb in ["STOR", "RNTO"] {
                    for then in thens {
                        check(job, verb, None, then);
                    }
                }
            }
        });
    });
}

/// Changes a file of the server: its content, or with the same length its time
/// alone.
fn change(server: &Server, path: &str, content: &[u8]) {
    let mut state = server.state.lock().unwrap();
    let node = state.nodes.get_mut(path.as_bytes()).unwrap();
    node.what = What::File(content.to_vec());
    "20250607080910".clone_into(&mut node.time);
}

/// A move from the server removes only what is still as it was copied: files
/// that changed meanwhile, in their size or their time, and files that came
/// into a moved folder stay and are named.
#[test]
fn a_move_keeps_what_changed_on_the_server_meanwhile() {
    for style in [Style::Facts, Style::Unix] {
        let server = Server::start(Rules {
            style,
            ..Rules::default()
        });
        server.put("/d", What::Folder);
        for file in ["/d/longer", "/d/newer", "/d/same", "/one", "/z"] {
            server.put(file, What::File(b"12345".to_vec()));
        }
        let vfs = FtpVfs::new(options()).unwrap();
        let local = TempFolder::new("changed");
        // The last source asks, when the ones before it are copied and none
        // is removed yet.
        std::fs::write(local.0.join("z"), OLD).unwrap();
        let manager = JobManager::with_services(1, registry(&vfs), Arc::new(BasicPlatform));
        let events = manager.subscribe();
        let sources = vec![
            remote(server.uri("ftp", "/one")),
            remote(server.uri("ftp", "/d")),
            remote(server.uri("ftp", "/z")),
        ];
        manager.submit(Move::new(sources, Location::local(&local.0)));
        let outcome = loop {
            match events
                .recv_timeout(Duration::from_secs(30))
                .expect("events")
            {
                JobEvent::Question { reply, .. } => {
                    change(&server, "/one", b"123456");
                    change(&server, "/d/longer", b"123456");
                    change(&server, "/d/newer", b"54321");
                    server.put("/d/came", What::File(b"new".to_vec()));
                    let _ = reply.send(Answer::Overwrite);
                }
                JobEvent::State {
                    state: JobState::Finished(outcome),
                    ..
                } => break outcome,
                _ => {}
            }
        };
        let said = format!("{outcome:?}");
        for kept in ["/one", "/d/longer", "/d/newer", "/d/came"] {
            assert!(
                server.node(kept).is_some(),
                "{style:?}: {kept} went, {said}"
            );
            let name = kept.rsplit('/').next().unwrap();
            assert!(
                said.contains(name),
                "{style:?}: {name} is not named: {said}"
            );
        }
        assert_eq!(std::fs::read(local.0.join("one")).unwrap(), b"12345");
    }
}
