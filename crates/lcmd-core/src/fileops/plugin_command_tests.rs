use std::path::PathBuf;

use super::*;
use crate::{Attrs, EntryKind, Properties};

fn entry(location: Location, folder: bool) -> Arc<Entry> {
    let name = crate::location_name(&location).unwrap_or_default();
    Arc::new(Entry {
        name,
        location,
        kind: if folder {
            EntryKind::Dir
        } else {
            EntryKind::File
        },
        size: Some(3),
        modified: None,
        created: None,
        attrs: Attrs::default(),
        content_type: None,
        extra: Properties::default(),
    })
}

fn local(name: &str) -> Location {
    Location::local(std::env::temp_dir().join(name))
}

fn remote(name: &str) -> Location {
    Location::Remote {
        uri: format!("sftp://example.invalid/{name}"),
    }
}

fn spec(text: &str) -> CommandSpec {
    CommandSpec::from_details(&toml::from_str(&format!("id='c'\ntitle='C'\n{text}")).unwrap())
        .unwrap()
}

#[test]
fn a_command_says_what_it_is_for() {
    let mime = |name: &str| name.starts_with("n.").then(|| "text/markdown".to_owned());
    let check =
        |spec: &CommandSpec, items: &[Arc<Entry>]| applies(spec, &local("folder"), items, &mime);
    let file = entry(local("a.TXT"), false);
    let folder = entry(local("sub"), true);
    let away = entry(remote("a.txt"), false);
    let notes = entry(local("n.md"), false);
    let both = [file.clone(), folder.clone()];
    assert_eq!(check(&spec(""), &[]), Err(Refusal::NeedsItems));
    assert_eq!(check(&spec(""), &both), Ok(()));
    assert_eq!(check(&spec("for='files'"), &both), Err(Refusal::NeedsFiles));
    assert_eq!(
        check(&spec("for='folders'"), &both),
        Err(Refusal::NeedsFolders)
    );
    assert_eq!(check(&spec("for='folders'"), &[folder]), Ok(()));
    assert_eq!(check(&spec("for='none'"), &[]), Ok(()));
    let text = spec("for='files'\nsuffixes=['.txt']\nmime_types=['text/markdown']");
    assert_eq!(check(&text, &[file.clone(), notes]), Ok(()));
    let other = entry(local("a.bin"), false);
    assert_eq!(
        check(&text, &[file.clone(), other]),
        Err(Refusal::WrongType)
    );
    let needs_local = spec("local=true");
    assert_eq!(check(&needs_local, std::slice::from_ref(&file)), Ok(()));
    assert_eq!(
        check(&needs_local, &[file.clone(), away]),
        Err(Refusal::NeedsLocal)
    );
    assert_eq!(
        applies(&spec("for='none'\nlocal=true"), &remote(""), &[], &mime),
        Err(Refusal::NeedsLocal)
    );
    assert_eq!(
        check(&spec(""), &vec![file; MAX_ITEMS + 1]),
        Err(Refusal::TooMany)
    );
}

#[test]
fn files_without_a_path_are_named_as_sources() {
    let command = PluginCommand {
        plugin: "p".into(),
        plugin_name: "P".into(),
        title: "C".into(),
        description: None,
        spec: spec(""),
    };
    let context = CommandContext {
        folder: local("folder"),
        items: vec![
            entry(local("a"), false),
            entry(remote("b"), false),
            entry(remote("d"), true),
        ],
        other_folder: remote("x"),
    };
    let (params, sources) = params(&command, &context, "pl");
    assert_eq!(params.language, "pl");
    assert!(params.items[0].path.is_some() && params.items[0].source.is_none());
    assert_eq!(params.items[1].source, Some(1));
    assert_eq!((params.items[2].source, params.items[2].size), (None, None));
    assert_eq!(sources, [remote("b")]);
    assert_eq!(params.other_folder.path, None);
    assert_eq!(params.other_folder.place, None);
}

fn manifest() -> Manifest {
    Manifest::parse(
        b"id='p'\nname='P'\nversion='1'\nprotocol=1\n[program]\nfile='x'\n\
          [[provides]]\nkind='filesystem'\nscheme='own'\nlabel='Own'\n\
          [[provides]]\nkind='filesystem'\nscheme='form'\nlabel='Form'\n\
          [[provides.fields]]\nkey='server'\ntype='text'\nlabel='Server'\n",
    )
    .unwrap()
}

fn answered(value: serde_json::Value) -> Result<CommandAnswer, &'static str> {
    answer(&manifest(), RunReply::from_value(value)?)
}

#[test]
fn an_answer_is_made_safe() {
    let answer = answered(serde_json::json!({
        "message": "a\u{1b}[31mb\nc\u{202e}",
        "text": "one\r\ntwo\u{7}\tthree",
        "open": {"place": {"scheme": "own", "path": "/a b"}},
        "refresh": [{"path": std::env::temp_dir()},
                    {"place": {"scheme": "form", "connection": "id", "path": "/"}}],
        "select": ["x"],
    }))
    .unwrap();
    assert_eq!(answer.message.as_deref(), Some("ab c"));
    assert_eq!(answer.text.as_deref(), Some("one\ntwo\tthree"));
    let Some(Location::Remote { uri }) = answer.open else {
        panic!("no place");
    };
    assert_eq!(uri, "lcmd-plugin://own.p/a%20b");
    assert_eq!(answer.refresh.len(), 2);
    assert_eq!(answer.select, ["x"]);
    let blank = answered(serde_json::json!({"message": " ", "text": "\n"})).unwrap();
    assert_eq!(blank, CommandAnswer::default());
}

#[test]
fn places_of_others_and_relative_paths_are_refused() {
    for bad in [
        serde_json::json!({"open": {"path": PathBuf::from("relative")}}),
        serde_json::json!({"open": {"place": {"scheme": "sftp", "path": "/"}}}),
        serde_json::json!({"open": {"place": {"scheme": "form", "path": "/"}}}),
        serde_json::json!({"open": {"place": {"scheme": "own", "connection": "c", "path": "/"}}}),
        serde_json::json!({"refresh": [{"path": "x"}]}),
    ] {
        assert!(answered(bad.clone()).is_err(), "{bad}");
    }
}

#[test]
fn only_sensible_numbers_move_the_bar() {
    let at = |done: f64, total: f64| {
        let progress = job_progress(&Progress {
            done: Some(done),
            total: Some(total),
            message: None,
        });
        (progress.bytes_done, progress.bytes_total)
    };
    assert_eq!(at(1.0, 4.0), (2500, PROGRESS_SCALE));
    assert_eq!(at(9.0, 4.0), (PROGRESS_SCALE, PROGRESS_SCALE));
    for (done, total) in [
        (-1.0, 4.0),
        (1.0, 0.0),
        (1.0, -2.0),
        (f64::NAN, 4.0),
        (1.0, f64::INFINITY),
    ] {
        assert_eq!(at(done, total), (0, 0), "{done} {total}");
    }
}
