//! The examples of `docs/PLUGIN_PROTOCOL.md` are what the code does.

use lcmd_plugin_protocol::archive::{self, ArchiveType, Part};
use lcmd_plugin_protocol::archive_write::{self, Ability as AbilityOfArchive, Change};
use lcmd_plugin_protocol::filesystem::{self, Ability, FileSystemType, Requests};
use lcmd_plugin_protocol::frame::{self, FrameKind, HEADER_LEN};
use lcmd_plugin_protocol::manifest::MAX_MANIFEST;
use lcmd_plugin_protocol::message::{AskParams, Hello, HelloReply};
use lcmd_plugin_protocol::metadata::{self, FieldType, MetadataType};
use lcmd_plugin_protocol::viewer::{self, ViewerType};
use lcmd_plugin_protocol::{ErrorCode, HELLO_ID, Manifest, Message, PROTOCOL_VERSION};
use serde_json::Value;

const TEXT: &str = include_str!("../../../docs/PLUGIN_PROTOCOL.md");

/// The content of the code block that starts with this line.
fn block(start: &str) -> &'static str {
    let fence = format!("```{start}\n");
    let text = TEXT.split_once(&fence).expect("the block exists").1;
    text.split_once("\n```").unwrap().0
}

fn bytes(hex: &str) -> Vec<u8> {
    hex.split_whitespace()
        .map(|byte| u8::from_str_radix(byte, 16).unwrap())
        .collect()
}

/// The message of an example; its bytes are the frame of its JSON.
fn example(direction: &str) -> Message {
    let json = block(&format!("json {direction}"));
    let bytes = bytes(block(&format!("hex {direction}")));
    let mut frame = Vec::new();
    frame::write_frame(&mut frame, FrameKind::Message, HELLO_ID, json.as_bytes()).unwrap();
    assert_eq!(frame, bytes);
    let mut reader = bytes.as_slice();
    let read = frame::read_frame(&mut reader).unwrap().unwrap();
    assert_eq!(reader.len(), 0);
    assert_eq!((read.kind, read.id), (FrameKind::Message, HELLO_ID));
    let message = Message::from_bytes(&read.payload).unwrap();
    // Nothing in it is ignored, so lcmd's own message is the same.
    let own: Value = serde_json::from_slice(&message.to_bytes().unwrap()).unwrap();
    let example: Value = serde_json::from_str(json).unwrap();
    assert_eq!(own, example);
    message
}

#[test]
fn the_handshake_is_byte_exact() {
    let Message::Request { method, params, .. } = example("lcmd-to-plugin") else {
        panic!("not a request");
    };
    assert_eq!(method, "hello");
    let hello: Hello = serde_json::from_value(params).unwrap();
    assert_eq!(hello.protocols, [PROTOCOL_VERSION]);
    let Message::Result { result } = example("plugin-to-lcmd") else {
        panic!("not a result");
    };
    let reply: HelloReply = serde_json::from_value(result).unwrap();
    assert_eq!(reply.id, hello.plugin_id);
    let length = bytes(block("hex lcmd-to-plugin")).len();
    assert!(TEXT.contains(&format!("which is {} (", length - HEADER_LEN)));
    assert!(TEXT.contains(&format!("is these {length} bytes")));
}

#[test]
fn the_manifest_is_valid() {
    let manifest = Manifest::parse(block("toml").as_bytes()).unwrap();
    assert_eq!(manifest.id, "org.example.notes");
    assert_eq!(manifest.name_in("pl"), "Notatki");
    assert_eq!(manifest.program_on(true).unwrap().file, "bin/notes.exe");
    assert_eq!(manifest.program_on(false).unwrap().args, ["--quiet"]);
}

