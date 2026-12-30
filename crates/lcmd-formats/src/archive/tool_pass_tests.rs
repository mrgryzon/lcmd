use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};

use proptest::prelude::*;

use super::*;

fn listed(data: &[&[u8]]) -> Vec<PassFile> {
    data.iter()
        .map(|data| PassFile {
            size: data.len() as u64,
            crc32: Some(crc32fast::hash(data)),
            encrypted: false,
        })
        .collect()
}

/// A tool that prints `output`, and how often it was started.
struct Tool {
    output: Vec<u8>,
    started: Cell<usize>,
}

impl Tool {
    fn new(output: &[u8]) -> Self {
        Self {
            output: output.to_vec(),
            started: Cell::new(0),
        }
    }

    fn read(&self, pass: &Arc<ToolPass>, place: u64) -> io::Result<Option<Vec<u8>>> {
        let reader = pass.open_output(place, None, || {
            self.started.set(self.started.get() + 1);
            Ok::<_, io::Error>(Box::new(io::Cursor::new(self.output.clone())) as _)
        })?;
        let Some(mut reader) = reader else {
            return Ok(None);
        };
        let mut data = Vec::new();
        reader.read_to_end(&mut data)?;
        Ok(Some(data))
    }
}

fn pass_over(files: Vec<PassFile>) -> Arc<ToolPass> {
    let places = 0..files.len() as u64;
    ToolPasses::new(files)
        .start(places, &CancelToken::default())
        .unwrap()
}

#[test]
fn all_files_come_from_one_run() {
    let data: [&[u8]; 5] = [b"one", b"", b"three", b"4", b""];
    let pass = pass_over(listed(&data));
    let tool = Tool::new(&data.concat());
    for (place, data) in data.iter().enumerate() {
        assert_eq!(tool.read(&pass, place as u64).unwrap().unwrap(), *data);
    }
    assert_eq!(tool.started.get(), 1);
}

#[test]
fn a_file_left_out_is_passed_over_and_an_earlier_one_is_not_found() {
    let data: [&[u8]; 4] = [b"one", b"two", b"three", b"four"];
    let pass = pass_over(listed(&data));
    let tool = Tool::new(&data.concat());
    assert_eq!(tool.read(&pass, 1).unwrap().unwrap(), b"two");
    assert_eq!(tool.read(&pass, 0).unwrap(), None);
    assert_eq!(tool.read(&pass, 3).unwrap().unwrap(), b"four");
    assert_eq!(tool.started.get(), 1);
}

#[test]
fn a_file_left_half_read_starts_the_tool_again() {
    let data: [&[u8]; 2] = [b"one", b"two"];
    let pass = pass_over(listed(&data));
    let tool = Tool::new(&data.concat());
    let mut reader = pass
        .open_output(0, None, || {
            Ok::<_, io::Error>(Box::new(io::Cursor::new(tool.output.clone())) as _)
        })
        .unwrap()
        .unwrap();
    reader.read_exact(&mut [0]).unwrap();
    drop(reader);
    assert_eq!(tool.read(&pass, 1).unwrap().unwrap(), b"two");
    assert_eq!(tool.started.get(), 1);
}

#[test]
fn output_that_is_not_as_listed_is_an_error() {
    let data: [&[u8]; 2] = [b"one", b"two"];
    for (output, wrong) in [
        // A byte too many or too few before the second file.
        (&b"oneXtwo"[..], 1),
        (b"onetw", 1),
        // Another file first: the data of neither is taken for the other's.
        (b"twoone", 0),
        // More than all files.
        (b"onetwo!", 1),
        (b"", 0),
    ] {
        let pass = pass_over(listed(&data));
        let tool = Tool::new(output);
        for place in 0..wrong {
            tool.read(&pass, place).unwrap();
        }
        assert!(tool.read(&pass, wrong).is_err(), "{output:?}");
    }
}

