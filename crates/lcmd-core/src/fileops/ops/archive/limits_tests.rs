//! The zip-bomb limits of Unpack and Test ([`Limits`]): no absolute size cap,
//! the compression ratio per member, per archive and per decompressed stream,
//! declared sizes enforced while writing, and the free space of the target.

use std::fs;
use std::io;

use crate::jobs::FailureText;
use crate::jobs::JobKind;
use crate::jobs::Operation;
use crate::jobs::Outcome;
use crate::jobs::Plan;
use crate::ops::archive::conflicts::Destination;
use crate::ops::archive::external::check_external_entries;
use crate::ops::archive::external::parse_external_listing;
use crate::ops::archive::extract::write_extracted;
use crate::ops::archive::limits::Budgeted;
use crate::ops::archive::limits::MAX_RATIO;
use crate::ops::archive::zip_extract::extract_zip;
use std::io::{Read, Write};
use std::time::Duration;

use super::*;
use crate::platform::{Capabilities, FreeSpace, UserDirs, Volume};
use crate::{BasicPlatform, JobManager, PlatformServices, VfsRegistry};
use std::sync::Arc;

const GIB: u64 = 1024 * 1024 * 1024;

fn manager_with(platform: Arc<dyn PlatformServices>) -> JobManager {
    JobManager::with_services(1, Arc::new(VfsRegistry::default()), platform)
}

fn manager() -> JobManager {
    manager_with(Arc::new(BasicPlatform))
}

fn await_job(manager: &JobManager, operation: impl Operation + 'static) -> Outcome {
    let receiver = manager.subscribe();
    let id = manager.submit(operation);
    loop {
        if let Ok(crate::JobEvent::State {
            id: event_id,
            state: crate::JobState::Finished(outcome),
        }) = receiver.recv_timeout(Duration::from_secs(60))
            && event_id == id
        {
            return outcome;
        }
    }
}

/// The message of a failed outcome (panics otherwise).
fn failure(outcome: Outcome) -> String {
    let Outcome::Failed(error) = outcome else {
        panic!("not failed: {outcome:?}");
    };
    error.to_string()
}

fn ratio(max_ratio: u64) -> Limits {
    Limits { max_ratio }
}

/// A ZIP archive of `members` (name, data), deflated or stored.
fn zip_of(members: &[(&str, &[u8])], deflate: bool) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
    let method = if deflate {
        zip::CompressionMethod::Deflated
    } else {
        zip::CompressionMethod::Stored
    };
    for (name, data) in members {
        writer
            .start_file(
                *name,
                zip::write::SimpleFileOptions::default().compression_method(method),
            )
            .unwrap();
        writer.write_all(data).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

/// A plain TAR archive of `members` (name, data).
fn tar_of(members: &[(&str, &[u8])]) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    for (name, data) in members {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_entry_type(tar::EntryType::Regular);
        builder.append_data(&mut header, name, *data).unwrap();
    }
    builder.into_inner().unwrap()
}

/// `len` bytes that do not compress (a linear congruential generator).
fn noise(len: usize) -> Vec<u8> {
    let mut state = 0x2545_f491_u32;
    (0..len)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            state.to_be_bytes()[0]
        })
        .collect()
}

fn gzip(data: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

/// The size of every file below `folder`, together.
fn written_below(folder: &Path) -> u64 {
    walkdir::WalkDir::new(folder)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_file())
        .map(|entry| entry.metadata().unwrap().len())
        .sum()
}

#[test]
fn production_limits_have_no_absolute_size_cap() {
    let archive = Path::new("big.zip");
    let limits = Limits::default();
    assert_eq!(limits, Limits::DEFAULT);
    // A stored ZIP member above the old 1 GiB cap, a stored total above the
    // old 4 GiB one, a 10 GB plain TAR: stored data has a ratio of about 1.
    limits.check(archive, GIB + 1, GIB + 200).unwrap();
    limits.check(archive, 5 * GIB, 5 * GIB + 4096).unwrap();
    limits
        .check(archive, 10_000_000_000, 10_000_010_240)
        .unwrap();
    // Even a large compressed archive may unpack to a thousand times its size.
    limits.check(archive, 1000 * 8 * GIB, 8 * GIB).unwrap();
    limits.check(archive, u64::MAX, u64::MAX).unwrap();
    // Only the ratio limits it.
    assert_eq!(limits.budget(1), MAX_RATIO);
    assert_eq!(limits.budget(0), 1);
    let error = limits
        .check(archive, 1000 * 8 * GIB + 1, 8 * GIB)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("compression ratio limit exceeded"),
        "{error}"
    );
}