#[test]
fn every_error_code_and_limit_is_documented() {
    for code in ErrorCode::ALL {
        assert!(
            TEXT.contains(&format!("| `{}` |", code.as_str())),
            "{code:?}"
        );
    }
    let grouped = |number: usize| match number {
        1_048_576 => "1,048,576",
        524_288 => "524,288",
        262_144 => "262,144",
        other => panic!("{other} is not in the specification"),
    };
    for number in [
        frame::MAX_MESSAGE,
        frame::MAX_DATA,
        lcmd_plugin_protocol::credit::INITIAL_CREDIT as usize,
        lcmd_plugin_protocol::credit::CREDIT_STEP as usize,
    ] {
        assert!(TEXT.contains(grouped(number)));
    }
    assert_eq!(MAX_MANIFEST, 64 * 1024);
    for (name, value) in [
        ("Open requests of lcmd", lcmd_plugin_protocol::MAX_REQUESTS),
        (
            "Open requests of a plugin",
            lcmd_plugin_protocol::MAX_PLUGIN_REQUESTS,
        ),
    ] {
        assert!(TEXT.contains(&format!("| {name} | {value} |")));
    }
}

/// `value` with every number as a float: 1 and 1.0 are the same in JSON.
fn floats(value: Value) -> Value {
    match value {
        Value::Number(number) => number.as_f64().into(),
        Value::Array(items) => items.into_iter().map(floats).collect(),
        Value::Object(items) => items
            .into_iter()
            .map(|(key, value)| (key, floats(value)))
            .collect(),
        other => other,
    }
}

/// The example `name` as `T`, which knows every member of it.
fn exact<T: serde::Serialize + serde::de::DeserializeOwned>(name: &str) -> T {
    let example: Value = serde_json::from_str(block(&format!("json {name}"))).unwrap();
    let parsed: T = serde_json::from_value(example.clone()).unwrap();
    assert_eq!(
        floats(serde_json::to_value(&parsed).unwrap()),
        floats(example)
    );
    parsed
}

#[test]
fn the_metadata_examples_are_complete() {
    let table: toml::Table = toml::from_str(block("toml metadata")).unwrap();
    let details = table["provides"][0].as_table().unwrap();
    let book = MetadataType::from_details(details).unwrap();
    assert_eq!(book.id, "book");
    assert_eq!(book.fields[0].label_in("pl_PL"), "Tytuł");
    assert_eq!(book.fields[1].kind, FieldType::Number);
    let read: metadata::ReadParams = exact("metadata.read");
    assert_eq!(read.fields, ["title", "pages"]);
    let reply: metadata::ReadReply = exact("metadata.read result");
    assert_eq!(reply.values["pages"], 412);
    assert!(TEXT.contains(&format!("### `{}`", metadata::READ)));
    for (name, value) in [
        ("Fields of a metadata table", metadata::MAX_FIELDS),
        ("Characters of a text value of metadata", metadata::MAX_TEXT),
    ] {
        assert!(TEXT.contains(&format!("| {name} | {value} |")));
    }
}

