//! The compact result tree.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::Component;
use std::sync::Arc;

use super::{ScanKey, SizeMeasure, UsageMode, UsageSummary, UsageView};
use crate::Location;
use crate::location::ArchivePath;

pub(super) const DIR: u8 = 1;
pub(super) const LINK: u8 = 2;
pub(super) const MOUNT: u8 = 4;
pub(super) const UNREADABLE: u8 = 8;
pub(super) const DUPLICATE: u8 = 16;
const REMOVED: u8 = 32;
const NONE: u32 = u32::MAX;

/// A node of a [`UsageTree`]; valid only for the tree (or clone of the tree) that
/// returned it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId(pub(super) u32);

impl NodeId {
    fn index(self) -> usize {
        self.0 as usize
    }
}

#[derive(Clone, Debug)]
pub(super) struct Node {
    name: u32,
    parent: u32,
    first_child: u32,
    child_count: u32,
    /// Totals including the subtree.
    apparent: u64,
    allocated: u64,
    files: u32,
    dirs: u32,
    errors: u32,
    flags: u8,
}

/// What the scanner hands the builder for one entry.
pub(super) struct NewNode {
    pub name: OsString,
    pub flags: u8,
    pub apparent: u64,
    pub allocated: u64,
}

impl Node {
    fn removed(&self) -> bool {
        self.flags & REMOVED != 0
    }
}

pub(super) struct TreeBuilder {
    nodes: Vec<Node>,
    names: Vec<Arc<OsStr>>,
    interner: HashMap<Arc<OsStr>, u32>,
}

impl TreeBuilder {
    pub(super) fn new(root_name: &OsStr, root_allocated: u64, root_flags: u8) -> Self {
        let mut builder = Self {
            nodes: Vec::new(),
            names: Vec::new(),
            interner: HashMap::new(),
        };
        builder.push(
            NONE,
            &NewNode {
                name: root_name.to_owned(),
                flags: DIR | root_flags,
                apparent: 0,
                allocated: root_allocated,
            },
        );
        builder
    }

    pub(super) fn len(&self) -> usize {
        self.nodes.len()
    }

    fn intern(&mut self, name: &OsStr) -> u32 {
        if let Some(id) = self.interner.get(name) {
            return *id;
        }
        let id = u32::try_from(self.names.len()).unwrap_or(u32::MAX);
        let shared: Arc<OsStr> = Arc::from(name);
        self.names.push(shared.clone());
        self.interner.insert(shared, id);
        id
    }

    fn push(&mut self, parent: u32, node: &NewNode) -> u32 {
        let name = self.intern(&node.name);
        let is_dir = node.flags & DIR != 0;
        let id = u32::try_from(self.nodes.len()).unwrap_or(NONE);
        self.nodes.push(Node {
            name,
            parent,
            first_child: 0,
            child_count: 0,
            apparent: node.apparent,
            allocated: node.allocated,
            files: u32::from(!is_dir),
            dirs: u32::from(is_dir),
            errors: u32::from(node.flags & UNREADABLE != 0),
            flags: node.flags,
        });
        id
    }

    /// Appends the children of `parent` (sorted by name by the caller) as one
    /// contiguous run and returns the id of the first.
    pub(super) fn add_children(&mut self, parent: NodeId, kids: &[NewNode]) -> u32 {
        let first = u32::try_from(self.nodes.len()).unwrap_or(NONE);
        for kid in kids {
            self.push(parent.0, kid);
        }
        let node = &mut self.nodes[parent.index()];
        node.first_child = first;
        node.child_count = u32::try_from(kids.len()).unwrap_or(0);
        first
    }

    /// Flags the node (an unreadable directory) and counts the error.
    pub(super) fn mark_unreadable(&mut self, id: NodeId) {
        let node = &mut self.nodes[id.index()];
        node.flags |= UNREADABLE;
        node.errors = node.errors.saturating_add(1);
    }

