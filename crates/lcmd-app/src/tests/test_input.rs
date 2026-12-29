//! Helpers of the GUI tests: real key and pointer events, dialog settling and
//! small zip files.
//!
//! The GUI tests inject genuine input events from a helper script, because
//! GTK widgets behave differently for synthetic ones: through XTEST on X11
//! (`tests/*_x11.py`) and through `SendInput` on Windows
//! (`tests/send_input_windows.py`; Python 3 must be on `PATH` as `python`,
//! or named by `LCMD_TEST_PYTHON`).

use std::path::Path;
use std::process::Command;

/// The text of every configuration file in `directory` (settings, desktop,
/// machine, secrets and state), for tests that look for a saved setting.
pub fn config_files_text(directory: &Path) -> String {
    lcmd_core::ConfigFile::ALL
        .iter()
        .filter_map(|file| std::fs::read_to_string(directory.join(file.file_name())).ok())
        .collect()
}

/// Gives a window that is already shown another size, the way the user does.
/// On Linux that is `set_default_size`. On Windows GDK does not apply it to a
/// shown window (measured on Windows 11: the size stays whatever is asked,
/// larger or smaller), so the window's rectangle is set like a drag of the
/// border does; the client-side shadow comes on top of `width` x `height`.
pub fn resize_shown_window(window: &crate::window::LcmdWindow, width: i32, height: i32) {
    #[cfg(windows)]
    {
        use gtk::prelude::*;
        use lcmd_core::platform::window_placement::{rect, set_rect};
        let hwnd = crate::window::window_state::hwnd(window).expect("the window handle");
        let surface = window.surface().expect("the surface");
        let (shadow_x, shadow_y) = (
            surface.width() - window.width(),
            surface.height() - window.height(),
        );
        let (x, y, _, _) = rect(hwnd).expect("the window rectangle");
        assert!(set_rect(hwnd, (x, y, width + shadow_x, height + shadow_y)));
    }
    #[cfg(not(windows))]
    {
        use gtk::prelude::*;
        window.set_default_size(width, height);
    }
}

/// The command that sends input: `kind` is `send_keys`, `send_click`,
/// `send_wheel`, `sync_selection` or `places_click`; the caller appends the
/// arguments the X11 script of that name takes.
pub fn command(kind: &str) -> Input {
    let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    #[cfg(windows)]
    {
        let python = std::env::var("LCMD_TEST_PYTHON").unwrap_or_else(|_| "python".to_owned());
        let mut command = Command::new(python);
        command
            .arg(tests.join("send_input_windows.py"))
            .arg(kind)
            // Only the windows of this process receive the input.
            .env("LCMD_TEST_PID", std::process::id().to_string());
        Input(command)
    }
    #[cfg(not(windows))]
    {
        let mut command = Command::new("python3");
        match kind {
            "places_click" => {
                command.arg(tests.join("places_keyboard_x11.py"));
            }
            other => {
                command.arg(tests.join(format!("{other}_x11.py")));
            }
        }
        Input(command)
    }
}

/// A [`Command`] that sends input. On Windows, waiting for it keeps the GTK
/// main loop running: the script brings the target window to the foreground by
/// joining the input queue of the foreground thread, which hangs when that
/// thread (this one) is blocked waiting for the script.
pub struct Input(Command);

impl Input {
    pub fn arg(&mut self, argument: impl AsRef<std::ffi::OsStr>) -> &mut Self {
        self.0.arg(argument);
        self
    }