#[test]
fn a_pass_is_not_started_for_little_or_without_a_checksum() {
    let cancel = CancelToken::default();
    let mut files = listed(&[b"a", b"bb", b"long enough"]);
    let start = |files: &[PassFile], places: &[u64]| {
        ToolPasses::new(files.to_vec())
            .start(places.iter().copied(), &cancel)
            .is_some()
    };
    assert!(!start(&files, &[0, 1]));
    assert!(start(&files, &[0, 2]));
    // No such file.
    assert!(!start(&files, &[2, 3]));
    files[2].crc32 = None;
    assert!(!start(&files, &[0, 2]));
}

#[test]
fn only_the_work_a_pass_was_started_for_finds_it() {
    let (own, other) = (CancelToken::default(), CancelToken::default());
    let passes = ToolPasses::new(listed(&[b"a", b"b"]));
    let pass = passes.start([0, 1], &own).unwrap();
    assert!(passes.find(&own).is_some());
    assert!(passes.find(&other).is_none());
    drop(pass);
    assert!(passes.find(&own).is_none());
}

/// A pass that keeps what it prints, over the files at `places`.
fn keeping(files: Vec<PassFile>, places: &[u64]) -> Arc<ToolPass> {
    ToolPasses::new(files)
        .solid(true)
        .start_keeping(places.iter().copied(), &CancelToken::default())
        .unwrap()
}

#[test]
fn a_keeping_pass_serves_any_order_from_one_run() {
    let data: [&[u8]; 5] = [b"one", b"two", b"", b"three", b"last"];
    let pass = keeping(listed(&data), &[0, 1, 2, 3, 4]);
    let tool = Tool::new(&data.concat());
    // Backwards after the third, and every file a second time.
    for place in [3, 1, 0, 2, 3, 1, 4] {
        let read = tool.read(&pass, place).unwrap().unwrap();
        assert_eq!(read, data[usize::try_from(place).unwrap()], "{place}");
    }
    assert_eq!(tool.started.get(), 1);
}

#[test]
fn a_keeping_pass_keeps_only_what_is_wanted_checked_and_complete() {
    let data: [&[u8]; 4] = [b"one", b"two", b"three", b"four"];
    let mut files = listed(&data);
    files[1].crc32 = Some(0);
    let pass = keeping(files, &[1, 2, 3]);
    let tool = Tool::new(&data.concat());
    assert_eq!(tool.read(&pass, 2).unwrap().unwrap(), b"three");
    // Not wanted, and another file's data: both are read alone.
    assert_eq!(tool.read(&pass, 0).unwrap(), None);
    assert_eq!(tool.read(&pass, 1).unwrap(), None);
    assert_eq!(tool.read(&pass, 3).unwrap().unwrap(), b"four");
    assert_eq!(tool.started.get(), 1);

    // The last data is not kept: the tool has not ended yet.
    let pass = keeping(listed(&[b"one", b"two", b""]), &[0, 1, 2]);
    let tool = Tool::new(b"onetwo");
    assert_eq!(tool.read(&pass, 2).unwrap().unwrap(), b"");
    assert_eq!(tool.started.get(), 0);
}

#[test]
fn what_does_not_fit_is_read_alone() {
    let data: [&[u8]; 3] = [b"a long file", b"two", b"x"];
    let pass = keeping(listed(&data), &[0, 1, 2]);
    pass.kept.as_ref().unwrap().lock().unwrap().limit = 4;
    let tool = Tool::new(&data.concat());
    assert_eq!(tool.read(&pass, 2).unwrap().unwrap(), b"x");
    assert_eq!(tool.read(&pass, 1).unwrap().unwrap(), b"two");
    assert_eq!(tool.read(&pass, 0).unwrap(), None);
}

