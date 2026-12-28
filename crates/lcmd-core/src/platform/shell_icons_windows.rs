//! Win32 side of [`super`]: icons from the system image list.

use std::cell::Cell;
use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::Mutex;

use windows_sys::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits,
    GetObjectW, ReleaseDC,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES,
};
use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows_sys::Win32::UI::Controls::{HIMAGELIST, ILD_NORMAL, ImageList_GetIcon};
use windows_sys::Win32::UI::Shell::{
    SHFILEINFOW, SHGFI_SYSICONINDEX, SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW, SHGetImageList,
    SHIL_EXTRALARGE, SHIL_JUMBO, SHIL_LARGE, SHIL_SMALL,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};
use windows_sys::core::GUID;

use super::{RgbaImage, bgra_to_rgba, icon_class_size};

/// `IID_IImageList`.
const IID_IIMAGELIST: GUID = GUID {
    data1: 0x46EB_5926,
    data2: 0x582E,
    data3: 0x4017,
    data4: [0x9F, 0xDF, 0xE8, 0x99, 0x8D, 0xAA, 0x09, 0x50],
};

/// The shell's icon lists are not safe to ask from several threads at once
/// (concurrent first use made requests fail), and a request is quick: one at a time.
static SHELL: Mutex<()> = Mutex::new(());

thread_local! {
    static COM_READY: Cell<bool> = const { Cell::new(false) };
}

/// Initialises COM for the calling thread once (apartment-threaded, as the
/// shell wants); it stays initialised until the thread ends. A thread that
/// already chose another mode can use COM as well.
fn ensure_com() {
    COM_READY.with(|ready| {
        if !ready.get() {
            // SAFETY: null reserved pointer, documented flags.
            let result =
                unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) };
            // Success, already initialised (S_FALSE) or initialised in another mode.
            if result >= 0 || result == RPC_E_CHANGED_MODE {
                ready.set(true);
            }
        }
    });
}

fn wide(text: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain(Some(0)).collect()
}

pub(super) fn icon_for_extension(ext: &str, is_dir: bool, size_px: u32) -> Option<RgbaImage> {
    ensure_com();
    let _guard = SHELL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let ext = ext.trim_start_matches('.');
    let name = if is_dir {
        "folder".to_owned()
    } else if ext.is_empty() {
        "file".to_owned()
    } else {
        format!("file.{ext}")
    };
    let attributes = if is_dir {
        FILE_ATTRIBUTE_DIRECTORY
    } else {
        FILE_ATTRIBUTE_NORMAL
    };
    let index = system_icon_index(&wide(name), attributes, SHGFI_USEFILEATTRIBUTES)?;
    image_of_index(index, size_px)
}

pub(super) fn icon_for_file(path: &Path, size_px: u32) -> Option<RgbaImage> {
    ensure_com();
    let _guard = SHELL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let index = system_icon_index(&wide(path), 0, 0)?;
    image_of_index(index, size_px)
}

/// The index in the system image list of the icon of `path` (NUL-terminated).
fn system_icon_index(
    path: &[u16],
    attributes: FILE_FLAGS_AND_ATTRIBUTES,
    flags: u32,
) -> Option<i32> {
    // SAFETY: SHFILEINFOW is plain data, all zeroes is valid.
    let mut info: SHFILEINFOW = unsafe { std::mem::zeroed() };
    // SAFETY: `path` is NUL-terminated and outlives the call, `info` is a
    // valid out buffer of the size passed.
    let result = unsafe {
        SHGetFileInfoW(
            path.as_ptr(),
            attributes,
            &raw mut info,
            u32::try_from(std::mem::size_of::<SHFILEINFOW>()).ok()?,
            SHGFI_SYSICONINDEX | flags,
        )
    };
    (result != 0).then_some(info.iIcon)
}

/// The icon number `index` of the system image list that fits `size_px`; when
/// the shell has none that large (a jumbo icon needs the 256 px icon sets),
/// the next smaller size.
fn image_of_index(index: i32, size_px: u32) -> Option<RgbaImage> {
    let mut class = icon_class_size(size_px);
    loop {
        if let Some(image) = image_of_index_in(index, class) {
            return Some(image);
        }
        class = match class {
            256 => 48,
            48 => 32,
            _ => return None,
        };
    }
}