    pub fn args<I, S>(&mut self, arguments: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<std::ffi::OsStr>,
    {
        self.0.args(arguments);
        self
    }

    pub fn env(
        &mut self,
        key: impl AsRef<std::ffi::OsStr>,
        value: impl AsRef<std::ffi::OsStr>,
    ) -> &mut Self {
        self.0.env(key, value);
        self
    }

    pub fn spawn(&mut self) -> std::io::Result<std::process::Child> {
        self.0.spawn()
    }

    /// Runs the script to its end.
    pub fn status(&mut self) -> std::io::Result<std::process::ExitStatus> {
        #[cfg(windows)]
        {
            use crate::tests::patience::PATIENCE;
            use std::time::{Duration, Instant};
            let mut child = self.0.spawn()?;
            let context = gtk::glib::MainContext::default();
            let deadline = Instant::now() + PATIENCE;
            loop {
                while context.pending() {
                    context.iteration(false);
                }
                if let Some(status) = child.try_wait()? {
                    return Ok(status);
                }
                if Instant::now() > deadline {
                    child.kill()?;
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "the input script did not finish",
                    ));
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        #[cfg(not(windows))]
        {
            self.0.status()
        }
    }
}

/// Where the widget tree of `window` starts inside its surface: the shadow
/// margin of a client-side decorated window (zero where there is none).
/// Pointer positions for the input scripts are surface coordinates.
pub fn surface_offset(window: &impl gtk::prelude::IsA<gtk::Widget>) -> (f64, f64) {
    use gtk::prelude::{NativeExt, WidgetExt};
    window
        .native()
        .map_or((0.0, 0.0), |native| native.surface_transform())
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// Writes a zip file with the given members (stored, no compression).
pub fn write_zip<C: AsRef<[u8]>>(path: &Path, members: &[(&str, C)]) {
    let members: Vec<(&[u8], &[u8])> = members
        .iter()
        .map(|(name, content)| (name.as_bytes(), content.as_ref()))
        .collect();
    write_zip_raw(path, &members);
}

/// [`write_zip`] with names as raw bytes, stored without the UTF-8 flag (as
/// DOS tools stored names in their code page).
pub fn write_zip_raw(path: &Path, members: &[(&[u8], &[u8])]) {
    let mut archive = Vec::new();
    let mut directory = Vec::new();
    for &(name, content) in members {
        let offset = u32::try_from(archive.len()).expect("small archive");
        let crc = crc32(content);
        let size = u32::try_from(content.len()).expect("small member");
        let name_length = u16::try_from(name.len()).expect("short name");
        // Local file header, then the data.
        archive.extend_from_slice(&0x0403_4b50_u32.to_le_bytes());
        archive.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0x21, 0]); // version, flags, stored, time, date
        archive.extend_from_slice(&crc.to_le_bytes());
        archive.extend_from_slice(&size.to_le_bytes());
        archive.extend_from_slice(&size.to_le_bytes());
        archive.extend_from_slice(&name_length.to_le_bytes());
        archive.extend_from_slice(&0_u16.to_le_bytes());
        archive.extend_from_slice(name);
        archive.extend_from_slice(content);
        // Central directory entry.
        directory.extend_from_slice(&0x0201_4b50_u32.to_le_bytes());
        directory.extend_from_slice(&[20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0x21, 0]);
        directory.extend_from_slice(&crc.to_le_bytes());
        directory.extend_from_slice(&size.to_le_bytes());
        directory.extend_from_slice(&size.to_le_bytes());
        directory.extend_from_slice(&name_length.to_le_bytes());
        directory.extend_from_slice(&[0; 8]); // extra, comment, disk, internal attributes
        directory.extend_from_slice(&0_u32.to_le_bytes()); // external attributes
        directory.extend_from_slice(&offset.to_le_bytes());
        directory.extend_from_slice(name);
    }
    let directory_offset = u32::try_from(archive.len()).expect("small archive");
    let directory_size = u32::try_from(directory.len()).expect("small directory");
    let count = u16::try_from(members.len()).expect("few members");
    archive.extend_from_slice(&directory);
    archive.extend_from_slice(&0x0605_4b50_u32.to_le_bytes());
    archive.extend_from_slice(&[0; 4]);
    archive.extend_from_slice(&count.to_le_bytes());
    archive.extend_from_slice(&count.to_le_bytes());
    archive.extend_from_slice(&directory_size.to_le_bytes());
    archive.extend_from_slice(&directory_offset.to_le_bytes());
    archive.extend_from_slice(&0_u16.to_le_bytes());
    std::fs::write(path, archive).expect("write zip");
}

/// An uncompressed TAR of `members`.
pub fn write_tar(path: &Path, members: &[(&str, &str)]) {
    let mut archive = Vec::new();
    for (name, content) in members {
        let mut header = [0_u8; 512];
        header[..name.len()].copy_from_slice(name.as_bytes());
        header[100..108].copy_from_slice(b"0000644\0");
        header[108..116].copy_from_slice(b"0000000\0");
        header[116..124].copy_from_slice(b"0000000\0");
        header[124..136].copy_from_slice(format!("{:011o}\0", content.len()).as_bytes());
        header[136..148].copy_from_slice(b"00000000000\0");
        header[148..156].fill(b' ');
        header[156] = b'0';
        header[257..265].copy_from_slice(b"ustar\x0000");
        let sum: u32 = header.iter().map(|&byte| u32::from(byte)).sum();
        header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        archive.extend_from_slice(&header);
        archive.extend_from_slice(content.as_bytes());
        archive.resize(archive.len().next_multiple_of(512), 0);
    }
    archive.resize(archive.len() + 1024, 0);
    std::fs::write(path, archive).unwrap();
}

/// The member names of a zip file, in directory order.
pub fn zip_names(path: &Path) -> Vec<String> {
    let data = std::fs::read(path).expect("read zip");
    let word = |at: usize| usize::from(u16::from_le_bytes([data[at], data[at + 1]]));
    let long = |at: usize| {
        usize::try_from(u32::from_le_bytes([
            data[at],
            data[at + 1],
            data[at + 2],
            data[at + 3],
        ]))
        .expect("offset")
    };
    let Some(end) = data.windows(4).rposition(|window| window == b"PK\x05\x06") else {
        return Vec::new();
    };
    let (count, mut at) = (word(end + 10), long(end + 16));
    let mut names = Vec::new();
    for _ in 0..count {
        let (name_length, extra, comment) = (word(at + 28), word(at + 30), word(at + 32));
        names.push(String::from_utf8_lossy(&data[at + 46..at + 46 + name_length]).into_owned());
        at += 46 + name_length + extra + comment;
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zip_files_round_trip_and_are_valid() {
        let path = std::env::temp_dir().join(format!("lcmd-test-input-{}.zip", std::process::id()));
        write_zip(&path, &[("guide.txt", "hello"), ("docs/a.txt", "a")]);
        assert_eq!(zip_names(&path), ["guide.txt", "docs/a.txt"]);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }
}
