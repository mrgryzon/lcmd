use std::cell::Cell;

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
