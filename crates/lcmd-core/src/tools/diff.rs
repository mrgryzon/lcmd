//! Pure text and binary diffing for the side-by-side compare view of the
//! Synchronize window. No I/O and no GUI types.
//!
//! # Algorithm
//!
//! Lines are first mapped to small integer ids (equal text, ignoring the line
//! terminator, gives equal ids), then diffed with Myers' O(ND) algorithm in its
//! linear-space "middle snake" divide-and-conquer form (E. Myers, "An O(ND)
//! Difference Algorithm and Its Variations", 1986). Common prefixes and suffixes
//! are trimmed first, which makes the typical "few edits in a big file" case close
//! to linear. The worst case (everything different) is O((N+M)·D), so each
//! middle-snake search is bounded to [`MAX_EDIT_DISTANCE`] edits: a sub-range that
//! needs more than that is reported as one replaced block instead of being
//! minimised. Myers was chosen over patience/histogram because it yields minimal
//! edit scripts, needs no uniqueness heuristics, and the bound keeps it fast.
//!
//! Line terminators are ignored when lines are matched, so a file with CRLF and
//! the same file with LF show no changes (see [`line_key`]); the terminators stay
//! in the lines, and copying a change brings the source's terminators along.
//! Differences that exist only in terminators or the final newline are therefore
//! invisible to the diff; callers compare the raw bytes to report them.

use std::collections::HashMap;
use std::ops::Range;

/// Largest edit distance one middle-snake search explores before the range is
/// given up and reported as a single replaced block.
pub const MAX_EDIT_DISTANCE: usize = 4_000;

/// A run of lines that differs: `left` lines of the left text correspond to
/// `right` lines of the right text. Either range may be empty (a pure insertion
/// or deletion), never both.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hunk {
    pub left: Range<usize>,
    pub right: Range<usize>,
}

/// What a hunk looks like in the two panes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HunkKind {
    /// Lines only on the left.
    LeftOnly,
    /// Lines only on the right.
    RightOnly,
    /// Lines on both sides that differ.
    Changed,
}

impl Hunk {
    #[must_use]
    pub fn kind(&self) -> HunkKind {
        if self.right.is_empty() {
            HunkKind::LeftOnly
        } else if self.left.is_empty() {
            HunkKind::RightOnly
        } else {
            HunkKind::Changed
        }
    }

    /// Number of aligned rows the hunk occupies (the longer side).
    #[must_use]
    pub fn rows(&self) -> usize {
        self.left.len().max(self.right.len())
    }
}

/// Splits `text` into lines that keep their terminator (`\n` or `\r\n`). The
/// last line has none when the text does not end in a newline. Joining the
/// result gives the text back exactly.
#[must_use]
pub fn split_lines(text: &str) -> Vec<String> {
    text.split_inclusive('\n').map(str::to_owned).collect()
}

/// Concatenates lines made by [`split_lines`].
#[must_use]
pub fn join_lines(lines: &[String]) -> String {
    lines.concat()
}

/// The text of a line without its terminator; what lines are matched on.
#[must_use]
pub fn line_key(line: &str) -> &str {
    let line = line.strip_suffix('\n').unwrap_or(line);
    line.strip_suffix('\r').unwrap_or(line)
}

/// Diffs two line lists and returns the differing hunks in order.
#[must_use]
pub fn diff_lines<'a>(left: &'a [String], right: &'a [String]) -> Vec<Hunk> {
    let mut ids: HashMap<&str, u32> = HashMap::new();
    let mut intern = |lines: &'a [String]| -> Vec<u32> {
        lines
            .iter()
            .map(|line| {
                let next = u32::try_from(ids.len()).unwrap_or(u32::MAX);
                *ids.entry(line_key(line)).or_insert(next)
            })
            .collect()
    };
    let left_ids = intern(left);
    let right_ids = intern(right);
    hunks_from_matches(&matches(&left_ids, &right_ids), left.len(), right.len())
}

/// A block of equal elements: `len` elements at `left` and `right`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Match {
    left: usize,
    right: usize,
    len: usize,
}

