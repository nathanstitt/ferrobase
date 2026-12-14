//! Tests of the thumbnail crate (part 1e-5, Task 5). Each image is made here from fixed pixels or fixed header bytes.

use std::fs::File;
use std::io::{BufReader, Cursor};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use ferrobase_thumbs::{MAX_PIXELS, SOURCE_MAX_BYTES, SourceFormat, Thumb, ThumbError, ThumbSize, geometry, make_thumb};
use image::codecs::gif::GifEncoder;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::webp::WebPEncoder;
use image::metadata::Orientation;
use image::{DynamicImage, ExtendedColorType, Frame, ImageDecoder, ImageEncoder, ImageFormat, ImageReader, RgbaImage};

/// The low byte of a number: a fixed pattern of pixels.
#[expect(clippy::cast_possible_truncation, reason = "the value is taken modulo 256")]
fn byte(value: u32) -> u8 {
    (value % 256) as u8
}

fn size(width: u32, height: u32) -> ThumbSize {
    ThumbSize { width, height }
}

fn tempdir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

/// Writes `bytes` to a file of the directory and opens it.
fn file_of(dir: &tempfile::TempDir, bytes: &[u8]) -> File {
    let path: PathBuf = dir.path().join("source");
    std::fs::write(&path, bytes).unwrap();
    File::open(path).unwrap()
}

fn rgba_image(width: u32, height: u32, pixel: impl Fn(u32, u32) -> [u8; 4]) -> RgbaImage {
    RgbaImage::from_fn(width, height, |x, y| image::Rgba(pixel(x, y)))
}

fn png_of(width: u32, height: u32, pixel: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    rgba_image(width, height, pixel).write_to(&mut out, ImageFormat::Png).unwrap();
    out.into_inner()
}

/// A little-endian TIFF block with one entry: the orientation.
fn exif_orientation(value: u16) -> Vec<u8> {
    let mut tiff = vec![b'I', b'I', 42, 0, 8, 0, 0, 0, 1, 0];
    tiff.extend_from_slice(&0x0112u16.to_le_bytes());
    tiff.extend_from_slice(&3u16.to_le_bytes());
    tiff.extend_from_slice(&1u32.to_le_bytes());
    tiff.extend_from_slice(&value.to_le_bytes());
    tiff.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    tiff
}

fn jpeg_of(width: u32, height: u32, exif: Option<Vec<u8>>, pixel: impl Fn(u32, u32) -> [u8; 3]) -> Vec<u8> {
    let mut data = Vec::new();
    for y in 0..height {
        for x in 0..width {
            data.extend_from_slice(&pixel(x, y));
        }
    }
    let mut out = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut out, 95);
    if let Some(exif) = exif {
        encoder.set_exif_metadata(exif).unwrap();
    }
    encoder.encode(&data, width, height, ExtendedColorType::Rgb8).unwrap();
    out
}

fn gif_of(frames: &[RgbaImage]) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut encoder = GifEncoder::new(&mut out);
        for frame in frames {
            encoder.encode_frame(Frame::new(frame.clone())).unwrap();
        }
    }
    out
}

fn webp_of(width: u32, height: u32) -> Vec<u8> {
    let mut data = Vec::new();
    for y in 0..height {
        for x in 0..width {
            data.extend_from_slice(&[byte(x % 251), byte(y % 241), byte((x + y) % 239)]);
        }
    }
    let mut out = Vec::new();
    WebPEncoder::new_lossless(&mut out).encode(&data, width, height, ExtendedColorType::Rgb8).unwrap();
    out
}

fn decoded(thumb: &Thumb) -> DynamicImage {
    image::load_from_memory_with_format(&thumb.webp, ImageFormat::WebP).unwrap()
}

/// A PNG with a true header of `width` × `height` and a short IDAT: a stored deflate block that is cut (no end, no
/// checksum). The decoder reads the header and the size at once; its pixels are not there.
fn header_only_png(width: u32, height: u32, color: png::ColorType, depth: png::BitDepth) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(color);
    encoder.set_depth(depth);
    {
        let mut writer = encoder.write_header().unwrap();
        let mut idat = vec![0x78, 0x01, 0x00, 0xe8, 0x03, 0x17, 0xfc];
        idat.extend_from_slice(&[0u8; 1000]);
        writer.write_chunk(png::chunk::IDAT, &idat).unwrap();
        // The writer is dropped here; it cannot finish the image, and the file has no more than this.
    }
    out
}

