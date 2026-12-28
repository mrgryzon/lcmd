//! The examples of `docs/guide/skins.md` are skins that work: every `toml`
//! block is read without a message and every `css` block is accepted.

use lcmd_core::appearance::skin::{self, Mode, palette, sanitize};

const GUIDE: &str = include_str!("../../../docs/guide/skins.md");

/// The fenced blocks of `language`.
fn blocks(language: &str) -> Vec<String> {
    let start = format!("```{language}");
    let mut found = Vec::new();
    let mut lines = GUIDE.lines();
    while let Some(line) = lines.next() {
        if line == start {
            let block: Vec<_> = lines.by_ref().take_while(|line| *line != "```").collect();
            found.push(block.join("\n"));
        }
    }
    found
}

#[test]
fn the_toml_examples_are_read_without_a_message() {
    let examples = blocks("toml");
    assert_eq!(examples.len(), 4);
    for example in &examples {
        let (read, messages) = skin::parse(example, "skin.toml");
        assert_eq!(messages, Vec::<String>::new(), "{example}");
        for mode in [Mode::Light, Mode::Dark] {
            let derived = palette::derive(&read, mode, palette::Accent::Skin);
            assert_eq!(derived.messages, Vec::<String>::new(), "{example}");
        }
    }
    let (first, _) = skin::parse(&examples[0], "skin.toml");
    assert_eq!(first.only_mode(), Some(Mode::Light));
}

#[test]
fn the_css_examples_are_accepted() {
    let folder = tempfile::tempdir().unwrap();
    let examples = blocks("css");
    assert_ne!(examples, Vec::<String>::new());
    for example in &examples {
        sanitize::check(example, folder.path()).unwrap();
    }
}

#[test]
fn every_colour_key_and_the_limits_are_documented() {
    for key in skin::COLOR_KEYS {
        assert!(GUIDE.contains(&format!("`{key}`")), "{key}");
    }
    for limit in [skin::MAX_TOML_BYTES, skin::MAX_CSS_BYTES] {
        assert!(GUIDE.contains(&format!("{} KiB", limit / 1024)), "{limit}");
    }
}
