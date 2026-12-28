//! The examples of "Commands" in `docs/PLUGIN_PROTOCOL.md` are what the code
//! does.

use lcmd_plugin_protocol::Manifest;
use lcmd_plugin_protocol::command::{self, RunParams, RunReply, Target};
use serde_json::Value;

const TEXT: &str = include_str!("../../../docs/PLUGIN_PROTOCOL.md");

/// The content of the code block that starts with this line.
fn block(start: &str) -> &'static str {
    let fence = format!("```{start}\n");
    let text = TEXT.split_once(&fence).expect("the block exists").1;
    text.split_once("\n```").unwrap().0
}

#[test]
fn the_command_is_valid() {
    let text = format!(
        "id = 'x'\nname = 'X'\nversion = '1'\nprotocol = 1\n\
         [program]\nfile = 'x'\n{}",
        block("toml command")
    );
    let commands = Manifest::parse(text.as_bytes()).unwrap().commands();
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].target, Target::Files);
    assert_eq!(commands[0].title_in("pl"), "Policz wiersze");
}

#[test]
fn the_examples_are_complete() {
    let example: Value = serde_json::from_str(block("json command.run")).unwrap();
    let params: RunParams = serde_json::from_value(example.clone()).unwrap();
    assert_eq!(serde_json::to_value(&params).unwrap(), example);
    let example: Value = serde_json::from_str(block("json command.run-result")).unwrap();
    let reply = RunReply::from_value(example.clone()).unwrap();
    assert_eq!(serde_json::to_value(&reply).unwrap(), example);
    assert!(TEXT.contains(&format!("### `{}`", command::RUN)));
}

#[test]
fn the_limits_are_documented() {
    for part in [
        format!("at most {} characters; shown", command::MAX_MESSAGE_TEXT),
        format!("at most {} KiB. |", command::MAX_RESULT_TEXT / 1024),
        format!("At most {} folders", command::MAX_REFRESH),
        format!("At most {} names", command::MAX_SELECT),
        format!(
            "at most {} KiB) and `place`",
            command::MAX_RESULT_PATH / 1024
        ),
        "at most 10,000".to_owned(),
    ] {
        assert!(TEXT.contains(&part), "{part}");
    }
    assert_eq!(command::MAX_ITEMS, 10_000);
}