fn image_of_index_in(index: i32, class: u32) -> Option<RgbaImage> {
    let list = match class {
        16 => SHIL_SMALL,
        32 => SHIL_LARGE,
        48 => SHIL_EXTRALARGE,
        _ => SHIL_JUMBO,
    };
    let mut raw: *mut c_void = std::ptr::null_mut();
    // SAFETY: `raw` receives an owned IImageList pointer (released below);
    // the IID is a valid GUID.
    let hr = unsafe { SHGetImageList(i32::try_from(list).ok()?, &IID_IIMAGELIST, &raw mut raw) };
    if hr < 0 || raw.is_null() {
        return None;
    }
    // An IImageList pointer is also an HIMAGELIST.
    // SAFETY: `raw` is a live IImageList until `release_com_object`.
    let icon = unsafe { ImageList_GetIcon(raw as HIMAGELIST, index, ILD_NORMAL) };
    release_com_object(raw);
    if icon.is_null() {
        return None;
    }
    let image = image_of_icon(icon);
    // SAFETY: `icon` is an icon we own, not used after this.
    unsafe { DestroyIcon(icon) };
    image
}

/// Calls `IUnknown::Release` of a COM object.
fn release_com_object(object: *mut c_void) {
    // SAFETY: every COM object starts with a pointer to its vtable whose
    // third entry (after QueryInterface and AddRef) is Release; `object` is
    // a live interface pointer owned by the caller, not used afterwards.
    unsafe {
        let vtable = *object.cast::<*const usize>();
        let release: extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(*vtable.add(2));
        release(object);
    }
}

/// Owns a bitmap handle of `GetIconInfo`.
struct Bitmap(*mut c_void);

impl Drop for Bitmap {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: a bitmap created by `GetIconInfo`, owned by us.
            unsafe { DeleteObject(self.0) };
        }
    }
}

/// Owns the screen device context.
struct ScreenDc(*mut c_void);

impl Drop for ScreenDc {
    fn drop(&mut self) {
        // SAFETY: a context from `GetDC(null)`, released once.
        unsafe { ReleaseDC(std::ptr::null_mut(), self.0) };
    }
}

fn image_of_icon(icon: HICON) -> Option<RgbaImage> {
    // SAFETY: ICONINFO is plain data.
    let mut info: ICONINFO = unsafe { std::mem::zeroed() };
    // SAFETY: `icon` is valid, `info` a valid out buffer.
    if unsafe { GetIconInfo(icon, &raw mut info) } == 0 {
        return None;
    }
    let color = Bitmap(info.hbmColor);
    let mask = Bitmap(info.hbmMask);
    if color.0.is_null() {
        // A monochrome icon: not worth supporting.
        return None;
    }
    // SAFETY: BITMAP is plain data.
    let mut bitmap: BITMAP = unsafe { std::mem::zeroed() };
    // SAFETY: `color.0` is a bitmap, the buffer has the size passed.
    let got = unsafe {
        GetObjectW(
            color.0,
            i32::try_from(std::mem::size_of::<BITMAP>()).ok()?,
            (&raw mut bitmap).cast(),
        )
    };
    if got == 0 || bitmap.bmWidth <= 0 || bitmap.bmHeight <= 0 {
        return None;
    }
    let (width, height) = (
        u32::try_from(bitmap.bmWidth).ok()?,
        u32::try_from(bitmap.bmHeight).ok()?,
    );
    // SAFETY: the screen DC is released by the guard.
    let dc = unsafe { GetDC(std::ptr::null_mut()) };
    if dc.is_null() {
        return None;
    }
    let dc = ScreenDc(dc);
    let mut pixels = read_bgra(&dc, &color, width, height)?;
    let mask_bytes = read_bgra(&dc, &mask, width, height).map(|bgra| {
        // Black is opaque, white transparent.
        bgra.as_chunks::<4>()
            .0
            .iter()
            .map(|p| u8::from(p[0] != 0))
            .collect::<Vec<u8>>()
    });
    bgra_to_rgba(&mut pixels, mask_bytes.as_deref());
    Some(RgbaImage {
        width,
        height,
        pixels,
    })
}