fn bomb_png() -> Vec<u8> {
    header_only_png(30_000, 30_000, png::ColorType::Grayscale, png::BitDepth::One)
}

// ---- Facts B6 to B9 ----

#[test]
fn b6_a_small_png_of_a_large_size() {
    let bytes = bomb_png();
    assert!(bytes.len() < 4096, "{} bytes", bytes.len());
    let reader = ImageReader::with_format(BufReader::new(Cursor::new(bytes)), ImageFormat::Png);
    let decoder = reader.into_decoder().unwrap();
    assert_eq!(decoder.dimensions(), (30_000, 30_000));
}

#[test]
fn b7_exif_orientation_of_a_jpeg() {
    let bytes = jpeg_of(40, 20, Some(exif_orientation(6)), |_, _| [10, 20, 30]);
    let reader = ImageReader::with_format(BufReader::new(Cursor::new(bytes)), ImageFormat::Jpeg);
    let mut decoder = reader.into_decoder().unwrap();
    assert_eq!(decoder.orientation().unwrap(), Orientation::Rotate90);
}

#[test]
fn b8_the_first_frame_of_an_animation() {
    let red = rgba_image(8, 8, |_, _| [255, 0, 0, 255]);
    let green = rgba_image(8, 8, |_, _| [0, 255, 0, 255]);
    let bytes = gif_of(&[red, green]);
    let reader = ImageReader::with_format(BufReader::new(Cursor::new(bytes)), ImageFormat::Gif);
    let decoder = reader.into_decoder().unwrap();
    let first = DynamicImage::from_decoder(decoder).unwrap().to_rgba8();
    assert_eq!(first.dimensions(), (8, 8));
    assert_eq!(first.get_pixel(0, 0).0, [255, 0, 0, 255]);
    // `image` 0.25.10 writes no animated WebP (`WebPEncoder` makes one still image), so no animated WebP case is made.
}

// ---- H1 ----

#[test]
fn the_geometry() {
    let table = [
        ((1000, 500, size(200, 200)), (400, 200, 200, 200)),
        ((1000, 500, size(800, 0)), (800, 400, 800, 400)),
        ((1000, 500, size(0, 100)), (200, 100, 200, 100)),
        ((100, 50, size(200, 200)), (100, 50, 100, 50)),
        ((100, 50, size(800, 0)), (100, 50, 100, 50)),
        ((1, 10_000, size(200, 200)), (1, 10_000, 1, 200)),
        ((3000, 2, size(64, 64)), (3000, 2, 64, 2)),
    ];
    for ((w, h, s), want) in table {
        assert_eq!(geometry(w, h, s), want, "{w}x{h} into {s:?}");
    }
    // Each side is at least 1.
    assert_eq!(geometry(10_000, 1, size(0, 1)), (10_000, 1, 10_000, 1));
    assert_eq!(geometry(10_000, 1, size(5, 0)), (5, 1, 5, 1));

    for good in ["200x200", "0x10", "2048x0"] {
        assert!(ThumbSize::parse(good).is_some(), "{good}");
    }
    assert_eq!(ThumbSize::parse("200x200"), Some(size(200, 200)));
    assert_eq!(ThumbSize::parse("0x10"), Some(size(0, 10)));
    assert_eq!(ThumbSize::parse("2048x0"), Some(size(2048, 0)));
    for bad in ["0x0", "2049x1", "01x1", "1x", "x1", "1X1", "-1x1", "99999999x1", "", "+1x1", "1x1 ", "1x01"] {
        assert_eq!(ThumbSize::parse(bad), None, "{bad:?}");
    }
}

// ---- H2 ----

#[test]
fn a_pixel_bomb_is_refused_before_its_pixels() {
    let dir = tempdir();
    assert!(u64::from(30_000u32) * u64::from(30_000u32) > MAX_PIXELS);
    let result = make_thumb(file_of(&dir, &bomb_png()), SourceFormat::Png, size(200, 200));
    assert_eq!(result.unwrap_err(), ThumbError::TooManyPixels);

    // The twin: just under the limit, the same way made. Its data is cut, so it is undecodable, not too large.
    const { assert!(7072u64 * 7070 <= MAX_PIXELS) };
    let twin = header_only_png(7072, 7070, png::ColorType::Grayscale, png::BitDepth::One);
    let result = make_thumb(file_of(&dir, &twin), SourceFormat::Png, size(200, 200));
    assert_eq!(result.unwrap_err(), ThumbError::Undecodable);
}

