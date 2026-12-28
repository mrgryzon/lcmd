# Performance with big folders

How lcmd is measured with a folder of 100,000 entries, what the numbers were
before and after the work on them, and what is not measured yet. Design notes
for the panel model are in [ARCHITECTURE.md](ARCHITECTURE.md).

## Running the measurement

Everything runs in the test container (Xvfb, private D-Bus session, isolated
configuration), never on your desktop:

```sh
tools/scroll-perf.sh                       # release build, cairo renderer
tools/scroll-perf.sh --renderer ngl        # GL renderer on llvmpipe
tools/scroll-perf.sh --view brief          # brief (multi-column) view
tools/scroll-perf.sh --alloc               # heap allocations per frame (dhat)
tools/scroll-perf.sh --phases sort,mark    # only some phases
tools/scroll-perf.sh --binary PATH         # measure another build (e.g. a baseline)
tools/dhat-top.py /tmp/lcmd-perf-out/dhat-heap.json   # top allocation sites
```

The fixture is a flat folder made by `cargo xtask fixtures-flat DIR [COUNT]`
(`tools/scroll-perf.sh` makes and reuses one). The script runs
`lcmd --self-test --scenario scroll-perf` (source:
`crates/lcmd-app/src/devtools/perf_scenario.rs`). It opens the folder and reports:

- **load**: time until the first items are shown and until the listing is
  complete, plus frame statistics while it loads;
- **sort**, **filter**, **mark**: for each change, the time of the action
  handler and the time until the next frame was painted;
- **scroll-wheel**, **scroll-keys**, **scroll-page**: a fixed time of
  adjustment changes (kinetic wheel), arrow-key repeat and PageDown repeat.
  Frame statistics come from the GDK frame clock: frame count, fps, p50, p95,
  p99 and maximum frame interval, the work per frame (frame start to after
  paint), late frames and dropped frames against the refresh interval.

The scenario's tick callbacks exist only while it runs; the application has no
permanent tick callback.

With `--alloc` the binary is built with the optional `alloc-profile` feature
(`dhat` as global allocator; off by default, developer builds only) and
every phase also reports Rust heap allocations and bytes per frame. dhat makes
the run slower, so compare frame statistics only between runs without it.

Environment variables of the scenario: `LCMD_PERF_PHASES`, `LCMD_PERF_SECONDS`,
`LCMD_PERF_VIEW`, `LCMD_PERF_DHAT_FILE`, `LCMD_PERF_VISITS`, `LCMD_PERF_VISIT`,
`LCMD_PERF_ACTIVITIES`, `LCMD_PERF_SERVER`.

## Numbers

Release build, 100,000 files in one folder, full view, 60 Hz Xvfb inside the
test container (no GPU; the "ngl" runs use llvmpipe). Before is `master` at the
start of the task (same scenario, built into the same container); after is
this change. One run each, so differences of a few percent are noise.

| Measure (cairo) | Before | After |
|---|---|---|
| Listing complete (since the window was shown) | 22.5 s | 0.74 s |
| Sort: size / date / extension / name | 220 to 340 ms | 76 to 200 ms |
| Quick filter, per typed character | 155 to 220 ms | 41 to 93 ms |
| Mark all / invert / clear | 1.09 to 1.2 s | 125 to 153 ms |
| Scroll wheel, keys, PageDown | 60 fps, no drops | 60 fps, no drops |

| Measure (ngl on llvmpipe) | Before | After |
|---|---|---|
| Listing complete | 24.8 s | 1.5 s |
| Sort | 220 to 350 ms | 89 to 190 ms |
| Mark all / invert / clear | 1.07 to 1.22 s | 116 to 165 ms |
| Scroll wheel (fps, dropped) | 58.6, 7 | 58.6, 7 |
| Scroll PageDown (fps, dropped) | 58.6, 7 | 58.6, 7 |

The few dropped frames on ngl are one frame of 80 to 100 ms at the start of a
scrolling phase (the first draw of new row textures on a CPU rasteriser) and
are the same before and after.

Rust heap allocations per frame while scrolling (dhat run, median):

| Phase | Before | After |
|---|---|---|
| Arrow-key repeat (cursor moves) | 1,800 | 6 |
| PageDown repeat | 4,856 | 347 |
| Wheel (adjustment changes) | 504 | 283 |