    /// Adds the totals of every node to its parent. Children always come after their
    /// parent, so one reverse pass suffices.
    pub(super) fn finish(mut self, key: ScanKey, summary: UsageSummary) -> UsageTree {
        for index in (1..self.nodes.len()).rev() {
            let node = self.nodes[index].clone();
            if let Some(parent) = self.nodes.get_mut(node.parent as usize) {
                parent.apparent = parent.apparent.saturating_add(node.apparent);
                parent.allocated = parent.allocated.saturating_add(node.allocated);
                parent.files = parent.files.saturating_add(node.files);
                parent.dirs = parent.dirs.saturating_add(node.dirs);
                parent.errors = parent.errors.saturating_add(node.errors);
            }
        }
        self.nodes.shrink_to_fit();
        self.names.shrink_to_fit();
        UsageTree {
            root: key.root.clone(),
            key,
            nodes: self.nodes,
            names: self.names,
            added: HashMap::new(),
            summary,
        }
    }
}

/// The result of a scan: totals for every file and directory below the root.
///
/// The tree is immutable except through [`apply_removed`](Self::apply_removed) and
/// [`apply_moved`](Self::apply_moved), which keep totals right after the user changes
/// the file system; nothing is ever rescanned. Cloning copies the node array.
#[derive(Clone, Debug)]
pub struct UsageTree {
    root: Location,
    key: ScanKey,
    nodes: Vec<Node>,
    names: Vec<Arc<OsStr>>,
    /// Nodes moved into a directory after the scan (their slot is outside the
    /// directory's contiguous run).
    added: HashMap<u32, Vec<u32>>,
    summary: UsageSummary,
}

/// One row of a listing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsageItem {
    pub node: NodeId,
    /// Total size (with everything below it) in the requested measure.
    pub size: u64,
    /// Files in the subtree (1 for a file).
    pub files: u64,
    /// Directories in the subtree, itself included for a directory.
    pub directories: u64,
    pub is_dir: bool,
    /// Share of the listed total, per-mille.
    pub permille: u16,
}

/// The aggregate row for everything not listed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsageOthers {
    /// How many items it stands for.
    pub count: u64,
    pub size: u64,
    pub files: u64,
    pub permille: u16,
}

/// A listing: the biggest items plus "Others".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsageTop {
    /// Sorted by size, biggest first.
    pub items: Vec<UsageItem>,
    pub others: Option<UsageOthers>,
    /// The size of the whole folder (every item, on every page): the base of the shares.
    pub total: u64,
    /// The page shown, 0-based. A requested page past the end is clamped to the last.
    pub page: usize,
    /// How many ranked items come before this page (`page * view.top`).
    pub offset: usize,
    /// How many items the folder has in the ranked set, on all pages.
    pub count: usize,
}

/// The page actually shown, the rank offset of its first item and the end rank, for
/// `count` ranked items, `per_page` items per page and the page asked for. A page past
/// the end is clamped to the last one; the last page is never empty unless the folder
/// is, and `per_page == 0` shows nothing (all in Others).
fn page_window(count: usize, per_page: usize, page: usize) -> (usize, usize, usize) {
    if per_page == 0 {
        return (0, 0, 0);
    }
    let page = page.min(count.saturating_sub(1) / per_page);
    let offset = page * per_page;
    (page, offset, count.min(offset + per_page))
}

impl UsageTree {
    pub fn root(&self) -> NodeId {
        NodeId(0)
    }

    /// The scanned location.
    pub fn root_location(&self) -> &Location {
        &self.root
    }

    pub fn key(&self) -> &ScanKey {
        &self.key
    }

    /// The scan summary with the totals brought up to date with removals and moves.
    pub fn summary(&self) -> UsageSummary {
        let root = &self.nodes[0];
        UsageSummary {
            apparent: root.apparent,
            allocated: root.allocated,
            files: u64::from(root.files),
            directories: u64::from(root.dirs),
            unreadable_directories: u64::from(root.errors),
            ..self.summary.clone()
        }
    }

    /// Nodes stored (removed ones included until the tree is dropped).
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    pub fn name(&self, id: NodeId) -> &OsStr {
        &self.names[self.nodes[id.index()].name as usize]
    }

    pub fn parent(&self, id: NodeId) -> Option<NodeId> {
        match self.nodes[id.index()].parent {
            NONE => None,
            parent => Some(NodeId(parent)),
        }
    }