#[test]
fn the_viewer_examples_are_complete() {
    let table: toml::Table = toml::from_str(block("toml viewer")).unwrap();
    let details = table["provides"][0].as_table().unwrap();
    let qoi = ViewerType::from_details(details).unwrap();
    assert_eq!(qoi.name_in("pl"), "Obraz QOI");
    assert!(qoi.is_picture() && qoi.thumbnails);
    for give in viewer::Give::ALL {
        assert!(
            TEXT.contains(&format!("`\"{}\"`", give.as_str())),
            "{give:?}"
        );
    }
    let picture: viewer::PictureParams = exact("viewer.picture");
    assert_eq!(picture.max_edge, Some(256));
    let info: viewer::PictureInfo = exact("viewer.picture partial");
    assert_eq!(info.layout().unwrap().bytes, 640 * 480 * 4);
    let show: viewer::ShowParams = exact("viewer.show");
    assert_eq!(show.source.path, None);
    let first: viewer::ShowPart = exact("viewer.show partial");
    assert_eq!(first.columns.unwrap().len(), 2);
    exact::<viewer::ShowPart>("viewer.show rows");
    exact::<viewer::ShowPart>("viewer.show spans");
    assert!(exact::<viewer::ShowReply>("viewer.show result").more);
    for method in [viewer::PICTURE, viewer::SHOW] {
        assert!(TEXT.contains(&format!("### `{method}`")), "{method}");
    }
    for (name, value) in [
        ("Width or height of a picture of a viewer", viewer::MAX_SIDE),
        ("Pixels of a picture of a viewer", viewer::MAX_PIXELS),
        ("Data of an `rgba` picture", viewer::MAX_RGBA_BYTES >> 20),
        ("Data of a `png` picture", viewer::MAX_PNG_BYTES >> 20),
        ("Text of a viewer", viewer::MAX_TEXT_BYTES >> 20),
        ("Markdown of a viewer", viewer::MAX_MARKDOWN_BYTES >> 20),
        ("Spans of a text of a viewer", viewer::MAX_SPANS as u64),
        ("Columns of a table of a viewer", viewer::MAX_COLUMNS as u64),
        ("Rows of a table of a viewer", viewer::MAX_ROWS as u64),
        ("Cells of a table of a viewer", viewer::MAX_CELLS as u64),
        ("Characters of a cell", viewer::MAX_CELL as u64),
    ] {
        let row = TEXT
            .lines()
            .find(|line| line.starts_with(&format!("| {name} |")))
            .unwrap_or_else(|| panic!("no limit “{name}”"));
        let digits: String = row.chars().filter(char::is_ascii_digit).collect();
        assert_eq!(digits, value.to_string(), "{row}");
    }
}

#[test]
fn the_archive_type_is_valid() {
    let table: toml::Table = toml::from_str(block("toml archive")).unwrap();
    let details = table["provides"][0].as_table().unwrap();
    let mail = ArchiveType::from_details(details).unwrap();
    assert_eq!(mail.name, "mail");
    assert_eq!(mail.label_in("pl_PL"), "Wiadomość e-mail");
    assert_eq!(mail.signatures[0].bytes, b"Received:");
    assert!(mail.check);
    assert!(AbilityOfArchive::ALL.iter().all(|it| mail.writing.can(*it)));
    assert!(mail.writing.encrypts && mail.writing.levels.is_some());
    for ability in AbilityOfArchive::ALL {
        assert!(TEXT.contains(&format!("`{}`", ability.as_str())));
    }
    let manifest = Manifest::parse(block("toml").as_bytes()).unwrap();
    assert_eq!(manifest.archive_types()[0].suffixes, [".notebook"]);
}

#[test]
fn the_archive_examples_are_complete() {
    let check: archive::CheckParams = exact("archive.check");
    assert_eq!(check.kind, "mail");
    let list: archive::ListParams = exact("archive.list");
    assert_eq!(list.folder, None);
    let members = exact::<archive::Members>("archive.list members").members;
    assert_eq!(members.len(), 6);
    assert_eq!(members[1].modified, Some(1_766_570_400.5));
    assert!(members[5].deferred);
    // Every member of a member is in the table.
    let every = archive::Member {
        name: Some(String::new()),
        name_base64: Some(String::new()),
        id: Some(String::new()),
        folder: true,
        deferred: true,
        size: Some(0),
        packed: Some(0),
        modified: Some(0.0),
        created: Some(0.0),
        accessed: Some(0.0),
        mode: Some(0),
        attributes: Some(0),
        crc32: Some(0),
        encrypted: Some(true),
        link: Some(String::new()),
        method: Some(String::new()),
        comment: Some(String::new()),
    };
    for key in serde_json::to_value(every)
        .unwrap()
        .as_object()
        .unwrap()
        .keys()
    {
        assert!(TEXT.contains(&format!("`{key}`")), "{key}");
    }
    let read: archive::MemberParams = exact("archive.read");
    assert_eq!(read.member, "2");
    let extract: archive::ExtractParams = exact("archive.extract");
    assert_eq!(extract.members.unwrap().len(), 3);
    let write: archive_write::WriteParams = exact("archive.write");
    let changes: Vec<Change> = exact("archive.write changes");
    assert_eq!(write.changes, changes.len() as u64);
    let sizes = changes.iter().map(|change| match change {
        Change::Add(addition) => addition.size.unwrap_or(0),
        _ => 0,
    });
    assert_eq!(write.size, sizes.sum::<u64>());
    let limit = format!(
        "| Highest level in `levels` | {} |",
        archive_write::MAX_LEVEL
    );
    assert!(TEXT.contains(&limit));
    let parts: Vec<Value> = serde_json::from_str(block("json archive.extract parts")).unwrap();
    for part in parts {
        assert_eq!(Part::from_value(part.clone()).unwrap().to_value(), part);
    }
    for method in [
        archive::CHECK,
        archive::LIST,
        archive::READ,
        archive::EXTRACT,
        archive_write::WRITE,
    ] {
        assert!(TEXT.contains(&format!("### `{method}`")), "{method}");
    }
    for size in [archive::HEAD_BYTES, archive::TAIL_BYTES] {
        assert!(TEXT.contains(&format!("in Base64, at most {size}.")));
    }
    assert!(TEXT.contains(&format!("1 to {} bytes", archive::MAX_MEMBER_ID)));
}