The remaining allocations are the row binds themselves: each newly visible row
sets its CSS classes and registers its name cell, and gtk-rs converts `&str`
arguments to C strings. A frame that binds no rows allocates 6 times. Zero
allocations per bound row would need GTK-side changes (object recycling is done
by GTK's list factory already).

### Search with many results

`tools/scroll-perf.sh --count 300000 --phases search,search-cancel` (or
`LCMD_PERF_PHASES=search,search-cancel` with the scenario) opens the search
for `*` in the left panel's folder, which the panel keeps showing, and
scrolls the result list like a kinetic wheel while the results arrive and for
the phase length after the search finished. It reports the time to the first
result and to the end, the longest gap between two runs of a 10 ms main-loop
timer, and the frame statistics of both parts; `search-cancel` presses Stop
after one second and reports how long stopping took. A gap above about
100 ms is a stall the user notices.

Release build, `fixtures-flat` folder with 300,000 entries (files and
subfolders, so 300,001 results), cairo. Before is `master` at the start of
that work (one run: it takes six minutes); after is the median of three runs.

| Measure | Before | After |
|---|---|---|
| Search finished | 360 s | 1.5 s |
| First result | 275 ms | 86 ms |
| Longest main-loop gap while searching | 1,173 ms | 19 ms |
| Scrolling the results while searching (fps, dropped frames) | 4.2, 20,084 | 60, 0 |
| Scrolling the results after the search (fps, dropped) | 60, 0 | 60, 0 |
| Stop takes effect | 664 ms | 50 ms |

### Synchronize folders with many items

`LCMD_PERF_PHASES=sync,sync-cancel` with the scenario (`--self-test
--scenario scroll-perf --left DIR --right DIR`; `tools/scroll-perf.sh` offers
the same phases against its empty right folder) compares the two panel
folders: it opens the Synchronize window, waits until it is on
screen, presses Compare (recursive, by date, filter "Only different") and
scrolls the result list like a kinetic wheel while the comparison runs and for
the phase length after it finished. It reports the time to the first row and to
the end, the longest gap of a 10 ms main-loop timer and the frame statistics of
both parts; `sync-cancel` presses Stop after 300 ms and reports how long
stopping took.

Release build, cairo, two trees of 100,000 files each in 400 folders (3 % only
left, 3 % only right, 4 % newer on the left, the rest equal: 100,800 items of
which 9,974 are shown). Before is `master` at the start of that work (one run);
after is the median of three.

| Measure | Before | After |
|---|---|---|
| Comparison finished (warm file cache) | 85.9 s | 1.0 s |
| Longest main-loop gap while comparing | 771 ms | 30 ms |
| Scrolling the results while comparing (fps, dropped frames) | 0.8, 5,052 | 57, 3 |
| Scrolling the results after the comparison (fps, dropped) | 6.2, 259 | 60, 0 |
| Stop takes effect (rows listed) | 160 ms | 95 ms |
| Everything different (97,865 shown items): finished, longest gap | not measured | 0.8 s, 49 ms |

The first comparison of cold trees takes about 3 s (reading both trees);
the table lists warm runs. Timings on a machine that is busy with other
processes vary by a factor of two.

### Entering a partition of a disk image on a slow disk

A partition of a disk image is scanned whole when it is
first listed (`index_deferred`), and every small read of the image file (a
4 KiB inode or folder block, a block table entry) is a round trip on a network
share. `crates/lcmd-formats/tests/vdisk_scan_reads.rs` measures it: a test backend
(`test:///`) serves the image from a local file, counts the read calls, bytes
and seeks the disk image reader makes and can sleep per read
(`LCMD_SCAN_LATENCY_US`). The image is made at test time with `mke2fs` and
`debugfs` (an MBR, a 1 MiB swap partition and an ext3 partition
with 4 KiB blocks and 256-byte inodes): 50,000 files of 11 bytes scattered over
200 folders (so the inodes of one folder lie far apart, as on a system that
was installed, updated and cleaned for years) and a folder of 3,000 files
(`LCMD_SCAN_FILES=50000`). Listing the root of the partition, a raw image and a
dynamic VHD (2 MiB blocks), 1 ms per read:

| 50,000 files, 1 ms per read | Reads | Bytes read | Time |
|---|---|---|---|
| before, raw / dynamic VHD | 16,571 / 16,571 | 67.9 MB | 18.2 / 18.1 s |
| after, raw / dynamic VHD | 106 / 116 | 16.9 / 17.1 MB | 0.47 / 0.44 s |
| opening the disk (partition table, VHD footer and table), before / after | 35 to 40 / 7 to 9 | 28 to 31 kB / 265 to 328 kB | |

With the inodes in tree order (every folder written whole, which `mke2fs -d`
does) the same tree took 3,743 reads (4.4 s) before. The VHD table is read
once (it is part of the nine reads of opening the disk).

What changed: `vdisk/readahead.rs` puts a read-ahead cache between the image
file and the disk reader (`DiskReader`) in every read of a disk image's index
and files. It answers reads under 64 KiB from aligned 64 KiB chunks in an LRU
of at most 16 MiB (256 chunks, a constant, not proportional to the image); a
chunk that follows the last one fetched is fetched with up to seven more in one
read (512 KiB), so an inode table is read in a few large reads, and any other
chunk alone (at most 64 KiB for each scattered read); reads of 64 KiB or more
go straight to the image file. It is only used for reading (the writers open
the image themselves), so there is nothing to invalidate. The scan also counts
the entries it finds in the `CancelToken` as it goes, so the loading page shows
"N items found" during the slow part, and Escape on the loading page cancels
(`escape_cancels_the_scan_of_a_slow_partition`).

Not measured: a real SMB share, partitions
other than ext (NTFS, FAT, Btrfs read through the same cache; their scans were
not timed), and images of more than 50,000 files. Scanning a partition per
folder instead of whole (lazily) was not needed to reach the target.

### A skin with a picture behind the file list

10,000 entries, Full view, 5 s per phase, median of
3 runs, release build in the container. The skin's `file_list` picture is a
3840x2160 JPEG (scaled once to 2560 wide when the skin is loaded) with a veil
of 0.7. Frame work in ms, p50 / p95; "colors" is the same skin without the
picture. Run with `tools/scroll-perf.sh --config DIR`, `DIR` holding
`desktop.toml` and `skins/`.

| Renderer, phase | No skin | Colors | Picture (cover) |
|---|---|---|---|
| cairo, wheel | 4.9 / 6.5 | 5.2 / 6.6 | 15.4 / 17.6 |
| cairo, keys | 2.3 / 4.4 | 2.0 / 3.6 | 11.6 / 15.0 |
| cairo, page | 4.1 / 6.5 | 3.8 / 6.0 | 7.8 / 18.4 |
| ngl, wheel | 13.9 / 17.8 | 13.9 / 17.6 | 14.2 / 17.9 |
| ngl, keys | 12.5 / 17.1 | 12.2 / 17.1 | 12.0 / 17.8 |
| ngl, page | 3.8 / 17.1 | 4.0 / 17.5 | 3.7 / 17.8 |

With the GL renderer (here on llvmpipe) a picture costs nothing that can be
measured. With the cairo renderer, which GTK uses without working OpenGL or
Vulkan, it added up to 10 ms a frame; the frame rate held (59.6 against 59.8
frames a second), but little of the frame budget was left. The same picture as
a `tile`, drawn 1:1, cost about 2 ms (wheel 7.0, keys 4.5; 2 runs), so most
of the cost was resampling the picture to the panel's size in every frame.

A `cover` picture behind the window or the file lists is
now scaled once to the size it is drawn at, and again after the size has
stayed for 150 ms (`cover_picture`); while it changes, the picture is drawn as
before. Same method, cairo, median of 3 runs of each case taken in turns in one
session (load 1 to 4); "window" is a skin with the same picture behind the
window only. Frame work in ms, p50 / p95:

| Phase | No skin | Tile | Cover before | Cover after | Window before | Window after |
|---|---|---|---|---|---|---|
| wheel | 5.3 / 6.9 | 6.7 / 8.1 | 15.2 / 17.1 | 5.1 / 7.2 | 12.2 / 13.9 | 5.9 / 7.6 |
| keys | 2.6 / 5.2 | 4.0 / 5.6 | 11.8 / 14.9 | 2.8 / 4.9 | 10.1 / 12.4 | 2.8 / 4.9 |
| page | 5.3 / 7.2 | 7.6 / 8.4 | 14.8 / 18.1 | 5.8 / 6.9 | 12.5 / 15.5 | 6.4 / 7.3 |

Single runs of one case differ by up to 2.5 ms, so a picture now costs about
as much as none.

With ngl nothing changed (4 runs of each in turns, load 2 to 4; before /
after, p50: wheel 14.6 / 14.0, keys 12.1 / 12.0, page 16.2 / 16.2).

A `cover` picture behind the header bar is still a CSS background: it costs 1
to 2 ms a frame (7 runs in turns, p50 without / with it: wheel 5.5 / 7.4,
keys 3.1 / 4.1, page 7.2 / 8.5), and drawing it ourselves would mean taking
over the header bar's own background.

Memory: each panel keeps one texture of its list's size in device pixels (4
bytes a pixel: about 15 MB for half of a 3840x2160 screen, 31 MB for a list
3840x2000; 31 and 61 MB for two panels), and the main window one of its size
(33 MB at 3840x2160). They are freed when the skin, mode or size changes. The
whole picture with the veil (at most 2560 px a side, 15 MB for 16:9) is kept
only while the size changes.

