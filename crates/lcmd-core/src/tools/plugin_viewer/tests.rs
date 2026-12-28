use std::collections::HashMap;

use super::read::spans_of_line;
use crate::viewer::syntax::{Span, TokenKind};

#[test]
fn spans_are_kept_inside_the_line_and_on_its_characters() {
    let span = |start, end| Span {
        start,
        end,
        kind: TokenKind::Keyword,
    };
    // "é" is two bytes.
    let spans = HashMap::from([(
        3,
        vec![span(4, 90), span(0, 2), span(1, 3), span(2, 3), span(5, 6)],
    )]);
    assert_eq!(spans_of_line(&spans, 3, "abé cd"), [span(0, 2), span(4, 7)]);
    assert_eq!(spans_of_line(&spans, 2, "abé cd"), []);
}