#[test]
fn the_windows_installation_image_listing_passes_the_limits() {
    // As 7-Zip lists a Windows 11 installation image (UDF): install.wim of
    // 7,333,902,541 bytes in an image of about 7.5 GB.
    let listing = "Type = Udf\n----------\n\
        Path = boot\nFolder = +\nSize = \n\n\
        Path = boot/bcd\nFolder = -\nSize = 24576\n\n\
        Path = sources\nFolder = +\nSize = \n\n\
        Path = sources/install.wim\nFolder = -\nSize = 7333902541\n\n\
        Path = sources/boot.wim\nFolder = -\nSize = 641638582\n\n\
        Path = setup.exe\nFolder = -\nSize = 100728\n";
    let image = Path::new("Win11.iso");
    let entries = parse_external_listing(
        listing.as_bytes(),
        image,
        Path::new("list.txt"),
        &crate::CancelToken::default(),
    )
    .unwrap();
    let wim = entries
        .iter()
        .find(|entry| entry.path == Path::new("sources/install.wim"))
        .unwrap();
    assert_eq!(wim.size, 7_333_902_541);
    check_external_entries(image, &entries, 7_500_000_000, Limits::DEFAULT).unwrap();
    // The same listing from a file a thousandth of that size is a bomb.
    let error = check_external_entries(image, &entries, 7_000_000, Limits::DEFAULT)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("compression ratio limit exceeded"),
        "{error}"
    );
}

#[test]
fn stored_zip_and_plain_tar_unpack_even_at_a_ratio_limit_of_one() {
    // Stored data never reaches the ratio limit, whatever its size: with a
    // limit of 1 (no byte may become more than one) both still unpack.
    let root = tempfile::tempdir().unwrap();
    let first = vec![7_u8; 3 * 1024 * 1024];
    let second = vec![9_u8; 2 * 1024 * 1024];
    let members: [(&str, &[u8]); 2] = [("a/first.bin", &first), ("second.bin", &second)];
    for (name, bytes) in [
        ("stored.zip", zip_of(&members, false)),
        ("plain.tar", tar_of(&members)),
    ] {
        let archive = root.path().join(name);
        fs::write(&archive, bytes).unwrap();
        let target = root.path().join(format!("{name}.out"));
        assert_eq!(
            await_job(
                &manager(),
                Unpack::new(&archive, &target).with_limits(ratio(1))
            ),
            Outcome::Ok,
            "{name}"
        );
        assert_eq!(fs::read(target.join("a/first.bin")).unwrap(), first);
        assert_eq!(fs::read(target.join("second.bin")).unwrap(), second);
    }
}

#[test]
fn a_zip_member_with_a_high_ratio_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let zeros = vec![0_u8; 1024 * 1024];
    let archive = root.path().join("bomb.zip");
    fs::write(
        &archive,
        zip_of(&[("small.txt", b"small"), ("zeros.bin", &zeros)], true),
    )
    .unwrap();
    let target = root.path().join("out");
    // Refused when the job starts, nothing written.
    let error = failure(await_job(
        &manager(),
        Unpack::new(&archive, &target).with_limits(ratio(10)),
    ));
    assert!(
        error.contains("compression ratio limit exceeded"),
        "{error}"
    );
    assert!(!target.join("zeros.bin").exists());
    assert_eq!(written_below(&target), 0);
    // Also when only it is selected.
    let error = failure(await_job(
        &manager(),
        Unpack::new(&archive, &target)
            .selected(vec![PathBuf::from("zeros.bin")])
            .with_limits(ratio(10)),
    ));
    assert!(
        error.contains("compression ratio limit exceeded"),
        "{error}"
    );
    assert_eq!(written_below(&target), 0);
    // Within the limit it unpacks.
    assert_eq!(
        await_job(
            &manager(),
            Unpack::new(&archive, &target).with_limits(ratio(100_000))
        ),
        Outcome::Ok
    );
    assert_eq!(fs::read(target.join("zeros.bin")).unwrap(), zeros);
}