### Memory after many visits and after big jobs

Phases `visits` (the left folder left for its parent and
entered again, with a report after each of the counts in `LCMD_PERF_VISITS`;
`LCMD_PERF_VISIT=trash` visits the trash instead) and `copy-undo-delete` (all files
copied to the other panel, that undone, then deleted for good). They print the
resident memory and, with `--alloc`, the live Rust heap. The live heap below
includes GTK's: `mallinfo2` of glibc, read by a small preloaded library that is
not in the repository. Release build, Full view, cairo, in the test container;
live heap / resident memory in MB (1024 KB):

| Visits | 20,000 files, before | after | 30 files, before | after |
|---|---|---|---|---|
| 0 | 101 / 220 | 100 / 233 | 52 / 168 | 52 / 169 |
| 10 | 130 / 258 | 113 / 243 | 55 / 171 | 52 / 170 |
| 50 | 193 / 319 | 114 / 252 | 66 / 181 | 53 / 171 |
| 200 | 431 / 512 | 115 / 258 | 107 / 223 | 54 / 171 |

This was a leak, not the allocator: the live heap grew with the resident memory. The
cells of the Size column were kept by the map of their property bindings, as the
unbind handler left that column out. Closed tabs were kept too, by handlers
that held their own panel. `row_lifetime_tests` counts what is left of both.