// ---- H3 ----

#[test]
fn a_memory_bomb_is_refused() {
    let dir = tempdir();
    let bomb = header_only_png(7000, 7000, png::ColorType::Rgba, png::BitDepth::Sixteen);
    const { assert!(7000u64 * 7000 <= MAX_PIXELS) };
    let result = make_thumb(file_of(&dir, &bomb), SourceFormat::Png, size(200, 200));
    assert_eq!(result.unwrap_err(), ThumbError::TooMuchMemory);

    // The twin: 2000 x 2000 RGBA 8 bit (16 MB) makes a thumbnail.
    let ok = png_of(2000, 2000, |x, y| [byte(x), byte(y), 7, 255]);
    let thumb = make_thumb(file_of(&dir, &ok), SourceFormat::Png, size(100, 100)).unwrap();
    assert_eq!((thumb.width, thumb.height), (100, 100));
}

// ---- H4 ----

#[test]
fn the_orientation_applies() {
    let dir = tempdir();
    // The left 8 columns are red, the rest is blue (a thin column would blur at the scale of 1/4). JPEG is lossy: the
    // colors are near, not equal.
    let pixel = |x: u32, _y: u32| if x < 8 { [255, 0, 0] } else { [0, 0, 255] };
    let turned = jpeg_of(40, 20, Some(exif_orientation(6)), pixel);
    // The size `0x10` (height 10): the turned image is 20 x 40, so the thumbnail is 5 x 10.
    let thumb = make_thumb(file_of(&dir, &turned), SourceFormat::Jpeg, size(0, 10)).unwrap();
    assert_eq!((thumb.width, thumb.height), (5, 10));
    let image = decoded(&thumb).to_rgba8();
    let top = image.get_pixel(2, 0).0;
    assert!(top[0] > 200 && top[2] < 60, "{top:?}");
    let bottom = image.get_pixel(2, 9).0;
    assert!(bottom[2] > 200 && bottom[0] < 60, "{bottom:?}");

    // The same image with no EXIF is not turned: 40 x 20 gives 20 x 10 at the height 10.
    let plain = jpeg_of(40, 20, None, pixel);
    let thumb = make_thumb(file_of(&dir, &plain), SourceFormat::Jpeg, size(0, 10)).unwrap();
    assert_eq!((thumb.width, thumb.height), (20, 10));
    // With a width of 10 and no height, the shape differs too: 10 x 5 plain, 10 x 20 turned.
    let thumb = make_thumb(file_of(&dir, &plain), SourceFormat::Jpeg, size(10, 0)).unwrap();
    assert_eq!((thumb.width, thumb.height), (10, 5));
    let thumb = make_thumb(file_of(&dir, &turned), SourceFormat::Jpeg, size(10, 0)).unwrap();
    assert_eq!((thumb.width, thumb.height), (10, 20));
}

// ---- H5 ----

#[test]
fn each_format_makes_a_webp() {
    let dir = tempdir();
    let pixel = |x: u32, y: u32| [byte(x), byte(y), 128, 255];
    let sources = [
        (SourceFormat::Png, png_of(300, 150, pixel)),
        (SourceFormat::Jpeg, jpeg_of(300, 150, None, |x, y| [byte(x), byte(y), 128])),
        (SourceFormat::Gif, gif_of(&[rgba_image(300, 150, pixel)])),
        (SourceFormat::WebP, webp_of(300, 150)),
    ];
    for (format, bytes) in sources {
        let thumb = make_thumb(file_of(&dir, &bytes), format, size(100, 100)).unwrap();
        assert_eq!((thumb.width, thumb.height), (100, 100), "{format:?}");
        let image = decoded(&thumb);
        assert_eq!((image.width(), image.height()), (100, 100), "{format:?}");
    }
}

// ---- H6 ----

#[test]
fn an_animation_gives_its_first_frame() {
    let dir = tempdir();
    let red = rgba_image(20, 20, |_, _| [255, 0, 0, 255]);
    let green = rgba_image(20, 20, |_, _| [0, 255, 0, 255]);
    let bytes = gif_of(&[red, green]);
    let thumb = make_thumb(file_of(&dir, &bytes), SourceFormat::Gif, size(10, 10)).unwrap();
    let image = decoded(&thumb).to_rgba8();
    assert_eq!(image.get_pixel(5, 5).0, [255, 0, 0, 255]);
}

// ---- H7 ----

