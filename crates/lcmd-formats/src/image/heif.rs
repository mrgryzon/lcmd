//! The brands of HEIF files (HEIC, AVIF): what the `ftyp` box at the start says
//! the file is. Used to recognise pictures and to describe them.

const BRANDS: [&[u8; 4]; 13] = [
    b"heic", b"heix", b"heim", b"heis", b"hevc", b"hevx", b"mif1", b"mif2", b"msf1", b"miaf",
    b"avif", b"avis", b"avci",
];
const HEVC_BRANDS: [&[u8; 4]; 6] = [b"heic", b"heix", b"heim", b"heis", b"hevc", b"hevx"];

/// Whether `header` is an `ftyp` box with a HEIF picture brand as its major
/// brand.
#[must_use]
pub fn is_brand(header: &[u8]) -> bool {
    header.get(4..8) == Some(b"ftyp")
        && header
            .get(8..12)
            .is_some_and(|brand| BRANDS.iter().any(|known| brand == *known))
}

/// The major and the compatible brands, as far as the header goes.
fn brands(header: &[u8]) -> impl Iterator<Item = &[u8]> {
    let size = header.first_chunk().map_or(0, |size| {
        usize::try_from(u32::from_be_bytes(*size)).unwrap_or(usize::MAX)
    });
    let compatible = header.get(16..size.min(header.len())).unwrap_or_default();
    header.get(8..12).into_iter().chain(
        compatible
            .as_chunks::<4>()
            .0
            .iter()
            .map(<[u8; 4]>::as_slice),
    )
}

/// Whether the file says it holds AV1 pictures.
#[must_use]
pub fn is_avif(header: &[u8]) -> bool {
    brands(header).any(|brand| brand == b"avif" || brand == b"avis")
}

/// What to call the format: AVIF, HEIC (HEVC pictures) or just HEIF.
#[must_use]
pub fn name(header: &[u8]) -> &'static str {
    if is_avif(header) {
        "AVIF"
    } else if brands(header).any(|brand| HEVC_BRANDS.iter().any(|known| brand == *known)) {
        "HEIC"
    } else {
        "HEIF"
    }
}