/// A ZIP archive whose central directory lists the stored member of `data`
/// `copies` times under different names, all of them pointing at the same
/// data: every member has a ratio of 1, all of them together a ratio of
/// about `copies` (an overlapping zip bomb).
fn overlapping_zip(data: &[u8], copies: usize) -> Vec<u8> {
    let single = zip_of(&[("m0000", data)], false);
    let eocd = single.len() - 22;
    assert_eq!(&single[eocd..eocd + 4], b"PK\x05\x06");
    let directory = u32::from_le_bytes(single[eocd + 16..eocd + 20].try_into().unwrap()) as usize;
    let record = single[directory..eocd].to_vec();
    assert_eq!(&record[..4], b"PK\x01\x02");
    let name_at = 46;
    assert_eq!(&record[name_at..name_at + 5], b"m0000");
    let mut bytes = single[..directory].to_vec();
    let start = bytes.len();
    for copy in 0..copies {
        let mut entry = record.clone();
        entry[name_at..name_at + 5].copy_from_slice(format!("m{copy:04}").as_bytes());
        bytes.extend_from_slice(&entry);
    }
    let size = bytes.len() - start;
    let count = u16::try_from(copies).unwrap();
    let mut end = single[eocd..].to_vec();
    end[8..10].copy_from_slice(&count.to_le_bytes());
    end[10..12].copy_from_slice(&count.to_le_bytes());
    end[12..16].copy_from_slice(&u32::try_from(size).unwrap().to_le_bytes());
    end[16..20].copy_from_slice(&u32::try_from(start).unwrap().to_le_bytes());
    bytes.extend_from_slice(&end);
    bytes
}

#[test]
fn a_zip_whose_members_overlap_is_refused_by_its_total() {
    let root = tempfile::tempdir().unwrap();
    let data = vec![5_u8; 64 * 1024];
    let archive = root.path().join("overlap.zip");
    let bytes = overlapping_zip(&data, 200);
    let archive_size = bytes.len() as u64;
    fs::write(&archive, bytes).unwrap();
    // Each member alone is within a ratio of 10; all 200 of them (12.5 MiB
    // from an archive of about 80 KiB) are not.
    assert!(200 * data.len() as u64 > 10 * archive_size);
    let target = root.path().join("out");
    let error = failure(await_job(
        &manager(),
        Unpack::new(&archive, &target).with_limits(ratio(10)),
    ));
    assert!(
        error.contains("compression ratio limit exceeded"),
        "{error}"
    );
    assert_eq!(written_below(&target), 0);
    // One of them alone is fine.
    let target = root.path().join("one");
    assert_eq!(
        await_job(
            &manager(),
            Unpack::new(&archive, &target)
                .selected(vec![PathBuf::from("m0007")])
                .with_limits(ratio(10)),
        ),
        Outcome::Ok
    );
    assert_eq!(fs::read(target.join("m0007")).unwrap(), data);
}

#[test]
fn a_zip_bomb_is_refused_while_extracting_too() {
    // `extract_zip` checks the ratio of every member and of the running total
    // itself, whatever the plan said.
    struct Extract {
        archive: PathBuf,
        target: PathBuf,
        limits: Limits,
    }
    impl Operation for Extract {
        fn kind(&self) -> JobKind {
            JobKind::Unpack
        }
        fn plan(&mut self, _ctx: &JobCtx) -> Result<Plan, VfsError> {
            Ok(Plan::default())
        }
        fn run(&mut self, ctx: &mut JobCtx) -> Outcome {
            let mut skipped = Vec::new();
            match extract_zip(
                &self.archive,
                &self.target,
                None,
                &mut Conflicts::new(ConflictPolicy::Overwrite, Folding::Real),
                self.limits,
                ctx,
                &mut skipped,
            ) {
                Ok(_) => Outcome::Ok,
                Err(error) => Outcome::Failed(FailureText::of(&error)),
            }
        }
    }
    let root = tempfile::tempdir().unwrap();
    let data = vec![5_u8; 64 * 1024];
    let overlap = root.path().join("overlap.zip");
    fs::write(&overlap, overlapping_zip(&data, 200)).unwrap();
    let deflated = root.path().join("deflated.zip");
    let zeros = vec![0_u8; 1 << 20];
    fs::write(&deflated, zip_of(&[("zeros", &zeros)], true)).unwrap();
    for archive in [overlap, deflated] {
        let target = root.path().join("out");
        let error = failure(await_job(
            &manager(),
            Extract {
                archive: archive.clone(),
                target: target.clone(),
                limits: ratio(10),
            },
        ));
        assert!(
            error.contains("compression ratio limit exceeded"),
            "{archive:?}: {error}"
        );
        let budget = fs::metadata(&archive).unwrap().len() * 10;
        let written = written_below(&target);
        assert!(
            written <= budget,
            "{written} bytes written, budget {budget}"
        );
        fs::remove_dir_all(&target).unwrap();
    }
}