#[test]
fn a_text_and_a_cut_image_are_undecodable() {
    let dir = tempdir();
    for format in [SourceFormat::Png, SourceFormat::Jpeg, SourceFormat::Gif, SourceFormat::WebP] {
        let result = make_thumb(file_of(&dir, b"not an image at all"), format, size(10, 10));
        assert_eq!(result.unwrap_err(), ThumbError::Undecodable, "{format:?}");
    }
    let whole = jpeg_of(64, 64, None, |x, y| [byte(x * 4), byte(y * 4), 99]);
    let ok = make_thumb(file_of(&dir, &whole), SourceFormat::Jpeg, size(10, 10));
    assert!(ok.is_ok());
    let cut = &whole[..whole.len() / 2];
    let result = make_thumb(file_of(&dir, cut), SourceFormat::Jpeg, size(10, 10));
    assert_eq!(result.unwrap_err(), ThumbError::Undecodable);

    // A true type claim of another format.
    let png = png_of(8, 8, |_, _| [1, 2, 3, 255]);
    let result = make_thumb(file_of(&dir, &png), SourceFormat::Jpeg, size(10, 10));
    assert_eq!(result.unwrap_err(), ThumbError::Undecodable);

    assert!(ThumbError::Undecodable.is_permanent());
    assert!(!ThumbError::Io.is_permanent());
    for permanent in [ThumbError::TooManyPixels, ThumbError::TooMuchMemory, ThumbError::SourceTooLarge, ThumbError::Encode] {
        assert!(permanent.is_permanent(), "{permanent:?}");
    }
}

// ---- H8 ----

#[test]
fn a_large_source_is_not_read() {
    let dir = tempdir();
    let path = dir.path().join("big");
    let file = File::create(&path).unwrap();
    file.set_len(SOURCE_MAX_BYTES + 1).unwrap();
    drop(file);
    let result = make_thumb(File::open(&path).unwrap(), SourceFormat::Png, size(10, 10));
    assert_eq!(result.unwrap_err(), ThumbError::SourceTooLarge);

    // The twin: a file of exactly the limit is read (zeros: not an image, so undecodable).
    let file = File::create(&path).unwrap();
    file.set_len(SOURCE_MAX_BYTES).unwrap();
    drop(file);
    let result = make_thumb(File::open(&path).unwrap(), SourceFormat::Png, size(10, 10));
    assert_eq!(result.unwrap_err(), ThumbError::Undecodable);
}

// ---- H9 ----

#[test]
fn alpha_is_kept() {
    let dir = tempdir();
    let bytes = png_of(40, 40, |x, _| if x < 20 { [255, 0, 0, 0] } else { [0, 0, 255, 255] });
    let thumb = make_thumb(file_of(&dir, &bytes), SourceFormat::Png, size(20, 20)).unwrap();
    let image = decoded(&thumb);
    assert!(image.color().has_alpha());
    assert_eq!(image.to_rgba8().get_pixel(0, 0).0[3], 0);
    assert_eq!(image.to_rgba8().get_pixel(19, 0).0[3], 255);

    let jpeg = jpeg_of(40, 40, None, |_, _| [1, 2, 3]);
    let thumb = make_thumb(file_of(&dir, &jpeg), SourceFormat::Jpeg, size(20, 20)).unwrap();
    assert_eq!(decoded(&thumb).color(), image::ColorType::Rgb8);
}

// ---- H10 ----

#[test]
fn the_type_list() {
    assert_eq!(SourceFormat::of_type("image/jpeg"), Some(SourceFormat::Jpeg));
    assert_eq!(SourceFormat::of_type("image/png"), Some(SourceFormat::Png));
    assert_eq!(SourceFormat::of_type("image/gif"), Some(SourceFormat::Gif));
    assert_eq!(SourceFormat::of_type("image/webp"), Some(SourceFormat::WebP));
    for other in ["image/svg+xml", "image/heic", "image/bmp", "image/tiff", "text/plain", "image/png; x=1", "", "IMAGE/PNG"] {
        assert_eq!(SourceFormat::of_type(other), None, "{other:?}");
    }
}

// ---- Extra ----

#[test]
fn the_debug_of_a_thumb_has_no_bytes() {
    let thumb = Thumb { webp: vec![1, 2, 3], width: 4, height: 5 };
    let text = format!("{thumb:?}");
    assert!(text.contains('4') && text.contains('5') && text.contains('3'), "{text}");
    assert!(!text.contains("[1, 2, 3]"), "{text}");
}
