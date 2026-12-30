//! A missing target folder on a server: GIO makes one folder at a time, so a
//! job that makes its target folder has to start with the topmost one.

use std::sync::Arc;
use std::time::Duration;

use gio::prelude::FileExt;

use lcmd_core::coding::{EncodeConfig, EncodeFiles};
use lcmd_core::{BasicPlatform, JobEvent, JobManager, JobState, Location, Outcome, VfsRegistry};

#[test]
fn a_missing_remote_target_folder_is_made_with_its_parents() {
    let directory = std::env::temp_dir().join(format!("lcmd-gio-made-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("a.txt"), "abc").unwrap();
    let registry = VfsRegistry::default();
    registry.set_remote(Arc::new(lcmd_gio::GioVfs));
    let manager = JobManager::with_services(1, Arc::new(registry), Arc::new(BasicPlatform));
    let events = manager.subscribe();
    // The URI of a local folder, spelled so that only GIO knows it as one.
    let uri = gio::File::for_path(&directory)
        .uri()
        .replacen("file://", "file://localhost", 1);
    let target = Location::Remote {
        uri: format!("{uri}/new/deeper"),
    };
    let id = manager.submit(
        EncodeFiles::new(
            vec![Location::local(directory.join("a.txt"))],
            target,
            EncodeConfig::default().options(),
        )
        .making_folder(true),
    );
    let outcome = loop {
        if let Ok(JobEvent::State {
            id: event,
            state: JobState::Finished(outcome),
        }) = events.recv_timeout(Duration::from_secs(30))
            && event == id
        {
            break outcome;
        }
    };
    assert!(matches!(outcome, Outcome::Ok), "panicked with {outcome:?}");
    assert!(directory.join("new/deeper/a.txt.b64").is_file());
    std::fs::remove_dir_all(directory).unwrap();
}
