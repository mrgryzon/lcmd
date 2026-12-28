//! Cursor movement in the grid views (Brief and Thumbnails).
//!
//! Both views lay the items out row by row: item `i` is in row `i / columns`
//! and column `i % columns`. Arrow keys move to the visual neighbour and stop
//! at the edges: there is no wrapping from the end of a row to the next one.

use std::ops::Range;

/// An arrow key in a grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GridMove {
    Up,
    Down,
    Left,
    Right,
}

/// The index the cursor moves to from `current` among `count` items laid out in
/// `columns` columns, or `current` when there is nothing to move to.
///
/// Up and Down stay in the column and stop at its top and bottom. When the row
/// below is the last one and is not full, Down goes to its last item (the nearest
/// one) instead of staying. Left and Right stay in the row.
#[must_use]
pub fn grid_target(current: usize, count: usize, columns: usize, movement: GridMove) -> usize {
    if count == 0 {
        return 0;
    }
    let columns = columns.max(1);
    let last = count - 1;
    let current = current.min(last);
    match movement {
        GridMove::Up => {
            if current >= columns {
                current - columns
            } else {
                current
            }
        }
        GridMove::Down => {
            if current + columns <= last {
                current + columns
            } else if current / columns < last / columns {
                last
            } else {
                current
            }
        }
        GridMove::Left => {
            if current.is_multiple_of(columns) {
                current
            } else {
                current - 1
            }
        }
        GridMove::Right => {
            if current % columns + 1 == columns || current == last {
                current
            } else {
                current + 1
            }
        }
    }
}

/// The items whose marks a Shift+arrow toggles when the cursor goes from
/// `current` to `target`: the items it leaves behind (the cursor item itself and
/// the ones passed). When the cursor cannot move (`current == target`, at the
/// last item for Shift+Down or the first for Shift+Up) only the cursor item is
/// toggled, as if there were one more item beyond the edge.
#[must_use]
pub fn toggled_range(current: usize, target: usize) -> Range<usize> {
    match target.cmp(&current) {
        std::cmp::Ordering::Less => target + 1..current + 1,
        std::cmp::Ordering::Greater => current..target,
        std::cmp::Ordering::Equal => current..current + 1,
    }
}

/// The items a jump from `current` marks in a list of `count` items
/// (Shift+Home, End, Page Up and Page Down), and where the cursor goes.
/// `requested` may lie beyond the list: then the jump reaches the edge and
/// includes it, as Shift+Up does on the first item; else it marks what it
/// leaves behind, as Shift+Up and Shift+Down do.
#[must_use]
pub fn jump_range(current: usize, requested: i64, count: usize) -> (Range<usize>, usize) {
    let last = count.saturating_sub(1);
    match usize::try_from(requested) {
        Err(_) => (0..current + 1, 0),
        Ok(target) if target > last => (current..count, last),
        Ok(target) => (toggled_range(current, target), target),
    }
}

#[cfg(test)]
mod tests {
    use super::GridMove::{Down, Left, Right, Up};
    use super::*;

    #[test]
    fn arrows_move_to_the_visual_neighbour_and_stop_at_the_edges() {
        // 3 columns, 8 items:
        //   0 1 2
        //   3 4 5
        //   6 7
        let table = [
            (4, Up, 1),
            (1, Up, 1),
            (0, Up, 0),
            (4, Down, 7),
            (7, Down, 7),
            (5, Down, 7),
            (2, Down, 5),
            (6, Down, 6),
            (4, Left, 3),
            (3, Left, 3),
            (0, Left, 0),
            (4, Right, 5),
            (5, Right, 5),
            (7, Right, 7),
            (6, Right, 7),
        ];
        for (current, movement, expected) in table {
            assert_eq!(
                grid_target(current, 8, 3, movement),
                expected,
                "{movement:?} from {current}"
            );
        }
    }

    #[test]
    fn degenerate_grids_do_not_panic() {
        assert_eq!(grid_target(0, 0, 3, Down), 0);
        assert_eq!(grid_target(5, 2, 0, Down), 1);
        assert_eq!(grid_target(0, 1, 1, Right), 0);
        assert_eq!(grid_target(9, 4, 2, Up), 1);
    }

    #[test]
    fn the_cursor_item_is_toggled_when_it_cannot_move() {
        assert_eq!(toggled_range(4, 4), 4..5);
        assert_eq!(toggled_range(4, 5), 4..5);
        assert_eq!(toggled_range(4, 7), 4..7);
        assert_eq!(toggled_range(4, 3), 4..5);
        assert_eq!(toggled_range(4, 1), 2..5);
    }

    #[test]
    fn a_jump_includes_the_edge_it_reaches_and_else_what_it_leaves() {
        assert_eq!(super::jump_range(5, i64::MIN, 10), (0..6, 0));
        assert_eq!(super::jump_range(5, i64::MAX, 10), (5..10, 9));
        assert_eq!(super::jump_range(2, 6, 10), (2..6, 6));
        assert_eq!(super::jump_range(6, 2, 10), (3..7, 2));
        assert_eq!(super::jump_range(2, 17, 10), (2..10, 9));
        assert_eq!(super::jump_range(5, -10, 10), (0..6, 0));
        assert_eq!(super::jump_range(0, i64::MIN, 10), (0..1, 0));
        assert_eq!(super::jump_range(9, i64::MAX, 10), (9..10, 9));
    }
}