    /// Total size of the node and everything below it.
    pub fn size(&self, id: NodeId, measure: SizeMeasure) -> u64 {
        let node = &self.nodes[id.index()];
        match measure {
            SizeMeasure::Apparent => node.apparent,
            SizeMeasure::Allocated => node.allocated,
        }
    }

    /// Files in the subtree (1 for a file).
    pub fn files(&self, id: NodeId) -> u64 {
        u64::from(self.nodes[id.index()].files)
    }

    /// Directories in the subtree, the node itself included for a directory.
    pub fn directories(&self, id: NodeId) -> u64 {
        u64::from(self.nodes[id.index()].dirs)
    }

    /// Directories in the subtree that could not be listed.
    pub fn errors(&self, id: NodeId) -> u64 {
        u64::from(self.nodes[id.index()].errors)
    }

    fn has(&self, id: NodeId, flag: u8) -> bool {
        self.nodes[id.index()].flags & flag != 0
    }

    pub fn is_dir(&self, id: NodeId) -> bool {
        self.has(id, DIR)
    }

    pub fn is_link(&self, id: NodeId) -> bool {
        self.has(id, LINK)
    }

    /// A directory on another file system that was not entered.
    pub fn is_mount_point(&self, id: NodeId) -> bool {
        self.has(id, MOUNT)
    }

    /// A directory that could not be listed.
    pub fn is_unreadable(&self, id: NodeId) -> bool {
        self.has(id, UNREADABLE)
    }

    /// A hard link or directory already counted elsewhere (size 0 here).
    pub fn is_duplicate(&self, id: NodeId) -> bool {
        self.has(id, DUPLICATE)
    }

    /// The unreadable directories, at most `limit`.
    pub fn unreadable(&self, limit: usize) -> Vec<NodeId> {
        let mut found = Vec::new();
        for (index, node) in self.nodes.iter().enumerate() {
            if found.len() >= limit {
                break;
            }
            if node.flags & UNREADABLE != 0 && !node.removed() && !self.is_removed_below(index) {
                found.push(NodeId(u32::try_from(index).unwrap_or(NONE)));
            }
        }
        found
    }

    fn is_removed_below(&self, index: usize) -> bool {
        let mut current = self.nodes[index].parent;
        while current != NONE {
            let node = &self.nodes[current as usize];
            if node.removed() {
                return true;
            }
            current = node.parent;
        }
        false
    }

    /// The live children of a directory, in name order (nodes moved in later come
    /// last).
    pub fn children(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        self.slots(id)
            .filter(|child| !self.nodes[child.index()].removed())
    }

    /// The children of a directory, removed ones too.
    fn slots(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        let node = &self.nodes[id.index()];
        let first = node.first_child as usize;
        let end = first + node.child_count as usize;
        let own = move |index: &u32| self.nodes[*index as usize].parent == id.0;
        (first..end)
            .filter_map(|index| u32::try_from(index).ok())
            .chain(self.added.get(&id.0).into_iter().flatten().copied())
            .filter(own)
            .map(NodeId)
    }

    fn find_child(&self, dir: NodeId, name: &OsStr) -> Option<NodeId> {
        let node = &self.nodes[dir.index()];
        let first = node.first_child as usize;
        let run = self.nodes.get(first..first + node.child_count as usize)?;
        let position = run.partition_point(|child| *self.names[child.name as usize] < *name);
        if let Some(child) = run.get(position)
            && *self.names[child.name as usize] == *name
            && child.parent == dir.0
            && !child.removed()
        {
            return u32::try_from(first + position).ok().map(NodeId);
        }
        self.children(dir).find(|child| self.name(*child) == name)
    }

    /// The node of a location below the root.
    pub fn find(&self, location: &Location) -> Option<NodeId> {
        let mut current = self.root();
        for segment in relative_segments(&self.root, location)? {
            current = self.find_child(current, &segment)?;
        }
        Some(current)
    }

    /// Names from the root's child down to `id` (empty for the root).
    pub fn relative_names(&self, id: NodeId) -> Vec<OsString> {
        let mut names = Vec::new();
        let mut current = id;
        while let Some(parent) = self.parent(current) {
            names.push(self.name(current).to_owned());
            current = parent;
        }
        names.reverse();
        names
    }