fn hunks_from_matches(matches: &[Match], left_len: usize, right_len: usize) -> Vec<Hunk> {
    let mut hunks = Vec::new();
    let (mut left, mut right) = (0, 0);
    for found in matches {
        if found.left > left || found.right > right {
            hunks.push(Hunk {
                left: left..found.left,
                right: right..found.right,
            });
        }
        left = found.left + found.len;
        right = found.right + found.len;
    }
    if left < left_len || right < right_len {
        hunks.push(Hunk {
            left: left..left_len,
            right: right..right_len,
        });
    }
    hunks
}

/// The equal blocks of an edit script, in order, adjacent blocks merged.
fn matches(left: &[u32], right: &[u32]) -> Vec<Match> {
    let mut found = Vec::new();
    conquer(left, right, 0, 0, &mut found);
    let mut merged: Vec<Match> = Vec::with_capacity(found.len());
    for block in found {
        if let Some(last) = merged.last_mut()
            && last.left + last.len == block.left
            && last.right + last.len == block.right
        {
            last.len += block.len;
        } else {
            merged.push(block);
        }
    }
    merged
}

fn conquer(left: &[u32], right: &[u32], left_at: usize, right_at: usize, out: &mut Vec<Match>) {
    let prefix = left
        .iter()
        .zip(right)
        .take_while(|(left, right)| left == right)
        .count();
    if prefix > 0 {
        out.push(Match {
            left: left_at,
            right: right_at,
            len: prefix,
        });
    }
    let (left, right) = (&left[prefix..], &right[prefix..]);
    let suffix = left
        .iter()
        .rev()
        .zip(right.iter().rev())
        .take_while(|(left, right)| left == right)
        .count();
    let (left_mid, right_mid) = (&left[..left.len() - suffix], &right[..right.len() - suffix]);
    let (mid_left_at, mid_right_at) = (left_at + prefix, right_at + prefix);
    if !left_mid.is_empty()
        && !right_mid.is_empty()
        && let Some((x, y)) = middle_snake(left_mid, right_mid)
        && (x, y) != (0, 0)
        && (x, y) != (left_mid.len(), right_mid.len())
    {
        conquer(
            &left_mid[..x],
            &right_mid[..y],
            mid_left_at,
            mid_right_at,
            out,
        );
        conquer(
            &left_mid[x..],
            &right_mid[y..],
            mid_left_at + x,
            mid_right_at + y,
            out,
        );
    }
    if suffix > 0 {
        out.push(Match {
            left: left_at + prefix + left_mid.len(),
            right: right_at + prefix + right_mid.len(),
            len: suffix,
        });
    }
}

/// Diagonal-indexed furthest-reaching array of the Myers algorithm.
struct Furthest {
    offset: isize,
    data: Vec<isize>,
}

impl Furthest {
    fn new(max_d: usize) -> Self {
        let offset = isize::try_from(max_d).unwrap_or(isize::MAX) + 1;
        Self {
            offset,
            data: vec![0; usize::try_from(2 * offset + 2).unwrap_or(0)],
        }
    }
    fn get(&self, k: isize) -> isize {
        self.data[usize::try_from(k + self.offset).unwrap_or(0)]
    }
    fn set(&mut self, k: isize, value: isize) {
        let index = usize::try_from(k + self.offset).unwrap_or(0);
        self.data[index] = value;
    }
}

/// Finds a point `(x, y)` on an optimal path that splits the problem in two
/// smaller ones. `None` when more than [`MAX_EDIT_DISTANCE`] edits are needed.
#[allow(
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::many_single_char_names
)]
fn middle_snake(a: &[u32], b: &[u32]) -> Option<(usize, usize)> {
    let n = a.len() as isize;
    let m = b.len() as isize;
    let delta = n - m;
    let odd = delta & 1 == 1;
    let max_d = (((n + m + 1) / 2 + 1) as usize).min(MAX_EDIT_DISTANCE);
    let mut vf = Furthest::new(max_d);
    let mut vb = Furthest::new(max_d);
    vf.set(1, 0);
    vb.set(1, 0);
    for d in 0..=(max_d as isize) {
        let mut k = -d;
        while k <= d {
            let mut x = if k == -d || (k != d && vf.get(k - 1) < vf.get(k + 1)) {
                vf.get(k + 1)
            } else {
                vf.get(k - 1) + 1
            };
            let mut y = x - k;
            let (x0, y0) = (x, y);
            while x < n && y < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            vf.set(k, x);
            if odd && (k - delta).abs() < d && x + vb.get(-(k - delta)) >= n {
                return Some((x0 as usize, y0 as usize));
            }
            k += 2;
        }
        let mut k = -d;
        while k <= d {
            let mut x = if k == -d || (k != d && vb.get(k - 1) < vb.get(k + 1)) {
                vb.get(k + 1)
            } else {
                vb.get(k - 1) + 1
            };
            let mut y = x - k;
            while x < n && y < m && a[(n - 1 - x) as usize] == b[(m - 1 - y) as usize] {
                x += 1;
                y += 1;
            }
            vb.set(k, x);
            if !odd && (k - delta).abs() <= d && x + vf.get(-(k - delta)) >= n {
                return Some(((n - x) as usize, (m - y) as usize));
            }
            k += 2;
        }
    }
    None
}

