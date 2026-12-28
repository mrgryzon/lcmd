# Picture fixtures

`make.sh OUTPUT_DIR` makes them all, from an image it computes itself: 64 by 48
pixels (`grid.avif`: 128 by 64) whose red grows to the right and whose green grows
downwards. No photos and nothing from the web. It needs `cwebp`, `webpmux`,
`avifenc`, `cjxl`, ImageMagick and Python and runs in a throwaway container, from
the root of the checkout:

```sh
docker run --rm -v "$PWD/crates/lcmd-formats/tests/fixtures/image:/f" debian:13 bash -c '
  apt-get update && apt-get install -y --no-install-recommends \
    webp libavif-bin libjxl-tools python3 imagemagick && /f/make.sh /f'
```

They were made with Debian 13's libwebp 1.5.0, libavif 1.2.1 (aom 3.12.1) and
libjxl 0.11.2.

| Files | What they are |
|---|---|
| `lossy`, `lossless`, `*-alpha`, `animated` `.webp` | The two kinds of WebP, with and without transparency, and two frames |
| `8bit-*`, `10bit-*`, `12bit-*`, `gray`, `lossless` `.avif` | Depths and chroma layouts; `limited`: video range; `lossless`: stored as RGB |
| `alpha.avif`, `alpha-premultiplied.avif` | Transparency, the second with the colours multiplied by it |
| `rotated.avif`, `mirrored.avif` | `irot` 1 (a quarter turn to the left), `imir` 1 (left and right change places) |
| `grid.avif` | Two tiles side by side |
| `progressive.avif` | Two layers, a coarse one and the picture |
| `hdr-pq.avif`, `hdr-pq.jxl` | BT.2020 colours with the PQ curve (HDR10) |
| `lossy`, `lossless`, `alpha`, `gray` `.jxl` | JPEG XL |
| `from-jpeg.jxl` | A JPEG packed without loss |
| `turned-1.jpg` to `turned-8.jpg` | A photo stored as each of the eight Exif orientations says; upright, 48 by 32 pixels with a red, green, blue and white quarter |
| `turned-6.tif`, `.webp`, `.avif` | The same photo with orientation 6 (a quarter turn to the right) in the other formats |
| `turned-6-irot.avif` | `irot` 3 and an Exif orientation of 6: only `irot` counts |
| `rotated.jxl`, `rotated.jpg` | A JPEG whose Exif orientation is 6 (a quarter turn to the right), and the JPEG XL made of it, which has the turn in its header |

`src/image/tests.rs` compares each with the original; `image_corruption.rs`
damages them; the GUI tests of `lcmd-app` show some. There is no HEIC file with
pictures: HEVC is not decoded by lcmd, and its tests use only a header.