    /// The real location of a node. `None` only for roots whose children cannot be
    /// addressed (virtual roots, malformed remote URIs).
    pub fn location(&self, id: NodeId) -> Option<Location> {
        let mut location = self.root.clone();
        for name in self.relative_names(id) {
            location = child_location(&location, &name)?;
        }
        Some(location)
    }

    /// The first `view.top` items of the node and one "Others" row for the rest.
    /// [`UsageMode::Children`] ranks the direct children by total size;
    /// [`UsageMode::AnyLevel`] ranks every file and folder anywhere below (see
    /// [`top_any_level`](Self::top_any_level)). Ties go to the earlier node. In the
    /// children mode the shares add up to 1000 per-mille over the listed items and
    /// Others.
    pub fn top(&self, node: NodeId, view: &UsageView) -> UsageTop {
        self.top_page(node, view, 0)
    }

    /// One page of [`top`](Self::top): page `n` holds the ranks `n * top + 1 ..=
    /// (n + 1) * top` in the same order and mode, plus an "Others" row for what is
    /// left after it (none on the last page). A page past the end shows the last page
    /// ([`UsageTop::page`] says which). Shares are always relative to the whole
    /// folder, so bars stay comparable across pages; Others' share is the rest.
    pub fn top_page(&self, node: NodeId, view: &UsageView, page: usize) -> UsageTop {
        if view.mode == UsageMode::AnyLevel {
            return self.top_any_level(node, view, page);
        }
        let measure = view.measure;
        let mut candidates: Vec<NodeId> = self.children(node).collect();
        let all_size: u64 = candidates
            .iter()
            .map(|id| self.size(*id, measure))
            .fold(0, u64::saturating_add);
        let all_files: u64 = candidates.iter().map(|id| self.files(*id)).sum();
        let all_count = candidates.len();
        let order = |left: &NodeId, right: &NodeId| {
            (Reverse(self.size(*left, measure)), left.0)
                .cmp(&(Reverse(self.size(*right, measure)), right.0))
        };
        let (page, offset, end) = page_window(all_count, view.top, page);
        if end == 0 {
            candidates.clear();
        } else if end < candidates.len() {
            candidates.select_nth_unstable_by(end - 1, order);
            candidates.truncate(end);
        }
        candidates.sort_by(order);
        let sum = |ids: &[NodeId]| -> u64 {
            ids.iter()
                .map(|id| self.size(*id, measure))
                .fold(0, u64::saturating_add)
        };
        let before_size = sum(&candidates[..offset]);
        let window = &candidates[offset..];
        let window_size = sum(window);
        let covered_files: u64 = candidates.iter().map(|id| self.files(*id)).sum();
        let others_count = all_count - end;
        let others_size = all_size.saturating_sub(before_size.saturating_add(window_size));
        let others_files = all_files.saturating_sub(covered_files);
        let total = all_size;

        // The shares are taken over the whole folder: the items of the earlier pages
        // count as one hidden row, which keeps the sum at exactly 1000.
        let mut sizes = Vec::with_capacity(window.len() + 2);
        if offset > 0 {
            sizes.push(before_size);
        }
        sizes.extend(window.iter().map(|id| self.size(*id, measure)));
        if others_count > 0 {
            sizes.push(others_size);
        }
        let mut shares = permille_shares(&sizes);
        if offset > 0 {
            shares.remove(0);
        }
        let items = window
            .iter()
            .zip(&shares)
            .map(|(id, permille)| UsageItem {
                node: *id,
                size: self.size(*id, measure),
                files: self.files(*id),
                directories: self.directories(*id),
                is_dir: self.is_dir(*id),
                permille: *permille,
            })
            .collect();
        let others = (others_count > 0).then(|| UsageOthers {
            count: others_count as u64,
            size: others_size,
            files: others_files,
            permille: shares.last().copied().unwrap_or(0),
        });
        UsageTop {
            items,
            others,
            total,
            page,
            offset,
            count: all_count,
        }
    }