/// Changed character ranges of the left and of the right line.
pub type CharChanges = (Vec<Range<usize>>, Vec<Range<usize>>);

/// Character-level differences inside two lines, as ranges of character (not
/// byte) indices of changed characters on each side. `None` when the lines are
/// too long or too dissimilar for the highlight to mean anything; the caller
/// then marks the whole line only.
#[must_use]
pub fn char_diff(left: &str, right: &str) -> Option<CharChanges> {
    const MAX_CHARS: usize = 2_000;
    let left: Vec<u32> = line_key(left).chars().map(u32::from).collect();
    let right: Vec<u32> = line_key(right).chars().map(u32::from).collect();
    if left.len() > MAX_CHARS || right.len() > MAX_CHARS {
        return None;
    }
    let found = matches(&left, &right);
    let equal: usize = found.iter().map(|block| block.len).sum();
    // Fewer than a third of the characters in common: a whole-line change.
    if equal * 3 < left.len().max(right.len()) {
        return None;
    }
    let hunks = hunks_from_matches(&found, left.len(), right.len());
    Some((
        hunks
            .iter()
            .filter(|hunk| !hunk.left.is_empty())
            .map(|hunk| hunk.left.clone())
            .collect(),
        hunks
            .iter()
            .filter(|hunk| !hunk.right.is_empty())
            .map(|hunk| hunk.right.clone())
            .collect(),
    ))
}

/// One display row of the side-by-side view: the left and right line (if any)
/// shown on it and the hunk it belongs to. The shorter side of a hunk gets
/// filler rows (`None`) so both panes stay aligned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AlignedRow {
    pub left: Option<usize>,
    pub right: Option<usize>,
    pub hunk: Option<usize>,
}

/// Lays two line lists out in rows given their hunks.
#[must_use]
pub fn align(left_len: usize, right_len: usize, hunks: &[Hunk]) -> Vec<AlignedRow> {
    let mut rows = Vec::with_capacity(left_len.max(right_len));
    let (mut left, mut right) = (0, 0);
    let equal = |rows: &mut Vec<AlignedRow>, left: &mut usize, right: &mut usize, to: usize| {
        while *left < to {
            rows.push(AlignedRow {
                left: Some(*left),
                right: Some(*right),
                hunk: None,
            });
            *left += 1;
            *right += 1;
        }
    };
    for (index, hunk) in hunks.iter().enumerate() {
        equal(&mut rows, &mut left, &mut right, hunk.left.start);
        for row in 0..hunk.rows() {
            rows.push(AlignedRow {
                left: (row < hunk.left.len()).then(|| hunk.left.start + row),
                right: (row < hunk.right.len()).then(|| hunk.right.start + row),
                hunk: Some(index),
            });
        }
        left = hunk.left.end;
        right = hunk.right.end;
    }
    equal(&mut rows, &mut left, &mut right, left_len);
    rows
}

/// Which way a change is copied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    LeftToRight,
    RightToLeft,
}

/// The line terminator a document uses (`\r\n` if its first terminated line
/// has one), `None` when no line is terminated.
fn document_eol(lines: &[String]) -> Option<&'static str> {
    lines
        .iter()
        .find(|line| line.ends_with('\n'))
        .map(|line| if line.ends_with("\r\n") { "\r\n" } else { "\n" })
}

