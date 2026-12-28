//! Bare web addresses in text (`http://`, `https://`, `www.`), linked the way
//! GitHub does it. The work is linear in the length of the text: after a
//! possible address the search goes on behind the word it starts.

use super::super::preview::visible_target;
use super::{Inline, MAX_OUTPUT, MAX_TARGET, Run, style};

/// The prefixes an address starts with, and what its target needs in front.
const PREFIXES: [(&str, &str); 3] = [("http://", ""), ("https://", ""), ("www.", "http://")];

/// Turns the bare addresses of `runs` into links. Code, HTML, notes and texts
/// that are links already stay as they are. `output` counts what is kept, as
/// for all text of the document.
pub(super) fn link_addresses(runs: Inline, output: &mut usize) -> Inline {
    let plain = |run: &Run| {
        run.link.is_none() && run.style & (style::CODE | style::HTML | style::NOTE) == 0
    };
    let mut linked = Inline::with_capacity(runs.len());
    let mut rest = runs.into_iter().peekable();
    while let Some(run) = rest.next() {
        if !plain(&run) {
            linked.push(run);
            continue;
        }
        // The runs of one style are one text: it was only cut into events.
        let mut group = vec![run];
        while let Some(next) = rest.next_if(|next| plain(next) && next.style == group[0].style) {
            group.push(next);
        }
        // A change of style stands for the `*`, `_` or `~` of the source.
        let before = linked
            .last()
            .filter(|last| last.style == group[0].style)
            .and_then(|last| last.text.chars().next_back());
        let text: String = group.iter().map(|run| run.text.as_str()).collect();
        let found = addresses(&text, before);
        if found.is_empty() || *output >= MAX_OUTPUT {
            linked.append(&mut group);
            continue;
        }
        let style = group[0].style;
        let mut done = 0;
        for (start, end, scheme) in found {
            let target = format!("{scheme}{}", &text[start..end]);
            if target.len() > MAX_TARGET || *output >= MAX_OUTPUT {
                continue;
            }
            let target = visible_target(&target);
            *output += 128 + target.len();
            if start > done {
                linked.push(Run {
                    text: text[done..start].to_owned(),
                    style,
                    link: None,
                });
            }
            linked.push(Run {
                text: text[start..end].to_owned(),
                style,
                link: Some(target.into()),
            });
            done = end;
        }
        if done < text.len() {
            linked.push(Run {
                text: text[done..].to_owned(),
                style,
                link: None,
            });
        }
    }
    linked
}

/// Where the addresses of `text` are, and what each target needs in front.
/// `before` is the character in front of the text.
fn addresses(text: &str, mut before: Option<char>) -> Vec<(usize, usize, &'static str)> {
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(next) = text[at..].chars().next() {
        let allowed =
            before.is_none_or(|c| c.is_whitespace() || matches!(c, '*' | '_' | '~' | '('));
        let prefix = allowed
            .then(|| {
                PREFIXES.iter().find(|(prefix, _)| {
                    text.as_bytes()[at..]
                        .get(..prefix.len())
                        .is_some_and(|start| start.eq_ignore_ascii_case(prefix.as_bytes()))
                })
            })
            .flatten();
        let Some(&(prefix, scheme)) = prefix else {
            before = Some(next);
            at += next.len_utf8();
            continue;
        };
        let word = text[at..]
            .find(|c: char| c.is_whitespace() || c == '<')
            .map_or(&text[at..], |end| &text[at..at + end]);
        let address = trimmed(word);
        if address.len() > prefix.len() && has_domain(&address[prefix.len()..]) {
            found.push((at, at + address.len(), scheme));
        }
        before = word.chars().next_back();
        at += word.len();
    }
    found
}

/// `word` without the punctuation at its end, and without closing
/// parentheses that nothing opened.
fn trimmed(word: &str) -> &str {
    let count = |wanted| word.bytes().filter(|&byte| byte == wanted).count();
    let (opened, mut closed) = (count(b'('), count(b')'));
    let mut end = word.len();
    while let Some(&last) = word.as_bytes()[..end].last() {
        match last {
            b'?' | b'!' | b'.' | b',' | b':' | b';' | b'*' | b'_' | b'~' | b'\'' | b'"' => {}
            b')' if closed > opened => closed -= 1,
            _ => break,
        }
        end -= 1;
    }
    &word[..end]
}

/// Whether a domain starts `rest`: without `_` in its last two parts.
fn has_domain(rest: &str) -> bool {
    let end = rest
        .find(|c: char| !(c.is_alphanumeric() || matches!(c, '-' | '_' | '.')))
        .unwrap_or(rest.len());
    let domain = &rest[..end];
    domain.starts_with(char::is_alphanumeric)
        && !domain.rsplit('.').take(2).any(|part| part.contains('_'))
}