    /// The `view.top` biggest items (files and folders) at any depth below `node`; the
    /// node itself is never listed. A folder and items inside it can both be listed,
    /// so their sizes overlap: every share is the item's size over the size of `node`
    /// (`total`), and the shares do not add up to 1000. "Others" counts the items not
    /// listed; its size and files are what no listed item contains (the size of `node`
    /// minus the listed items that are not inside another listed item), which keeps
    /// the numbers disjoint.
    fn top_any_level(&self, node: NodeId, view: &UsageView, page: usize) -> UsageTop {
        let measure = view.measure;
        let mut candidates = self.descendants(node);
        let all_count = candidates.len();
        let order = |left: &NodeId, right: &NodeId| {
            (Reverse(self.size(*left, measure)), left.0)
                .cmp(&(Reverse(self.size(*right, measure)), right.0))
        };
        let (page, offset, end) = page_window(all_count, view.top, page);
        if end == 0 {
            candidates.clear();
        } else if end < candidates.len() {
            candidates.select_nth_unstable_by(end - 1, order);
            candidates.truncate(end);
        }
        candidates.sort_by(order);
        // Items of the earlier pages count as listed for Others, so it is what remains
        // after this page.
        let listed: std::collections::HashSet<NodeId> = candidates.iter().copied().collect();
        let (covered_size, covered_files) = candidates
            .iter()
            .filter(|id| !self.ancestors(**id).any(|parent| listed.contains(&parent)))
            .fold((0_u64, 0_u64), |(size, files), id| {
                (
                    size.saturating_add(self.size(*id, measure)),
                    files + self.files(*id),
                )
            });
        let total = self.size(node, measure);
        let share = |size: u64| -> u16 {
            if total == 0 {
                return 0;
            }
            let scaled = (u128::from(size) * 1000 + u128::from(total) / 2) / u128::from(total);
            u16::try_from(scaled.min(1000)).unwrap_or(1000)
        };
        let others_count = all_count - end;
        let others_size = total.saturating_sub(covered_size);
        let others_files = self.files(node).saturating_sub(covered_files);
        let items = candidates[offset..]
            .iter()
            .map(|id| UsageItem {
                node: *id,
                size: self.size(*id, measure),
                files: self.files(*id),
                directories: self.directories(*id),
                is_dir: self.is_dir(*id),
                permille: share(self.size(*id, measure)),
            })
            .collect();
        let others = (others_count > 0).then(|| UsageOthers {
            count: others_count as u64,
            size: others_size,
            files: others_files,
            permille: share(others_size),
        });
        UsageTop {
            items,
            others,
            total,
            page,
            offset,
            count: all_count,
        }
    }

    /// Every file and folder below `node`, the node excluded.
    fn descendants(&self, node: NodeId) -> Vec<NodeId> {
        let mut found = Vec::new();
        let mut stack = vec![node];
        while let Some(current) = stack.pop() {
            for child in self.children(current) {
                if self.is_dir(child) {
                    stack.push(child);
                }
                found.push(child);
            }
        }
        found
    }