#[test]
fn a_tar_gz_that_declares_more_than_its_ratio_allows_is_refused() {
    // A header that declares 8 GiB in a compressed archive of a few hundred
    // bytes (the data is not there: it is never read).
    let mut header = tar::Header::new_gnu();
    header.set_path("huge.bin").unwrap();
    header.set_size(8 * GIB);
    header.set_mode(0o644);
    header.set_entry_type(tar::EntryType::Regular);
    header.set_cksum();
    let mut tar = header.as_bytes().to_vec();
    tar.extend_from_slice(&[0_u8; 4096]);
    let root = tempfile::tempdir().unwrap();
    let archive = root.path().join("bomb.tar.gz");
    fs::write(&archive, gzip(&tar)).unwrap();
    let target = root.path().join("out");
    let error = failure(await_job(&manager(), Unpack::new(&archive, &target)));
    assert!(
        error.contains("compression ratio limit exceeded"),
        "{error}"
    );
    assert!(!target.exists() || written_below(&target) == 0);
    let error = failure(await_job(&manager(), TestArchive::new(&archive)));
    assert!(
        error.contains("compression ratio limit exceeded"),
        "{error}"
    );
}

#[test]
fn a_real_tar_bz2_bomb_is_refused_by_the_production_limits() {
    // 32 MiB of zeros compress to a few dozen bytes with bzip2.
    let mut header = tar::Header::new_gnu();
    header.set_size(32 << 20);
    header.set_mode(0o644);
    header.set_entry_type(tar::EntryType::Regular);
    let mut builder = tar::Builder::new(bzip2::write::BzEncoder::new(
        Vec::new(),
        bzip2::Compression::best(),
    ));
    builder
        .append_data(&mut header, "zeros.bin", io::repeat(0).take(32 << 20))
        .unwrap();
    let bytes = builder.into_inner().unwrap().finish().unwrap();
    let root = tempfile::tempdir().unwrap();
    let archive = root.path().join("bomb.tar.bz2");
    fs::write(&archive, &bytes).unwrap();
    assert!((32 << 20) > MAX_RATIO * bytes.len() as u64);
    let target = root.path().join("out");
    let error = failure(await_job(&manager(), Unpack::new(&archive, &target)));
    assert!(
        error.contains("compression ratio limit exceeded"),
        "{error}"
    );
    assert!(!target.exists() || written_below(&target) == 0);
    // Test unpacks into a temporary folder: refused before writing there too.
    let error = failure(await_job(&manager(), TestArchive::new(&archive)));
    assert!(
        error.contains("compression ratio limit exceeded"),
        "{error}"
    );
}

#[test]
fn a_decompressed_stream_without_declared_sizes_stops_at_the_ratio_budget() {
    // A small member, then 4 MiB of data after the end of the archive (which
    // compresses about 250 to 1): no header declares them, the stream's
    // budget stops them.
    let mut tar = tar_of(&[("small.txt", b"small")]);
    let trailer = 4_u64 << 20;
    tar.extend((0..trailer).map(|index| (index % 251) as u8));
    let root = tempfile::tempdir().unwrap();
    let archive = root.path().join("trailer.tar.gz");
    let bytes = gzip(&tar);
    let compressed = bytes.len() as u64;
    assert!(trailer > 50 * compressed && trailer < MAX_RATIO * compressed);
    fs::write(&archive, bytes).unwrap();
    let target = root.path().join("out");
    let error = failure(await_job(
        &manager(),
        Unpack::new(&archive, &target).with_limits(ratio(50)),
    ));
    assert!(
        error.contains("compression ratio limit exceeded"),
        "{error}"
    );
    // Within the production limits the archive is fine.
    let target = root.path().join("fine");
    assert_eq!(
        await_job(&manager(), Unpack::new(&archive, &target)),
        Outcome::Ok
    );
    assert_eq!(fs::read(target.join("small.txt")).unwrap(), b"small");
}