/// Copies one hunk: the target side's lines of the hunk are replaced by the
/// source side's. A source line without terminator (a last line) that ends up
/// before other lines gets the target's terminator so lines never merge.
pub fn apply_hunk(
    left: &mut Vec<String>,
    right: &mut Vec<String>,
    hunk: &Hunk,
    direction: Direction,
) {
    let (source, source_range, target, target_range) = match direction {
        Direction::LeftToRight => (&*left, hunk.left.clone(), right, hunk.right.clone()),
        Direction::RightToLeft => (&*right, hunk.right.clone(), left, hunk.left.clone()),
    };
    let eol = document_eol(target)
        .or_else(|| document_eol(source))
        .unwrap_or("\n");
    let inserted: Vec<String> = source[source_range].to_vec();
    let count = inserted.len();
    let start = target_range.start;
    target.splice(target_range, inserted);
    let last = target.len().saturating_sub(1);
    let first_touched = start.saturating_sub(1);
    for index in first_touched..(start + count).min(target.len()) {
        if index < last && !target[index].ends_with('\n') {
            target[index].push_str(eol);
        }
    }
}

/// Whether a block of bytes looks like binary data: it has a NUL byte.
#[must_use]
pub fn looks_binary(sample: &[u8]) -> bool {
    sample.contains(&0)
}

/// How much of a file the binary check looks at.
pub const BINARY_SAMPLE: usize = 8192;

