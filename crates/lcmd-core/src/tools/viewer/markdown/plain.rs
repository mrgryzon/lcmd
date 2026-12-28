//! A rendered document as plain text, for the clipboard: the visible text,
//! block by block, with list markers and tables that stay readable.
//!
//! The units of a selection are the blocks; a byte offset is one in the text a
//! block shows ([`Block::shown_text`]), the cells of a table row joined by tabs.

use super::{Block, BlockKind, Document, Inline, Marker};
use crate::viewer::selection::{Selection, floor_boundary};

fn inline(runs: &Inline) -> String {
    runs.iter().map(|run| run.text.as_str()).collect()
}

impl Block {
    /// The text of the block as shown, without its marker; none when it shows
    /// none.
    #[must_use]
    pub fn shown_text(&self) -> Option<String> {
        let text = match &self.kind {
            BlockKind::Paragraph(runs) | BlockKind::Heading { text: runs, .. } => inline(runs),
            BlockKind::Code { text, .. } => text.clone(),
            BlockKind::Html(html) => html.clone(),
            BlockKind::Row { cells, .. } => cells.iter().map(inline).collect::<Vec<_>>().join("\t"),
            BlockKind::Picture { alt, link, .. } => match link {
                Some(link) if alt.is_empty() => link.to_string(),
                Some(link) => format!("{alt}\n{link}"),
                None if alt.is_empty() => return None,
                None => alt.clone(),
            },
            BlockKind::Rule => return None,
        };
        Some(text.replace('\0', "\u{fffd}"))
    }

    fn list_marker(&self) -> Option<String> {
        Some(match self.marker? {
            Marker::Bullet => "•".to_owned(),
            Marker::Number(number) => format!("{number}."),
            Marker::Task(true) => "☑".to_owned(),
            Marker::Task(false) => "☐".to_owned(),
            Marker::Footnote(number) => format!("[{number}]"),
        })
    }
}

/// What comes between a block and the one before it.
fn separator(previous: &Block, block: &Block) -> &'static str {
    let joined = block.joined
        && std::mem::discriminant(&previous.kind) == std::mem::discriminant(&block.kind);
    match &block.kind {
        // The pieces of a long block are one block again.
        BlockKind::Paragraph(_) | BlockKind::Heading { .. } if joined => "",
        BlockKind::Code { .. } | BlockKind::Html(_) if joined => {
            if previous.mid_line {
                ""
            } else {
                "\n"
            }
        }
        BlockKind::Row { header: false, .. } if matches!(previous.kind, BlockKind::Row { .. }) => {
            "\n"
        }
        _ if previous.indent > 0 && block.indent > 0 && block.marker.is_some() => "\n",
        _ => "\n\n",
    }
}

impl Document {
    /// The selected text of the document as it is shown. The whole document
    /// ends with a line break.
    #[must_use]
    pub fn text_between(&self, selection: Selection) -> String {
        let mut out = String::new();
        if selection.is_empty() {
            return out;
        }
        let (start, end) = selection.range();
        let first = usize::try_from(start.unit).unwrap_or(usize::MAX);
        let mut before: Option<&Block> = None;
        for (number, block) in self.blocks.iter().enumerate().skip(first) {
            let unit = number as u64;
            if unit > end.unit {
                break;
            }
            let Some(text) = block.shown_text() else {
                continue;
            };
            let separator = before.map(|previous| separator(previous, block));
            if let Some(separator) = separator {
                out.push_str(separator);
            }
            before = Some(block);
            // The pieces of one block are not indented again.
            let continues = matches!(separator, Some(""));
            let indent = "  ".repeat(usize::from(block.indent));
            let from = if unit == start.unit {
                floor_boundary(&text, start.col)
            } else {
                0
            };
            // The marker goes with the start of its text.
            if from == 0 && !continues {
                match block.list_marker() {
                    Some(marker) => {
                        out.push_str(&"  ".repeat(usize::from(block.indent.saturating_sub(1))));
                        out.push_str(&marker);
                        out.push(' ');
                    }
                    None => out.push_str(&indent),
                }
            }
            for (line, part) in selection.cut(unit, &text).split('\n').enumerate() {
                if line > 0 {
                    out.push('\n');
                    out.push_str(&indent);
                }
                out.push_str(part);
            }
        }
        if end.unit >= self.blocks.len() as u64 && !out.is_empty() {
            out.push('\n');
        }
        out
    }

    /// The whole text of the document.
    #[must_use]
    pub fn plain_text(&self) -> String {
        self.text_between(Selection::ALL)
    }
}

#[cfg(test)]
mod tests {
    use crate::CancelToken;
    use crate::viewer::markdown::{Document, parse};
    use crate::viewer::selection::{Pos, Selection};

    fn document(source: &str) -> Document {
        parse(source, false, &CancelToken::default()).unwrap()
    }

    fn plain(source: &str) -> String {
        document(source).plain_text()
    }

    #[test]
    fn blocks_lists_and_tables_are_readable() {
        assert_eq!(
            plain(
                "# Title\n\nSome *styled* [link](https://example.org) text.\n\n\
                 - one\n- two\n  1. inner\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n\
                 ```\nlet x;\n  y\n```\n\n---\n\nend\n"
            ),
            "Title\n\nSome styled link text.\n\n• one\n• two\n  1. inner\n\n\
             a\tb\n1\t2\n\nlet x;\n  y\n\nend\n"
        );
    }

    #[test]
    fn long_pieces_are_joined_without_breaks() {
        let paragraph = "word ".repeat(3000);
        assert_eq!(plain(&paragraph), format!("{}\n", paragraph.trim_end()));
        let code = "x = 1\n".repeat(200);
        assert_eq!(plain(&format!("```\n{code}```\n")), code);
        let line = "y".repeat(10_000);
        assert_eq!(plain(&format!("```\n{line}\n```\n")), format!("{line}\n"));
        let html = format!("<p>{}</p>", "h".repeat(10_000));
        assert_eq!(plain(&html), format!("{html}\n"));
    }

    #[test]
    fn a_part_starts_and_ends_within_blocks() {
        let document = document("# Title\n\nalpha beta\n\n- one\n- two\n");
        let selection = Selection {
            anchor: Pos::new(1, 6),
            head: Pos::new(3, 2),
        };
        assert_eq!(document.text_between(selection), "beta\n\n• one\n• tw");
    }
}