#[test]
fn the_budgeted_reader_allows_exactly_its_budget() {
    let mut exact = Vec::new();
    let (mut reader, exceeded) = Budgeted::new(&[1_u8; 100][..], 100);
    reader.read_to_end(&mut exact).unwrap();
    assert_eq!(exact.len(), 100);
    assert!(!exceeded.get());
    let mut over = Vec::new();
    let (mut reader, exceeded) = Budgeted::new(&[1_u8; 101][..], 100);
    assert!(reader.read_to_end(&mut over).is_err());
    assert!(exceeded.get());
}

/// Writes `data` as a member that declares `declared` bytes.
struct WriteMember {
    data: Vec<u8>,
    declared: u64,
    destination: PathBuf,
}

impl Operation for WriteMember {
    fn kind(&self) -> JobKind {
        JobKind::Unpack
    }
    fn plan(&mut self, _ctx: &JobCtx) -> Result<Plan, VfsError> {
        Ok(Plan::default())
    }
    fn run(&mut self, ctx: &mut JobCtx) -> Outcome {
        let mut progress = (0, 0);
        match write_extracted(
            self.data.as_slice(),
            self.declared,
            &Destination::replacing(self.destination.clone()),
            Path::new("member.zip"),
            0o644,
            None::<SystemTime>,
            None,
            ctx,
            &mut progress,
        ) {
            Ok(_) => Outcome::Ok,
            Err(error) => Outcome::Failed(FailureText::of(&error)),
        }
    }
}

#[test]
fn a_member_longer_than_declared_is_refused_and_leaves_nothing() {
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("out");
    let destination = folder.join("member.bin");
    // Exactly the declared size is fine.
    assert_eq!(
        await_job(
            &manager(),
            WriteMember {
                data: vec![1; 3 * COPY_BUFFER],
                declared: 3 * COPY_BUFFER as u64,
                destination: destination.clone(),
            }
        ),
        Outcome::Ok
    );
    assert_eq!(
        fs::metadata(&destination).unwrap().len(),
        3 * COPY_BUFFER as u64
    );
    fs::remove_file(&destination).unwrap();
    // One byte more is not, and the partial file is removed.
    let error = failure(await_job(
        &manager(),
        WriteMember {
            data: vec![1; 3 * COPY_BUFFER + 1],
            declared: 3 * COPY_BUFFER as u64,
            destination: destination.clone(),
        },
    ));
    assert!(error.contains("larger than its declared size"), "{error}");
    assert!(!destination.exists());
    assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
}

/// The platform of the tests with `available` bytes free on every volume.
struct SmallVolume {
    available: u64,
}

impl PlatformServices for SmallVolume {
    fn volumes(&self) -> Result<Vec<Volume>, VfsError> {
        Ok(Vec::new())
    }
    fn user_dirs(&self) -> UserDirs {
        UserDirs::default()
    }
    fn free_space(&self, _loc: &Location) -> Result<FreeSpace, VfsError> {
        Ok(FreeSpace {
            available: self.available,
            total: 1 << 40,
        })
    }
    fn open_default(&self, _loc: &Location) -> Result<(), VfsError> {
        Ok(())
    }
    fn trash(&self, _locs: &[Location]) -> Result<(), VfsError> {
        Ok(())
    }
    fn reveal(&self, _loc: &Location) -> Result<(), VfsError> {
        Ok(())
    }
    fn capabilities(&self) -> Capabilities {
        BasicPlatform.capabilities()
    }
}