#[test]
fn a_keeping_pass_is_for_solid_archives_and_several_files() {
    let cancel = CancelToken::default();
    let files = listed(&[b"a", b"bb", b""]);
    let loose = ToolPasses::new(files.clone());
    assert!(loose.start_keeping([0, 1], &cancel).is_none());
    let solid = ToolPasses::new(files).solid(true);
    assert!(solid.start_keeping([0, 1], &cancel).is_some());
    assert!(solid.start_keeping([0, 2], &cancel).is_none());
}

proptest! {
    /// Whatever is printed and listed, a file is either exactly the listed one
    /// or an error.
    #[test]
    fn a_file_is_the_listed_one_or_an_error(
        data in proptest::collection::vec(proptest::collection::vec(any::<u8>(), 0..20), 1..8),
        sizes in proptest::collection::vec(any::<u64>(), 0..3),
        flip in any::<usize>(),
        cut in any::<usize>(),
    ) {
        let parts: Vec<&[u8]> = data.iter().map(Vec::as_slice).collect();
        let mut files = listed(&parts);
        for (file, size) in files.iter_mut().rev().zip(sizes) {
            file.size = size;
        }
        let mut output = parts.concat();
        if !output.is_empty() {
            let at = flip % output.len();
            output[at] ^= 1;
            output.truncate(cut % (output.len() + 1));
        }
        let tool = Tool::new(&output);
        let passes = ToolPasses::new(files.clone());
        let cancel = CancelToken::default();
        let Some(pass) = passes.start(0..files.len() as u64, &cancel) else {
            return Ok(());
        };
        for (place, file) in files.iter().enumerate() {
            if let Ok(Some(read)) = tool.read(&pass, place as u64) {
                prop_assert_eq!(read.len() as u64, file.size);
                prop_assert!(read.is_empty() || Some(crc32fast::hash(&read)) == file.crc32);
            }
        }
    }
}

/// Output that ends in an error, as of a tool that reports a failure.
struct Failing(io::Cursor<Vec<u8>>);

impl Read for Failing {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match self.0.read(buffer)? {
            0 if !buffer.is_empty() => Err(io::Error::other("the tool failed")),
            count => Ok(count),
        }
    }
}

/// A store that records how far it was written and fails after `writes`.
struct Small {
    data: io::Cursor<Vec<u8>>,
    writes: usize,
    most: Arc<AtomicUsize>,
}

impl Read for Small {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.data.read(buffer)
    }
}

impl Write for Small {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.writes = self
            .writes
            .checked_sub(1)
            .ok_or_else(|| io::Error::other("the folder is full"))?;
        let count = self.data.write(bytes)?;
        self.most
            .fetch_max(self.data.get_ref().len(), Ordering::Relaxed);
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for Small {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.data.seek(position)
    }
}

/// What the tool does to the output of all files.
#[derive(Clone, Debug)]
enum Damage {
    None,
    Flip(usize),
    Short(usize),
    Long(Vec<u8>),
    /// A byte too many, or one missing, shifts all that follows.
    Insert(usize, u8),
    Remove(usize),
}

fn damage() -> impl Strategy<Value = Damage> {
    prop_oneof![
        3 => Just(Damage::None),
        1 => any::<usize>().prop_map(Damage::Flip),
        1 => any::<usize>().prop_map(Damage::Short),
        1 => proptest::collection::vec(any::<u8>(), 1..6).prop_map(Damage::Long),
        1 => (any::<usize>(), any::<u8>()).prop_map(|(at, byte)| Damage::Insert(at, byte)),
        1 => any::<usize>().prop_map(Damage::Remove),
    ]
}