| 100,000 files | before | after |
|---|---|---|
| Shown in the left panel | 245 / 357 | 245 / 357 |
| Copied, both panels show them | 449 / 603 | 450 / 592 |
| Copy undone | 245 / 618 | 241 / 607 |
| Deleted for good, both panels empty | 137 / 759 | 73 / 631 |
| Peak of the live heap in the whole run | 1,781 (2,287 in another run) | 471 |

"Before" of this table has the leak of the rows fixed already. The peak came from the
messages of the folder watcher, each of which kept a buffer with room for all
the paths the debouncer held back. The buffers were hardly written to, so on Linux they
cost address space more than resident memory; Windows counts them as private memory.
The 64 MB left at the end were the entries of the deleted files in the listing
cache.

What is resident above the live heap is memory glibc keeps for later use:
`malloc_trim(0)`, called at rest at the end, took the resident memory from
508 to 257 MB in 18 ms. `MALLOC_ARENA_MAX=2` and a lower `MALLOC_TRIM_THRESHOLD_` changed little
(585 and 514 MB). lcmd does not call it, as that takes `unsafe` code or another
dependency. The memory is used again by the next big folder. A trash of 200,000
items takes 400 MB live while it is shown, which leaving it frees, and 908 MB resident
after four visits, for the same reason.

### Memory of a long session

Phase `rounds`: each round copies a folder of 300 files, packs and
unpacks it, browses an archive, connects to an SFTP server (through GVfs, `sshd` in the
container) and cancels a second connection, copies from it, searches 20,000 files, opens a text of 14 MB and
a binary file of 200 MB in the viewer and in Quick View, visits a folder of 20,000
files and opens and closes a tab with it. Measured as above, live heap / resident memory in MB:

| Rounds | before | after | after, second run |
|---|---|---|---|
| 0 | 55 / 160 | 49 / 160 | 51 / 168 |
| 1 | 125 / 280 | 78 / 270 | 85 / 276 |
| 5 | 361 / 591 | 87 / 297 | 84 / 318 |
| 10 | 657 / 923 | 88 / 308 | 83 / 342 |
| 20 | 1,233 / 1,525 | 89 / 327 | 84 / 346 |
| 30 | 1,822 / 1,913 | 88 / 292 | 90 / 298 |
| 40 | 2,401 / 1,148 | 84 / 303 | 90 / 286 |
| 50 | 2,992 / 1,644 | 94 / 287 | 94 / 297 |
| 60 | 3,576 / 1,436 | 86 / 280 | 84 / 309 |

"Before" is commit 6117fe39. From round 40 on its resident memory falls while
its live heap grows, presumably because the busy host swapped it out; the live heap is the measure there.

These were leaks: a handler of a widget that held the widget, its window or its
builder kept the whole form after closing, with what it showed (the results of a search, the text of
a viewer). `closed_forms_are_freed` and `closed_tools_are_freed` open and close the
forms and count the widgets left. Handlers get weak references, and one owner keeps the form while
it is open (`keep_in` and `while_open` in `dialogs/dialog_defaults.rs`).
Lists of results in panels are bounded by what the tabs can go back to
(`forget_unreachable`).

About 200 MB above the live heap stay resident; they do not grow with the rounds. They are
GTK, fonts and code (some 110 MB at the start) and memory glibc keeps for later use.

## What was slow and what changed

**Watcher deltas in very large folders.** 100,000 files, Full view, release
build, cairo under Xvfb, one host. Time of the dispatch on the
main thread, best / median of three runs (phases `delta` and `delete-all` of
`tools/scroll-perf.sh`):

| Change in one delta | Before | After |
|---|---|---|
| add 1 | 108 / 124 ms | 7 / 7 ms |
| change 1 | 108 / 119 ms | 6 / 7 ms |
| remove 1 | 156 / 169 ms | 5 / 6 ms |
| add 100 | 137 / 163 ms | 21 / 24 ms |
| change 100 | 138 / 146 ms | 12 / 13 ms |
| remove 100 | 176 / 192 ms | 19 / 20 ms |
| add 10,000 | 161 / 184 ms | 78 / 91 ms |
| change 10,000 | 168 / 209 ms | 101 / 108 ms |
| remove 10,000 | 219 / 239 ms | 66 / 69 ms |
| remove all 100,000 | 194 / 210 ms | 103 / 108 ms |
| all files deleted on disk: longest main loop gap | 197 / 275 ms | 74 / 88 ms |
| the same: until the panel is empty | 1084 / 1492 ms | 792 / 934 ms |

Before, each delta sorted the whole listing, built a key for every entry
several times and replaced the list from the first change to the last one;
the Git answer that follows every delta rendered all rows once more.

- **Returning to a folder.** Recently visited local folders are
  kept in a listing cache and shown at once on return while the fresh read
  runs behind them (see "Large directories" in ARCHITECTURE.md). Measured with
  the GUI test `listing_cache_tests::returning_to_a_big_folder_shows_its_rows_at_once`
  (21,500 files, debug build, warm page cache, Xvfb in the test container,
  `LCMD_TEST_VERBOSE=1`): first visit, first rows after about 173 ms and done
  after about 179 ms; return, all 21,500 rows after 89 to 120 ms (the panel
  building the row objects, no read) and the fresh read swapped in after 187 to
  223 ms. On a warm local disk the gain is therefore small; it grows with the
  time a read takes (cold disk, network mount), which the cached view hides
  completely.

- **Message pump.** The pump handled two messages every 15 ms, so a listing in
  chunks took seconds just to be delivered. It now drains messages for up to
  8 ms and continues from an idle callback.
- **Chunk handling.** Every listing chunk cloned and re-sorted the whole
  listing and rendered the whole panel (quadratic in the entry count). Chunks
  are merged into the sorted listing with a binary-search merge
  (`merge_sorted`, checked against the old sort by a proptest), the state is
  changed in place, and the panel renders at most every 100 ms while a listing
  is still arriving.