#[test]
fn unpack_is_refused_when_the_target_has_not_enough_free_space() {
    let root = tempfile::tempdir().unwrap();
    let data = vec![3_u8; 300 * 1024];
    let members: [(&str, &[u8]); 2] = [("one.bin", &data), ("two.bin", &data)];
    let small = Arc::new(SmallVolume {
        available: 500 * 1024,
    });
    for (name, bytes) in [
        ("archive.zip", zip_of(&members, true)),
        ("archive.tar", tar_of(&members)),
        ("archive.tar.gz", gzip(&tar_of(&members))),
    ] {
        let archive = root.path().join(name);
        fs::write(&archive, bytes).unwrap();
        // The target folder does not exist yet: its parent's volume decides.
        let target = root.path().join(format!("{name}.out/deeper"));
        let error = failure(await_job(
            &manager_with(small.clone()),
            Unpack::new(&archive, &target),
        ));
        assert!(
            error.contains("Not enough free space on")
                && error.contains("600 KiB needed, 500 KiB free"),
            "{name}: {error}"
        );
        assert!(!target.exists(), "{name}");
        // A selection that fits is unpacked.
        assert_eq!(
            await_job(
                &manager_with(small.clone()),
                Unpack::new(&archive, &target).selected(vec![PathBuf::from("two.bin")])
            ),
            Outcome::Ok,
            "{name}"
        );
        assert_eq!(fs::read(target.join("two.bin")).unwrap(), data);
        assert!(!target.join("one.bin").exists());
        // So is everything with room for it.
        assert_eq!(
            await_job(
                &manager_with(Arc::new(SmallVolume {
                    available: 600 * 1024
                })),
                Unpack::new(&archive, &target).with_conflict_policy(ConflictPolicy::Overwrite)
            ),
            Outcome::Ok,
            "{name}"
        );
        assert_eq!(fs::read(target.join("one.bin")).unwrap(), data);
    }
}

#[test]
fn a_volume_without_a_known_size_is_not_checked() {
    struct Unknown;
    impl PlatformServices for Unknown {
        fn volumes(&self) -> Result<Vec<Volume>, VfsError> {
            Ok(Vec::new())
        }
        fn user_dirs(&self) -> UserDirs {
            UserDirs::default()
        }
        fn free_space(&self, _loc: &Location) -> Result<FreeSpace, VfsError> {
            Ok(FreeSpace {
                available: 0,
                total: 0,
            })
        }
        fn open_default(&self, _loc: &Location) -> Result<(), VfsError> {
            Ok(())
        }
        fn trash(&self, _locs: &[Location]) -> Result<(), VfsError> {
            Ok(())
        }
        fn reveal(&self, _loc: &Location) -> Result<(), VfsError> {
            Ok(())
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities::default()
        }
    }
    let root = tempfile::tempdir().unwrap();
    let archive = root.path().join("archive.tar");
    fs::write(&archive, tar_of(&[("file.txt", b"content")])).unwrap();
    let target = root.path().join("out");
    assert_eq!(
        await_job(
            &manager_with(Arc::new(Unknown)),
            Unpack::new(&archive, &target)
        ),
        Outcome::Ok
    );
    assert_eq!(fs::read(target.join("file.txt")).unwrap(), b"content");
}

#[test]
fn seven_zip_unpack_is_refused_when_the_target_has_not_enough_free_space() {
    if !BasicPlatform.capabilities().seven_zip {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    fs::create_dir(&source).unwrap();
    // Data that does not compress (a 7z of zeros would be a bomb).
    let data = noise(300 * 1024);
    fs::write(source.join("data.bin"), &data).unwrap();
    let archive = root.path().join("archive.7z");
    assert_eq!(
        await_job(
            &manager(),
            Pack::new(
                vec![Location::local(&source)],
                &archive,
                PackOptions {
                    format: PackFormat::SevenZip,
                    compression_level: 3,
                    ..PackOptions::default()
                },
            ),
        ),
        Outcome::Ok
    );
    let target = root.path().join("out");
    let error = failure(await_job(
        &manager_with(Arc::new(SmallVolume {
            available: 200 * 1024,
        })),
        Unpack::new(&archive, &target),
    ));
    assert!(error.contains("Not enough free space on"), "{error}");
    assert!(!target.join("source").exists());
    assert_eq!(
        await_job(&manager(), Unpack::new(&archive, &target)),
        Outcome::Ok
    );
    assert_eq!(fs::read(target.join("source/data.bin")).unwrap(), data);
}
