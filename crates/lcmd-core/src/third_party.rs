//! The third-party notices in `THIRD_PARTY_LICENSES.txt`, written by
//! `cargo xtask licenses` and shown in the About dialog.
//!
//! The file is a preamble followed by records. A record starts with a line
//! made of [`SEPARATOR`] and the record kind: `library` and `crate` records
//! hold `key: value` lines (`text: N FILE` once per licence file), and a
//! `text N` record holds a licence text verbatim.

use std::collections::BTreeMap;

use thiserror::Error;

/// The notices file as committed at the root of the repository.
pub const NOTICES: &str = include_str!("../../../THIRD_PARTY_LICENSES.txt");

/// Starts every record header line.
pub const SEPARATOR: &str = "================================================================ ";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComponentKind {
    /// A system library linked at run time.
    Library,
    /// A Rust crate compiled into lcmd.
    Crate,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Component {
    pub kind: ComponentKind,
    pub name: String,
    pub version: Option<String>,
    /// An SPDX licence expression.
    pub license: String,
    pub repository: String,
    pub authors: Option<String>,
    /// (text id, file name the text comes from)
    pub texts: Vec<(u32, String)>,
}

impl Component {
    /// "name version", or the name alone.
    #[must_use]
    pub fn label(&self) -> String {
        match &self.version {
            Some(version) => format!("{} {version}", self.name),
            None => self.name.clone(),
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Notices {
    pub components: Vec<Component>,
    pub texts: BTreeMap<u32, String>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ParseError {
    #[error("line {line}: {message}")]
    Invalid { line: usize, message: &'static str },
    #[error("text {0} is referenced but missing")]
    MissingText(u32),
}

impl Notices {
    /// Parses a notices file.
    ///
    /// # Errors
    /// Fails on an unknown record or key, a record without a name, licence
    /// or repository, and a reference to a text that is not in the file.
    pub fn parse(input: &str) -> Result<Self, ParseError> {
        let mut notices = Self::default();
        let mut current: Option<Record> = None;
        for (index, line) in input.lines().enumerate() {
            let number = index + 1;
            if let Some(header) = line.strip_prefix(SEPARATOR) {
                if let Some(record) = current.take() {
                    record.finish(&mut notices)?;
                }
                current = Some(Record::start(header, number)?);
            } else if let Some(record) = current.as_mut() {
                record.push(line, number)?;
            }
        }
        if let Some(record) = current {
            record.finish(&mut notices)?;
        }
        for component in &notices.components {
            for (id, _) in &component.texts {
                if !notices.texts.contains_key(id) {
                    return Err(ParseError::MissingText(*id));
                }
            }
        }
        Ok(notices)
    }

    /// The embedded notices of this build.
    ///
    /// # Errors
    /// Fails only if the committed file is malformed (a test guards this).
    pub fn embedded() -> Result<Self, ParseError> {
        Self::parse(NOTICES)
    }
}

enum Record {
    Component {
        kind: ComponentKind,
        line: usize,
        fields: Vec<(String, String)>,
    },
    Text {
        id: u32,
        lines: Vec<String>,
    },
}

impl Record {
    fn start(header: &str, line: usize) -> Result<Self, ParseError> {
        let invalid = |message| ParseError::Invalid { line, message };
        match header {
            "library" | "crate" => Ok(Self::Component {
                kind: if header == "library" {
                    ComponentKind::Library
                } else {
                    ComponentKind::Crate
                },
                line,
                fields: Vec::new(),
            }),
            _ => {
                let id = header
                    .strip_prefix("text ")
                    .and_then(|id| id.parse().ok())
                    .ok_or_else(|| invalid("unknown record"))?;
                Ok(Self::Text {
                    id,
                    lines: Vec::new(),
                })
            }
        }
    }

    fn push(&mut self, text: &str, line: usize) -> Result<(), ParseError> {
        match self {
            Self::Text { lines, .. } => lines.push(text.to_owned()),
            Self::Component { fields, .. } => {
                if text.is_empty() {
                    return Ok(());
                }
                let (key, value) = text.split_once(": ").ok_or(ParseError::Invalid {
                    line,
                    message: "expected `key: value`",
                })?;
                fields.push((key.to_owned(), value.to_owned()));
            }
        }
        Ok(())
    }

    fn finish(self, notices: &mut Notices) -> Result<(), ParseError> {
        match self {
            Self::Text { id, mut lines } => {
                while lines.last().is_some_and(String::is_empty) {
                    lines.pop();
                }
                notices.texts.insert(id, lines.join("\n"));
            }
            Self::Component { kind, line, fields } => {
                let invalid = |message| ParseError::Invalid { line, message };
                let mut component = Component {
                    kind,
                    name: String::new(),
                    version: None,
                    license: String::new(),
                    repository: String::new(),
                    authors: None,
                    texts: Vec::new(),
                };
                for (key, value) in fields {
                    match key.as_str() {
                        "name" => component.name = value,
                        "version" => component.version = Some(value),
                        "license" => component.license = value,
                        "repository" => component.repository = value,
                        "authors" => component.authors = Some(value),
                        "text" => {
                            let (id, file) = value.split_once(' ').unwrap_or((&value, ""));
                            let id = id.parse().map_err(|_| invalid("bad text id"))?;
                            component.texts.push((id, file.to_owned()));
                        }
                        _ => return Err(invalid("unknown key")),
                    }
                }
                if component.name.is_empty()
                    || component.license.is_empty()
                    || component.repository.is_empty()
                {
                    return Err(invalid("a name, license and repository are required"));
                }
                notices.components.push(component);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> String {
        format!(
            "Preamble\n\n{SEPARATOR}library\nname: GTK\nlicense: LGPL-2.1-or-later\n\
             repository: https://gitlab.gnome.org/GNOME/gtk\ntext: 1 COPYING\n\n\
             {SEPARATOR}crate\nname: zip\nversion: 9.9.0\nlicense: MIT\n\
             repository: https://github.com/zip-rs/zip2\nauthors: A, B\n\
             text: 1 LICENSE\ntext: 2 nested/COPYING\n\n\
             {SEPARATOR}text 1\nLine one\n\n  indented\n\n\
             {SEPARATOR}text 2\nOther\n"
        )
    }

    #[test]
    fn parses_records_and_texts() {
        let notices = Notices::parse(&sample()).unwrap();
        assert_eq!(notices.components.len(), 2);
        let zip = &notices.components[1];
        assert_eq!(zip.kind, ComponentKind::Crate);
        assert_eq!(zip.label(), "zip 9.9.0");
        assert_eq!(zip.authors.as_deref(), Some("A, B"));
        assert_eq!(
            zip.texts,
            vec![(1, "LICENSE".to_owned()), (2, "nested/COPYING".to_owned())]
        );
        assert_eq!(notices.components[0].label(), "GTK");
        assert_eq!(notices.texts[&1], "Line one\n\n  indented");
        assert_eq!(notices.texts[&2], "Other");
    }

    #[test]
    fn rejects_missing_texts_and_unknown_keys() {
        let missing = sample().replace("text: 2 nested", "text: 3 nested");
        assert_eq!(Notices::parse(&missing), Err(ParseError::MissingText(3)));
        let unknown = sample().replace("authors: A, B", "colour: red");
        assert!(matches!(
            Notices::parse(&unknown),
            Err(ParseError::Invalid { .. })
        ));
        let header = format!("{SEPARATOR}widget\n");
        assert!(Notices::parse(&header).is_err());
    }

    /// The committed file parses, every crate has a licence text and a
    /// repository, and the GTK stack is listed.
    #[test]
    fn embedded_notices_are_complete() {
        let notices = Notices::embedded().unwrap();
        let crates: Vec<_> = notices
            .components
            .iter()
            .filter(|c| c.kind == ComponentKind::Crate)
            .collect();
        assert!(crates.len() > 50);
        for component in &notices.components {
            assert!(
                !component.texts.is_empty(),
                "{} has no licence text",
                component.name
            );
            assert!(
                component.repository.starts_with("https://"),
                "{}",
                component.name
            );
        }
        for name in ["gtk4", "libadwaita", "zip"] {
            assert!(crates.iter().any(|c| c.name == name), "{name} missing");
        }
        for name in ["GTK", "libadwaita", "GLib"] {
            assert!(
                notices
                    .components
                    .iter()
                    .any(|c| c.kind == ComponentKind::Library && c.name == name),
                "{name} missing"
            );
        }
        assert!(notices.texts.values().all(|text| !text.is_empty()));
    }
}
