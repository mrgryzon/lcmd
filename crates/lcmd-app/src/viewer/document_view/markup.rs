//! The Pango markup of a text of a rendered document. All text of the
//! document is escaped here; nothing of it is read as markup.

use std::fmt::Write as _;

use lcmd_core::viewer::markdown::{Run, style};

/// Text safe for markup and for GTK (which takes no NUL bytes).
fn escaped(text: &str) -> String {
    glib::markup_escape_text(&text.replace('\0', "\u{fffd}")).to_string()
}

/// The markup of `runs`; code is set in `code_family`, inline code with the
/// attributes `tints` for its background: outside links and in them.
pub(super) fn markup(runs: &[Run], code_family: &str, tints: &[String; 2]) -> String {
    let mut markup = String::new();
    let code_family = escaped(code_family);
    for group in runs.chunk_by(|a, b| a.link == b.link) {
        let link = group.first().and_then(|run| run.link.as_deref());
        let code_tint = &tints[usize::from(link.is_some())];
        if let Some(target) = link {
            let target = escaped(target);
            let _ = write!(markup, "<a href=\"{target}\" title=\"{target}\">");
        }
        for run in group {
            let mut open = String::new();
            let mut close = Vec::new();
            let mut tag = |start: &str, end: &'static str| {
                open.push_str(start);
                close.push(end);
            };
            let has = |bit| run.style & bit != 0;
            if has(style::EMPHASIS | style::NOTE) {
                tag("<i>", "</i>");
            }
            if has(style::STRONG) {
                tag("<b>", "</b>");
            }
            if has(style::STRIKE) {
                tag("<s>", "</s>");
            }
            if has(style::SUPERSCRIPT) {
                tag("<sup>", "</sup>");
            }
            if has(style::CODE) {
                tag(
                    &format!("<span face=\"{code_family}\" {code_tint}>"),
                    "</span>",
                );
            } else if has(style::HTML) {
                tag(&format!("<span face=\"{code_family}\">"), "</span>");
            }
            if has(style::HTML | style::NOTE) {
                tag("<span alpha=\"65%\">", "</span>");
            }
            markup.push_str(&open);
            markup.push_str(&escaped(&run.text));
            for end in close.iter().rev() {
                markup.push_str(end);
            }
        }
        if link.is_some() {
            markup.push_str("</a>");
        }
    }
    markup
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn text_of_the_document_is_never_markup() {
        let runs = [Run {
            text: "</a><b>&\0".into(),
            style: style::STRONG,
            link: Some(Arc::from("http://x/\"><b>")),
        }];
        let tints = ["background=\"#000000\"".to_owned(), String::new()];
        let markup = markup(&runs, "Mono\"'<", &tints);
        assert_eq!(
            markup,
            "<a href=\"http://x/&quot;&gt;&lt;b&gt;\" title=\"http://x/&quot;&gt;&lt;b&gt;\">\
             <b>&lt;/a&gt;&lt;b&gt;&amp;\u{fffd}</b></a>"
        );
    }
}