/// The pixels of a bitmap as top-down 32-bit BGRA.
fn read_bgra(dc: &ScreenDc, bitmap: &Bitmap, width: u32, height: u32) -> Option<Vec<u8>> {
    if bitmap.0.is_null() {
        return None;
    }
    let mut pixels = vec![0u8; usize::try_from(width).ok()? * usize::try_from(height).ok()? * 4];
    // SAFETY: BITMAPINFO is plain data.
    let mut header: BITMAPINFO = unsafe { std::mem::zeroed() };
    header.bmiHeader = BITMAPINFOHEADER {
        biSize: u32::try_from(std::mem::size_of::<BITMAPINFOHEADER>()).ok()?,
        biWidth: i32::try_from(width).ok()?,
        // Negative: rows from the top.
        biHeight: -i32::try_from(height).ok()?,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB,
        ..BITMAPINFOHEADER::default()
    };
    // SAFETY: `pixels` holds width*height*4 bytes as the header says; the
    // bitmap is not selected into a device context.
    let lines = unsafe {
        GetDIBits(
            dc.0,
            bitmap.0,
            0,
            height,
            pixels.as_mut_ptr().cast(),
            &raw mut header,
            DIB_RGB_COLORS,
        )
    };
    (lines != 0).then_some(pixels)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use windows_sys::Win32::System::Threading::{
        GR_GDIOBJECTS, GetCurrentProcess, GetGuiResources,
    };

    use super::*;

    fn gdi_objects() -> u32 {
        // SAFETY: the pseudo handle of the current process.
        unsafe { GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS) }
    }

    fn assert_sane(image: &RgbaImage, size: u32) {
        assert_eq!(image.width, size);
        assert_eq!(image.height, size);
        assert_eq!(image.pixels.len(), (size * size * 4) as usize);
        assert!(image.pixels.as_chunks::<4>().0.iter().any(|p| p[3] != 0));
    }

    #[test]
    fn a_text_file_and_a_folder_have_icons_of_every_size() {
        for (px, size) in [(16, 16), (24, 32), (40, 48)] {
            let text = icon_for_extension(".txt", false, px)
                .unwrap_or_else(|| panic!("txt icon at {px} px"));
            assert_sane(&text, size);
            let folder = icon_for_extension("", true, px)
                .unwrap_or_else(|| panic!("folder icon at {px} px"));
            assert_sane(&folder, size);
            assert_ne!(text.pixels, folder.pixels);
        }
    }

    #[test]
    fn a_large_icon_is_the_biggest_the_shell_has() {
        let image = icon_for_extension(".txt", false, 64).expect("icon");
        assert!(matches!(image.width, 48 | 256), "{}", image.width);
        assert_eq!(image.width, image.height);
    }

    #[test]
    fn several_threads_can_ask_at_once() {
        let threads: Vec<_> = (0..8)
            .map(|n| {
                std::thread::spawn(move || {
                    (0..50).all(|_| icon_for_extension(&format!("t{n}"), n % 2 == 0, 32).is_some())
                })
            })
            .collect();
        for thread in threads {
            assert!(thread.join().unwrap());
        }
    }

    #[test]
    fn an_unknown_extension_still_has_an_icon() {
        assert_sane(&icon_for_extension("zzqx", false, 32).expect("icon"), 32);
    }

    #[test]
    fn a_missing_file_has_no_icon() {
        let path = PathBuf::from(r"C:\definitely\missing\dir\nothing.exe");
        assert!(icon_for_file(&path, 32).is_none());
    }

    #[test]
    fn a_real_program_has_its_own_icon() {
        let system = std::env::var_os("SystemRoot")
            .map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
        let image = icon_for_file(&system.join("notepad.exe"), 32)
            .or_else(|| icon_for_file(&system.join("System32").join("cmd.exe"), 32))
            .expect("program icon");
        assert_sane(&image, 32);
    }

    #[test]
    fn asking_for_icons_does_not_leak_gdi_objects() {
        // Warm up: the shell creates its image lists on first use.
        let _ = icon_for_extension(".txt", false, 32);
        let before = gdi_objects();
        for round in 0..1000 {
            let ext = if round % 2 == 0 { ".txt" } else { ".pdf" };
            assert!(icon_for_extension(ext, round % 7 == 0, 32).is_some());
        }
        let after = gdi_objects();
        assert!(
            after <= before + 10,
            "GDI objects grew from {before} to {after}"
        );
    }
}