impl Damage {
    fn apply(&self, output: &mut Vec<u8>) {
        let length = output.len().max(1);
        match self {
            Self::None => {}
            Self::Flip(at) => {
                if let Some(byte) = output.get_mut(at % length) {
                    *byte ^= 1;
                }
            }
            Self::Short(at) => output.truncate(at % length),
            Self::Long(more) => output.extend_from_slice(more),
            Self::Insert(at, byte) => output.insert(at % length, *byte),
            Self::Remove(at) => {
                if !output.is_empty() {
                    output.remove(at % length);
                }
            }
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2048))]

    /// Read in any order, a file is exactly the listed one, or an error, or to
    /// be read alone; never another's bytes, and no more than the limit is
    /// kept.
    #[test]
    fn a_keeping_pass_gives_the_listed_file_an_error_or_nothing(
        data in proptest::collection::vec(proptest::collection::vec(any::<u8>(), 0..20), 2..8),
        wrong_crc in proptest::option::weighted(0.2, any::<usize>()),
        damage in damage(),
        fails in proptest::bool::weighted(0.2),
        wanted in proptest::collection::vec(proptest::bool::weighted(0.8), 8),
        limit in 0_u64..200,
        writes in prop_oneof![3 => Just(usize::MAX), 1 => 0_usize..5],
        // A file, and how much of it is read before it is given up.
        reads in proptest::collection::vec(
            (any::<usize>(), proptest::option::weighted(0.2, 0_usize..20)),
            1..24,
        ),
    ) {
        let parts: Vec<&[u8]> = data.iter().map(Vec::as_slice).collect();
        let mut files = listed(&parts);
        let wrong_crc = wrong_crc
            .map(|at| at % files.len())
            .filter(|&at| files[at].size > 0);
        if let Some(at) = wrong_crc {
            files[at].crc32 = files[at].crc32.map(|crc32| !crc32);
        }
        let last = files.iter().rposition(|file| file.size > 0);
        let mut output = parts.concat();
        damage.apply(&mut output);
        // The tool did not end as it should have.
        let bad_end = fails || matches!(damage, Damage::Long(_));

        let places = (0..files.len() as u64).filter(|&place| wanted[usize::try_from(place).unwrap()]);
        let passes = ToolPasses::new(files).solid(true);
        let Some(pass) = passes.start_keeping(places, &CancelToken::default()) else {
            return Ok(());
        };
        let most = Arc::new(AtomicUsize::new(0));
        {
            let mut kept = pass.kept.as_ref().unwrap().lock().unwrap();
            kept.limit = limit;
            kept.data = Box::new(Small {
                data: io::Cursor::default(),
                writes,
                most: most.clone(),
            });
        }
        for (place, give_up) in reads {
            let place = place % data.len();
            let opened = pass.open_output(place as u64, None, || {
                let output = io::Cursor::new(output.clone());
                Ok::<_, io::Error>(if fails {
                    Box::new(Failing(output)) as _
                } else {
                    Box::new(output) as _
                })
            });
            let Ok(Some(mut reader)) = opened else {
                continue;
            };
            if let Some(count) = give_up.filter(|&count| count < data[place].len()) {
                let mut start = vec![0; count];
                if reader.read_exact(&mut start).is_ok() {
                    // Without damage, even a part is the file's own.
                    if matches!(damage, Damage::None) {
                        prop_assert_eq!(&start[..], &data[place][..count]);
                    }
                }
                continue;
            }
            let mut read = Vec::new();
            if reader.read_to_end(&mut read).is_ok() {
                prop_assert_eq!(&read, &data[place], "file {}", place);
                prop_assert!(wrong_crc != Some(place), "a wrong CRC passed");
                prop_assert!(!(bad_end && last == Some(place)), "the end was not seen");
            }
        }
        prop_assert!(most.load(Ordering::Relaxed) as u64 <= limit);
        prop_assert!(pass.kept.as_ref().unwrap().lock().unwrap().end <= limit);
    }
}

#[test]
fn the_last_file_of_a_failed_run_is_not_kept() {
    let data: [&[u8]; 2] = [b"one", b"two"];
    let pass = keeping(listed(&data), &[0, 1]);
    let tool = Tool::new(b"onetwo!");
    assert_eq!(tool.read(&pass, 0).unwrap().unwrap(), b"one");
    assert!(tool.read(&pass, 1).is_err());
    // Run again, and it is still wrong.
    assert!(tool.read(&pass, 1).is_err());
}