    fn ancestors(&self, id: NodeId) -> impl Iterator<Item = NodeId> + '_ {
        std::iter::successors(self.parent(id), |current| self.parent(*current))
    }

    fn adjust(&mut self, ancestors: &[NodeId], totals: Totals, add: bool) {
        for id in ancestors {
            let node = &mut self.nodes[id.index()];
            if add {
                node.apparent = node.apparent.saturating_add(totals.apparent);
                node.allocated = node.allocated.saturating_add(totals.allocated);
                node.files = node.files.saturating_add(totals.files);
                node.dirs = node.dirs.saturating_add(totals.dirs);
                node.errors = node.errors.saturating_add(totals.errors);
            } else {
                node.apparent = node.apparent.saturating_sub(totals.apparent);
                node.allocated = node.allocated.saturating_sub(totals.allocated);
                node.files = node.files.saturating_sub(totals.files);
                node.dirs = node.dirs.saturating_sub(totals.dirs);
                node.errors = node.errors.saturating_sub(totals.errors);
            }
        }
    }

    fn totals(&self, id: NodeId) -> Totals {
        let node = &self.nodes[id.index()];
        Totals {
            apparent: node.apparent,
            allocated: node.allocated,
            files: node.files,
            dirs: node.dirs,
            errors: node.errors,
        }
    }

    /// Takes `location` (a file or a directory with everything below) out of the totals
    /// of its ancestors after it was deleted. Returns false when the location is not
    /// in the tree or is the root. A hard-linked file whose other names remain is not
    /// counted again, so the totals can stay slightly low.
    pub fn apply_removed(&mut self, location: &Location) -> bool {
        let Some(id) = self.find(location).filter(|id| *id != self.root()) else {
            return false;
        };
        let ancestors: Vec<NodeId> = self.ancestors(id).collect();
        let totals = self.totals(id);
        self.adjust(&ancestors, totals, false);
        self.nodes[id.index()].flags |= REMOVED;
        true
    }

    /// Counts an entry again that [`apply_removed`](Self::apply_removed) took
    /// out and that is back (undo). Returns false when there is no such entry,
    /// or one of its name is listed.
    pub fn apply_restored(&mut self, location: &Location) -> bool {
        let Some((dir, name)) = self.destination(location) else {
            return false;
        };
        if self.find_child(dir, &name).is_some() {
            return false;
        }
        // The newest entry of that name, as a moved one has an older slot.
        let Some(id) = self
            .slots(dir)
            .filter(|id| self.nodes[id.index()].removed() && self.name(*id) == name)
            .max_by_key(|id| id.0)
        else {
            return false;
        };
        self.nodes[id.index()].flags &= !REMOVED;
        let ancestors: Vec<NodeId> = self.ancestors(id).collect();
        let totals = self.totals(id);
        self.adjust(&ancestors, totals, true);
        true
    }

    /// Follows a rename or move of `from` to `to`. A destination inside the tree moves
    /// the subtree there (an existing entry of that name is replaced); a destination
    /// outside removes it. Returns false when `from` is not in the tree, is the root,
    /// or the destination's directory is not in the tree (and then `from` is removed).
    /// Something moved in from outside is unknown and not added: invalidate and rescan
    /// instead.
    pub fn apply_moved(&mut self, from: &Location, to: &Location) -> bool {
        let Some(id) = self.find(from).filter(|id| *id != self.root()) else {
            return false;
        };
        let Some(destination) = self.destination(to) else {
            self.apply_removed(from);
            return false;
        };
        let (new_parent, new_name) = destination;
        if new_parent == id || self.ancestors(new_parent).any(|ancestor| ancestor == id) {
            return false;
        }
        if let Some(existing) = self.find_child(new_parent, &new_name)
            && existing != id
            && let Some(existing_location) = self.location(existing)
        {
            self.apply_removed(&existing_location);
        }
        let old_ancestors: Vec<NodeId> = self.ancestors(id).collect();
        let totals = self.totals(id);
        self.adjust(&old_ancestors, totals, false);

        // A fresh node takes over the old one's children; the old slot would break the
        // name order of its directory's run if renamed.
        let mut moved = self.nodes[id.index()].clone();
        let name = u32::try_from(self.names.len()).unwrap_or(u32::MAX);
        self.names.push(Arc::from(new_name.as_os_str()));
        moved.name = name;
        moved.parent = new_parent.0;
        let new_id = u32::try_from(self.nodes.len()).unwrap_or(NONE);
        let first = moved.first_child as usize;
        let end = first + moved.child_count as usize;
        for child in &mut self.nodes[first..end] {
            if child.parent == id.0 {
                child.parent = new_id;
            }
        }
        let adopted = self.added.remove(&id.0).unwrap_or_default();
        for child in &adopted {
            self.nodes[*child as usize].parent = new_id;
        }
        if !adopted.is_empty() {
            self.added.insert(new_id, adopted);
        }
        self.nodes.push(moved);
        self.nodes[id.index()].flags |= REMOVED;
        self.added.entry(new_parent.0).or_default().push(new_id);

        let new_ancestors: Vec<NodeId> = std::iter::once(new_parent)
            .chain(self.ancestors(new_parent))
            .collect();
        self.adjust(&new_ancestors, totals, true);
        true
    }

    /// The directory node and file name `location` would have inside the tree.
    fn destination(&self, location: &Location) -> Option<(NodeId, OsString)> {
        let mut segments = relative_segments(&self.root, location)?;
        let name = segments.pop()?;
        let mut current = self.root();
        for segment in segments {
            current = self.find_child(current, &segment)?;
        }
        self.is_dir(current).then_some((current, name))
    }
}