#[test]
fn the_file_system_is_valid() {
    let table: toml::Table = toml::from_str(block("toml filesystem")).unwrap();
    let details = table["provides"][0].as_table().unwrap();
    let mail = FileSystemType::from_details(details).unwrap();
    assert_eq!(mail.scheme, "mail");
    assert_eq!(mail.label_in("pl"), "Serwer poczty");
    assert_eq!(mail.requests, Requests::OnePerConnection);
    assert!(mail.can.contains(&Ability::Ranges));
    assert_eq!(mail.fields.len(), 5);
    assert_eq!(mail.fields[1].default(), Some(993.into()));
    for ability in Ability::ALL {
        let word = ability.as_str();
        assert!(TEXT.contains(&format!("| `{word}` |")), "{word}");
    }
}

#[test]
fn the_file_system_examples_are_complete() {
    let connect: filesystem::Place = exact("filesystem.connect");
    assert_eq!(connect.connection.unwrap().settings["port"], 993);
    let list: filesystem::PathParams = exact("filesystem.list");
    assert_eq!(list.path, "/INBOX");
    let entries = exact::<filesystem::Entries>("filesystem.list entries").entries;
    assert_eq!(entries.len(), 5);
    // The examples have every member, and the table too.
    let keys: std::collections::BTreeSet<String> = entries
        .iter()
        .flat_map(|entry| {
            let value = serde_json::to_value(entry).unwrap();
            value
                .as_object()
                .unwrap()
                .keys()
                .cloned()
                .collect::<Vec<_>>()
        })
        .collect();
    assert_eq!(keys.len(), 10);
    for key in keys {
        assert!(TEXT.contains(&format!("`{key}`")), "{key}");
    }
    let reply: filesystem::ListReply = exact("filesystem.list result");
    assert_eq!(reply.can.unwrap(), ["remove"]);
    exact::<filesystem::Entry>("filesystem.stat result");
    let read: filesystem::ReadParams = exact("filesystem.read");
    assert_eq!((read.offset, read.length), (4096, Some(262_144)));
    exact::<filesystem::Length>("filesystem.read result");
    let write: filesystem::WriteParams = exact("filesystem.write");
    assert_eq!(write.place.connection, None);
    exact::<filesystem::PathParams>("filesystem.create_folder");
    exact::<filesystem::RemoveParams>("filesystem.remove");
    exact::<filesystem::TargetParams>("filesystem.rename");
    exact::<filesystem::SetParams>("filesystem.set");
    exact::<filesystem::Space>("filesystem.space result");
    for method in filesystem::METHODS {
        assert!(TEXT.contains(&format!("`{method}`")), "{method}");
    }
    assert!(TEXT.contains(&format!("1 to {} bytes without `/`", filesystem::MAX_NAME)));
    let ask: AskParams = exact("ask");
    assert!(ask.choices[1].remember);
}