/// The text of `bytes` when the file can be edited as text: valid UTF-8 without
/// NUL bytes. Anything else (binary, other encodings) is `None`.
#[must_use]
pub fn decode_text(bytes: &[u8]) -> Option<String> {
    if looks_binary(&bytes[..bytes.len().min(BINARY_SAMPLE)]) {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    (!text.contains('\0')).then(|| text.to_owned())
}

/// Maximal runs of byte positions where the two files differ. A position past
/// the end of the shorter file counts as different, so a size difference shows
/// as a run covering the longer file's tail.
#[must_use]
pub fn diff_bytes(left: &[u8], right: &[u8]) -> Vec<Range<usize>> {
    let common = left.len().min(right.len());
    let mut runs: Vec<Range<usize>> = Vec::new();
    let mut start: Option<usize> = None;
    for index in 0..common {
        if left[index] != right[index] {
            start.get_or_insert(index);
        } else if let Some(begin) = start.take() {
            runs.push(begin..index);
        }
    }
    let longest = left.len().max(right.len());
    if longest > common {
        runs.push(start.take().unwrap_or(common)..longest);
    } else if let Some(begin) = start {
        runs.push(begin..common);
    }
    runs
}

#[cfg(test)]
mod tests {
    #![allow(clippy::assert_is_empty, clippy::single_range_in_vec_init)]
    use super::*;

    fn lines(text: &str) -> Vec<String> {
        split_lines(text)
    }

    fn hunks(left: &str, right: &str) -> Vec<Hunk> {
        diff_lines(&lines(left), &lines(right))
    }

    fn range(hunk: &Hunk) -> (Range<usize>, Range<usize>) {
        (hunk.left.clone(), hunk.right.clone())
    }

    /// Applying every hunk left to right must make the right side equal the left.
    fn assert_converges(left: &str, right: &str) {
        let mut l = lines(left);
        let mut r = lines(right);
        let mut guard = 0;
        loop {
            let found = diff_lines(&l, &r);
            let Some(hunk) = found.first() else { break };
            apply_hunk(&mut l, &mut r, hunk, Direction::LeftToRight);
            guard += 1;
            assert!(guard < 10_000, "no convergence");
        }
        assert_eq!(
            r.iter().map(|line| line_key(line)).collect::<Vec<_>>(),
            l.iter().map(|line| line_key(line)).collect::<Vec<_>>()
        );
    }

    #[test]
    fn empty_and_identical_inputs() {
        assert!(hunks("", "").is_empty());
        assert!(hunks("a\nb\n", "a\nb\n").is_empty());
        let only_right = hunks("", "a\nb\n");
        assert_eq!(only_right.len(), 1);
        assert_eq!(range(&only_right[0]), (0..0, 0..2));
        assert_eq!(only_right[0].kind(), HunkKind::RightOnly);
        let only_left = hunks("a\n", "");
        assert_eq!(range(&only_left[0]), (0..1, 0..0));
        assert_eq!(only_left[0].kind(), HunkKind::LeftOnly);
    }

    #[test]
    fn everything_different_is_one_changed_hunk() {
        let found = hunks("a\nb\nc\n", "x\ny\n");
        assert_eq!(found.len(), 1);
        assert_eq!(range(&found[0]), (0..3, 0..2));
        assert_eq!(found[0].kind(), HunkKind::Changed);
        assert_eq!(found[0].rows(), 3);
    }

    #[test]
    fn insertions_and_deletions_at_start_middle_and_end() {
        let start = hunks("b\nc\n", "a\nb\nc\n");
        assert_eq!(start.iter().map(range).collect::<Vec<_>>(), [(0..0, 0..1)]);
        let end = hunks("a\nb\n", "a\nb\nc\n");
        assert_eq!(end.iter().map(range).collect::<Vec<_>>(), [(2..2, 2..3)]);
        let middle = hunks("a\nc\n", "a\nb\nc\n");
        assert_eq!(middle.iter().map(range).collect::<Vec<_>>(), [(1..1, 1..2)]);
        let removed = hunks("a\nb\nc\n", "a\nc\n");
        assert_eq!(
            removed.iter().map(range).collect::<Vec<_>>(),
            [(1..2, 1..1)]
        );
    }

    #[test]
    fn separate_changes_make_separate_hunks() {
        let found = hunks("1\n2\n3\n4\n5\n6\n", "1\nX\n3\n4\n5\nY\nZ\n");
        assert_eq!(
            found.iter().map(range).collect::<Vec<_>>(),
            [(1..2, 1..2), (5..6, 5..7)]
        );
    }

    #[test]
    fn crlf_and_lf_are_the_same_lines() {
        assert!(hunks("a\r\nb\r\n", "a\nb\n").is_empty());
        assert!(hunks("a\r\nb\r\n", "a\r\nb").is_empty());
        let found = hunks("a\r\nb\r\nc\r\n", "a\nX\nc\n");
        assert_eq!(found.iter().map(range).collect::<Vec<_>>(), [(1..2, 1..2)]);
    }

    #[test]
    fn trailing_newline_difference_is_not_a_line_change() {
        assert!(hunks("a\nb", "a\nb\n").is_empty());
        // But a new last line is one.
        let found = hunks("a\nb", "a\nb\nc");
        assert_eq!(found.iter().map(range).collect::<Vec<_>>(), [(2..2, 2..3)]);
    }

    #[test]
    fn unicode_lines_and_char_ranges() {
        assert!(hunks("żółć\n日本語\n", "żółć\n日本語\n").is_empty());
        let found = hunks("żółć\n日本語\n", "żółć\n日本\n");
        assert_eq!(found.len(), 1);
        let (left, right) = char_diff("日本語\n", "日本\n").unwrap();
        assert_eq!(left, [2..3]);
        assert!(right.is_empty());
        let (left, right) = char_diff("zażółć gęślą", "zażółć gęśl_ą").unwrap();
        assert!(left.is_empty());
        assert_eq!(right, [11..12]);
    }

    #[test]
    fn char_diff_reports_changed_characters_and_gives_up_on_dissimilar_lines() {
        let (left, right) = char_diff("let value = 10;", "let value = 25;").unwrap();
        assert_eq!(left, [12..14]);
        assert_eq!(right, [12..14]);
        assert_eq!(char_diff("same", "same\n").unwrap(), (vec![], vec![]));
        assert!(char_diff("abcdefghij", "0123456789").is_none());
        let long = "x".repeat(3000);
        assert!(char_diff(&long, "x").is_none());
    }

    #[test]
    fn alignment_pads_the_shorter_side_with_filler() {
        let left = lines("a\nb\nc\nd\n");
        let right = lines("a\nX\nY\nZ\nd\n");
        let found = diff_lines(&left, &right);
        assert_eq!(found.iter().map(range).collect::<Vec<_>>(), [(1..3, 1..4)]);
        let rows = align(left.len(), right.len(), &found);
        let shape: Vec<_> = rows
            .iter()
            .map(|row| (row.left, row.right, row.hunk))
            .collect();
        assert_eq!(
            shape,
            [
                (Some(0), Some(0), None),
                (Some(1), Some(1), Some(0)),
                (Some(2), Some(2), Some(0)),
                (None, Some(3), Some(0)),
                (Some(3), Some(4), None),
            ]
        );
        assert!(align(0, 0, &[]).is_empty());
        let only_right = align(0, 2, &diff_lines(&[], &lines("p\nq\n")));
        assert_eq!(only_right.len(), 2);
        assert!(
            only_right
                .iter()
                .all(|row| row.left.is_none() && row.hunk == Some(0))
        );
    }

    #[test]
    fn applying_a_hunk_left_to_right_and_back() {
        let mut left = lines("a\nb\nc\n");
        let mut right = lines("a\nX\nc\n");
        let found = diff_lines(&left, &right);
        apply_hunk(&mut left, &mut right, &found[0], Direction::LeftToRight);
        assert_eq!(join_lines(&right), "a\nb\nc\n");
        assert_eq!(join_lines(&left), "a\nb\nc\n");

        let mut left = lines("a\nb\nc\n");
        let mut right = lines("a\nX\nc\n");
        let found = diff_lines(&left, &right);
        apply_hunk(&mut left, &mut right, &found[0], Direction::RightToLeft);
        assert_eq!(join_lines(&left), "a\nX\nc\n");
    }

    #[test]
    fn applying_insertions_and_deletions() {
        // Insert on the right side (left has an extra line): copying deletes it.
        let mut left = lines("a\nb\n");
        let mut right = lines("a\n");
        let found = diff_lines(&left, &right);
        apply_hunk(&mut left, &mut right, &found[0], Direction::LeftToRight);
        assert_eq!(join_lines(&right), "a\nb\n");
        let mut left = lines("a\nb\n");
        let mut right = lines("a\n");
        let found = diff_lines(&left, &right);
        apply_hunk(&mut left, &mut right, &found[0], Direction::RightToLeft);
        assert_eq!(join_lines(&left), "a\n");
    }

    #[test]
    fn applying_keeps_lines_apart_when_the_source_has_no_final_newline() {
        // A source line without terminator replaces the target's tail.
        let mut left = lines("a\nb");
        let mut right = lines("a\nX\nc\n");
        let found = diff_lines(&left, &right);
        apply_hunk(&mut left, &mut right, &found[0], Direction::LeftToRight);
        assert_eq!(join_lines(&right), "a\nb");
        // Appending after a target's unterminated last line.
        let mut left = lines("a\nb\n");
        let mut right = lines("a");
        let found = diff_lines(&left, &right);
        apply_hunk(&mut left, &mut right, &found[0], Direction::LeftToRight);
        assert_eq!(join_lines(&right), "a\nb\n");
        // The source's CRLF style is used when the target has no terminator.
        let mut left = lines("a\r\nb\r\n");
        let mut right = lines("a");
        let found = diff_lines(&left, &right);
        apply_hunk(&mut left, &mut right, &found[0], Direction::LeftToRight);
        assert_eq!(join_lines(&right), "a\r\nb\r\n");
        // The target's own style wins otherwise.
        let mut left = lines("a\nb\n");
        let mut right = lines("a\r\n");
        let found = diff_lines(&left, &right);
        apply_hunk(&mut left, &mut right, &found[0], Direction::LeftToRight);
        assert_eq!(join_lines(&right), "a\r\nb\n");
    }

    #[test]
    fn applying_every_hunk_converges() {
        assert_converges("", "a\nb\n");
        assert_converges("a\nb\n", "");
        assert_converges("a\nb\nc\nd\n", "x\nb\ny\nd\nz\n");
        assert_converges("a\nb\nc", "c\nb\na\n");
        assert_converges("same\n", "same\n");
        assert_converges("1\n2\n3\n4\n5\n", "5\n4\n3\n2\n1\n");
    }

    #[test]
    fn hunks_are_ordered_disjoint_and_consistent() {
        let left: Vec<String> = (0..300).map(|n| format!("line {}\n", n % 17)).collect();
        let right: Vec<String> = (0..280)
            .map(|n| format!("line {}\n", (n * 3) % 17))
            .collect();
        let found = diff_lines(&left, &right);
        let (mut l, mut r) = (0, 0);
        for hunk in &found {
            assert!(hunk.left.start >= l && hunk.right.start >= r);
            assert!(!(hunk.left.is_empty() && hunk.right.is_empty()));
            // Everything between hunks is equal.
            assert_eq!(hunk.left.start - l, hunk.right.start - r);
            for offset in 0..hunk.left.start - l {
                assert_eq!(left[l + offset], right[r + offset]);
            }
            l = hunk.left.end;
            r = hunk.right.end;
        }
        assert_eq!(left.len() - l, right.len() - r);
    }

    #[test]
    fn minimal_script_for_a_known_case() {
        // Classic example from the Myers paper: ABCABBA -> CBABAC, D = 5.
        let a: Vec<String> = "ABCABBA".chars().map(|c| format!("{c}\n")).collect();
        let b: Vec<String> = "CBABAC".chars().map(|c| format!("{c}\n")).collect();
        let found = diff_lines(&a, &b);
        let deleted: usize = found.iter().map(|hunk| hunk.left.len()).sum();
        let inserted: usize = found.iter().map(|hunk| hunk.right.len()).sum();
        assert_eq!(deleted + inserted, 5);
    }

    #[test]
    fn large_inputs_stay_fast() {
        let started = std::time::Instant::now();
        // 200k lines with a few scattered edits: prefix/suffix and small D.
        let base: Vec<String> = (0..200_000).map(|n| format!("line number {n}\n")).collect();
        let mut edited = base.clone();
        for index in [10, 5_000, 99_999, 150_000, 199_990] {
            edited[index] = format!("changed {index}\n");
        }
        edited.insert(70_000, "inserted\n".into());
        let found = diff_lines(&base, &edited);
        assert_eq!(found.len(), 6);
        // 20k lines that are all different exceed the edit bound: one block.
        let left: Vec<String> = (0..20_000).map(|n| format!("left {n}\n")).collect();
        let right: Vec<String> = (0..20_000).map(|n| format!("right {n}\n")).collect();
        let all = diff_lines(&left, &right);
        assert_eq!(all.len(), 1);
        assert_eq!(range(&all[0]), (0..20_000, 0..20_000));
        // Interleaved halves: large D, bounded work, still correct to apply.
        let mixed_left: Vec<String> = (0..30_000).map(|n| format!("{}\n", n * 2)).collect();
        let mixed_right: Vec<String> = (0..30_000).map(|n| format!("{}\n", n * 3)).collect();
        let mixed = diff_lines(&mixed_left, &mixed_right);
        assert!(!mixed.is_empty());
        assert!(
            started.elapsed() < std::time::Duration::from_secs(20),
            "took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn binary_detection_and_decoding() {
        assert!(looks_binary(b"ab\0cd"));
        assert!(!looks_binary(b"plain text\n"));
        assert_eq!(decode_text(b"abc\n").as_deref(), Some("abc\n"));
        assert_eq!(decode_text("zażółć".as_bytes()).as_deref(), Some("zażółć"));
        assert!(decode_text(b"abc\0").is_none());
        assert!(decode_text(&[0xff, 0xfe, b'a']).is_none());
        // A NUL after the sampled block is still rejected.
        let mut late = vec![b'a'; BINARY_SAMPLE + 10];
        late[BINARY_SAMPLE + 5] = 0;
        assert!(decode_text(&late).is_none());
        assert_eq!(decode_text(b"").as_deref(), Some(""));
    }

    #[test]
    fn byte_runs() {
        assert!(diff_bytes(b"", b"").is_empty());
        assert!(diff_bytes(b"abc", b"abc").is_empty());
        assert_eq!(diff_bytes(b"abcdef", b"aXcdYZ"), [1..2, 4..6]);
        assert_eq!(diff_bytes(b"abc", b"abcde"), [3..5]);
        assert_eq!(diff_bytes(b"abXY", b"ab"), [2..4]);
        assert_eq!(diff_bytes(b"aXc", b"abcdef"), [1..2, 3..6]);
        assert_eq!(diff_bytes(b"", b"ab"), [0..2]);
        assert_eq!(diff_bytes(b"xbc", b"abc"), [0..1]);
        assert_eq!(diff_bytes(b"abx", b"abc"), [2..3]);
    }

    #[test]
    fn split_and_join_round_trip() {
        for text in ["", "a", "a\n", "a\r\nb\n\nc", "\n\n"] {
            assert_eq!(join_lines(&split_lines(text)), text);
        }
        assert_eq!(line_key("a\r\n"), "a");
        assert_eq!(line_key("a\n"), "a");
        assert_eq!(line_key("a"), "a");
    }
}