#[derive(Clone, Copy)]
struct Totals {
    apparent: u64,
    allocated: u64,
    files: u32,
    dirs: u32,
    errors: u32,
}

/// Per-mille shares of `sizes` that add up to exactly 1000 (largest remainder), all 0
/// when the total is 0.
fn permille_shares(sizes: &[u64]) -> Vec<u16> {
    let total: u128 = sizes.iter().map(|size| u128::from(*size)).sum();
    if total == 0 {
        return vec![0; sizes.len()];
    }
    let mut shares = Vec::with_capacity(sizes.len());
    let mut remainders = Vec::with_capacity(sizes.len());
    let mut assigned: u32 = 0;
    for (index, size) in sizes.iter().enumerate() {
        let scaled = u128::from(*size) * 1000;
        let share = u16::try_from(scaled / total).unwrap_or(1000);
        assigned += u32::from(share);
        shares.push(share);
        remainders.push((Reverse(scaled % total), index));
    }
    remainders.sort();
    let missing = 1000_u32.saturating_sub(assigned) as usize;
    for (_, index) in remainders.into_iter().take(missing) {
        shares[index] += 1;
    }
    shares
}

/// The path segments of `location` below `root`, `None` when it is not below it.
pub(super) fn relative_segments(root: &Location, location: &Location) -> Option<Vec<OsString>> {
    let normal = |path: &std::path::Path| -> Vec<OsString> {
        path.components()
            .filter_map(|component| match component {
                Component::Normal(name) => Some(name.to_owned()),
                _ => None,
            })
            .collect()
    };
    match (root, location) {
        (Location::Local(root), Location::Local(path)) => {
            Some(normal(path.strip_prefix(root).ok()?))
        }
        (
            Location::Archive {
                container: root_container,
                inner: root_inner,
            },
            Location::Archive { container, inner },
        ) if root_container == container => Some(normal(inner.0.strip_prefix(&root_inner.0).ok()?)),
        (Location::Remote { uri: root }, Location::Remote { uri }) => {
            let rest = uri.strip_prefix(root.trim_end_matches('/'))?;
            if !rest.is_empty() && !rest.starts_with('/') {
                return None;
            }
            Some(
                rest.split('/')
                    .filter(|part| !part.is_empty())
                    .map(|part| OsString::from(crate::vfs::branch::percent_decode(part)))
                    .collect(),
            )
        }
        _ => None,
    }
}

/// The location of the child `name` of a directory location.
pub(super) fn child_location(parent: &Location, name: &OsStr) -> Option<Location> {
    match parent {
        Location::Local(path) => Some(Location::Local(path.join(name))),
        Location::Archive { container, inner } => Some(Location::Archive {
            container: container.clone(),
            inner: ArchivePath(inner.0.join(name)),
        }),
        Location::Remote { .. } => crate::sync::remote_child_location(parent, name).ok(),
        Location::Virtual { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permille_shares_sum_to_1000() {
        assert_eq!(permille_shares(&[]), Vec::<u16>::new());
        assert_eq!(permille_shares(&[0, 0]), vec![0, 0]);
        assert_eq!(permille_shares(&[1, 1, 1]), vec![334, 333, 333]);
        assert_eq!(permille_shares(&[5]), vec![1000]);
        for sizes in [
            vec![7, 1, 1, 1],
            vec![1, 2, 3, 4, 5, 6, 7],
            vec![u64::MAX, 1],
        ] {
            let shares = permille_shares(&sizes);
            assert_eq!(shares.iter().map(|s| u32::from(*s)).sum::<u32>(), 1000);
        }
    }

    #[test]
    fn relative_segments_per_location_kind() {
        let root = Location::local("/a/b");
        assert_eq!(
            relative_segments(&root, &Location::local("/a/b/c/d")),
            Some(vec!["c".into(), "d".into()])
        );
        assert_eq!(relative_segments(&root, &Location::local("/a/bc")), None);
        let remote = Location::Remote {
            uri: "sftp://h/x".into(),
        };
        let child = child_location(&remote, OsStr::new("a b")).unwrap();
        assert_eq!(relative_segments(&remote, &child), Some(vec!["a b".into()]));
    }
}