- **Sorting, filtering, masks.** The natural-order comparison, the glob matcher
  and entry key equality no longer allocate; unfiltered and match-everything
  cases take a fast path. The name and extension sorts (also of the chunks
  merged into a growing listing) compute the comparison text once per entry
  (the extension slice, the case-folded name) instead of at every comparison
  (checked against the plain comparator sort by a proptest).
  Shuffled 21,500 names in a debug build: extension 66 to 44 ms, extension
  case-insensitive 101 to 47 ms, name case-insensitive 217 to 143 ms, name
  case-sensitive unchanged (about 130 ms; the natural comparison itself
  dominates). In `scroll-perf --count 21500` (names already in order, so
  few comparisons) the extension sort handler went from 34.5 to 27.6 ms
  (medians of 3 runs of the sort phase; name 23.4 to 24.0 ms, size and date
  unchanged).
- **Marks.** The mark summary is computed without a pass over the listing when
  possible; marking changes bound rows by replacing their objects (GTK only
  rebinds a row when its item changes) and the other entries in place.
- **Cursor moves.** A cursor move no longer snapshots the state, copies the
  marks or runs the post-dispatch work that does not depend on the cursor, and
  validates the new position without allocating.
- **Search.** The panel's folder watcher used notify's default
  event kinds, which include opening an entry for reading: a search walking
  the subfolders of the folder a panel shows (or a thumbnailer, the viewer,
  any program reading there) made the panel stat the opened entries, re-sort
  and render the whole listing several times a second, the main-loop stalls
  of up to a second seen while searching. The watcher now asks only for
  creation, removal, renames, modifications and close-after-write. The
  search thread handed results over through a channel of 500 that the window
  emptied 200 at a time every 40 ms, one list change per result, so a search
  could not deliver more than 5,000 results a second however fast it found
  them. Results now go through a bounded `ResultQueue` (lcmd-core); the
  window takes them in batches for at most 8 ms per turn and adds them to the
  list with one splice.
- **Synchronize folders.** The results were a `GtkListBox` with
  one row of about twenty widgets (labels, five buttons) per item, including
  the items the filter hides, so 100,000 items meant two million widgets that
  GTK laid out again whenever one was added; the window took 100 items per
  40 ms turn from a channel of 256 (at most 2,500 items a second, the
  comparison thread sleeping 10 ms whenever it was full). The results are now
  a `GtkListView` over a `GListStore` of small key objects, a `GtkCustomFilter`
  for the "Show" choice and a `GtkMultiSelection`; the row widgets exist only
  for the rows on screen and are filled from the item when bound (and again
  after an action changed it). Items go through a `ResultQueue` as in the
  search; the window takes them for at most 8 ms per turn and adds them with one
  splice. GTK builds about 200 row widgets as the list grows past the first
  screen (half a millisecond each, in the splice that adds the rows), so while
  fewer than 256 rows are listed a turn takes only a quarter more items than
  were taken before, which keeps that one-time cost in steps of a few
  milliseconds; after Stop the rest of the queue is taken without it.
- **Row binding.** Entry objects keep their fields in the implementation struct
  and bind through it instead of GObject properties; cell updates skip
  unchanged values.
- **Lazy row texts.** Creating the entry object of a row formatted
  its date (two GLib `DateTime` creations and formats: one to validate the
  format, one for the date), size, permissions, extension and trash texts and
  built the icon cache key, for every entry of the listing although a screen
  shows about fifty. The object now keeps the entry and formats each text
  (and looks up its icon) on first use, caching it; setting a text (folder
  sizes) stores it as is. A live change of the date or size format refreshes
  only the texts that were already read, so visible rows follow and the rest
  are formatted with the new format when first shown. The date format is
  validated once, when it is set, and formatting no longer copies it; the icon
  cache is looked up by the borrowed extension.

  Measured with `tools/scroll-perf.sh --count 21500 --phases sort`, median of
  5 runs on the same busy host: listing complete 208 ms before, 144 ms after
  (sorting is unchanged). The gain is larger on Windows, where the formatting
  dominated.

## Not measured

- Physical hardware with a real GPU and a high refresh rate. The container has
  a virtual 60 Hz display and no GPU.
- A big folder with real, continuous changes (files being written in it all
  the time): each debounced change still re-sorts and renders the whole
  listing once (at most every 150 ms).
- The first change after a load (for example the first `ListingDelta`) is a
  one-off pass over the listing with allocations, and the render that ends a
  load stalls one frame for 0.3 to 0.45 s with the GL renderer.
