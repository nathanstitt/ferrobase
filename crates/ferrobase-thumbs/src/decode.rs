//! Decode with limits, resize, and encode (rulings 14 and 15).

use std::fs::File;
use std::io::BufReader;

use image::codecs::webp::WebPEncoder;
use image::imageops::{self, FilterType};
use image::metadata::Orientation;
use image::{DynamicImage, ExtendedColorType, ImageDecoder, ImageError, ImageFormat, ImageReader, Limits};

use crate::jpeg::{self, JpegFrame};
use crate::size::{ThumbSize, geometry};

/// The largest side of a WebP image.
const WEBP_MAX_SIDE: u32 = 16_383;

/// The most pixels of a source image.
pub const MAX_PIXELS: u64 = 50_000_000;
/// The most memory that a decode may use.
pub const MAX_ALLOC: u64 = 256 * 1024 * 1024;
/// The largest source that is read.
pub const SOURCE_MAX_BYTES: u64 = 64 * 1024 * 1024;

/// The source formats that are decoded (ruling 15).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceFormat {
    /// `image/jpeg`.
    Jpeg,
    /// `image/png`.
    Png,
    /// `image/gif`.
    Gif,
    /// `image/webp`.
    WebP,
}

impl SourceFormat {
    /// `image/jpeg`, `image/png`, `image/gif`, `image/webp`; `None` for each other type.
    #[must_use]
    pub fn of_type(file_type: &str) -> Option<SourceFormat> {
        match file_type {
            "image/jpeg" => Some(SourceFormat::Jpeg),
            "image/png" => Some(SourceFormat::Png),
            "image/gif" => Some(SourceFormat::Gif),
            "image/webp" => Some(SourceFormat::WebP),
            _ => None,
        }
    }

    fn image_format(self) -> ImageFormat {
        match self {
            SourceFormat::Jpeg => ImageFormat::Jpeg,
            SourceFormat::Png => ImageFormat::Png,
            SourceFormat::Gif => ImageFormat::Gif,
            SourceFormat::WebP => ImageFormat::WebP,
        }
    }
}

/// A made thumbnail.
#[derive(Clone, PartialEq, Eq)]
pub struct Thumb {
    /// The lossless WebP bytes.
    pub webp: Vec<u8>,
    /// The width of the thumbnail.
    pub width: u32,
    /// The height of the thumbnail.
    pub height: u32,
}

impl std::fmt::Debug for Thumb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Thumb").field("width", &self.width).field("height", &self.height).field("bytes", &self.webp.len()).finish()
    }
}

/// Why no thumbnail was made. The text is fixed (no byte of the source).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ThumbError {
    /// The header claims too many pixels.
    #[error("the image has more than 50 000 000 pixels")]
    TooManyPixels,
    /// The decode needs too much memory.
    #[error("the image needs more than 256 MiB to decode")]
    TooMuchMemory,
    /// The source file is too large.
    #[error("the source is larger than 64 MiB")]
    SourceTooLarge,
    /// The bytes are not an image of the format.
    #[error("the image cannot be decoded")]
    Undecodable,
    /// The WebP encode failed.
    #[error("the thumbnail cannot be encoded")]
    Encode,
    /// The source file cannot be read.
    #[error("the source cannot be read")]
    Io,
}

impl ThumbError {
    /// True for each error that the same bytes give again (all but `Io`): the caller records it (ruling 15).
    #[must_use]
    pub fn is_permanent(&self) -> bool {
        !matches!(self, ThumbError::Io)
    }
}

/// An error of the decoder: a limit is a memory error, all else is an image that cannot be decoded.
fn decode_error(error: &ImageError) -> ThumbError {
    match error {
        ImageError::Limits(_) => ThumbError::TooMuchMemory,
        // A cut file and a bad byte are properties of the bytes; any other read error is the disk, which is not recorded.
        ImageError::IoError(io) if !matches!(io.kind(), std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::InvalidData) => {
            ThumbError::Io
        }
        _ => ThumbError::Undecodable,
    }
}

/// The most that the decoder of a JPEG holds, from its frame header. Measured with a counting allocator (a probe outside
/// the repository, `image` 0.25.10 and zune-jpeg 0.5.15, 7071 x 7071 pixels): a baseline frame holds the RGB output only
/// (3.0 bytes for each pixel, also for CMYK and for gray with 1.0), a progressive frame holds besides that 2 bytes for
/// each sample of each component: 4:2:0 RGB 6.02 bytes for each pixel, 4:4:4 RGB 9.01, gray 3.00, CMYK 4:4:4 11.01. The
/// estimate is the output plus `2 × pixels × samples for each pixel` for a progressive frame, with 10 % and 1 MiB more
/// for the padding of the blocks.
fn jpeg_peak(total_bytes: u64, pixels: u64, frame: Option<&JpegFrame>) -> u64 {
    let coefficients = frame.filter(|frame| frame.progressive).map_or(0, |frame| {
        let (samples, per) = frame.samples_per_pixel();
        pixels.saturating_mul(2).saturating_mul(samples).div_ceil(per.max(1))
    });
    total_bytes.saturating_add(coefficients).saturating_mul(11).div_ceil(10).saturating_add(1 << 20)
}

/// The source rectangle of a cover: the part of the source that the crop of the resized image shows, centered.
/// `(x, y, width, height)`; the whole source when the crop is the whole resized image.
fn source_rect(width: u32, height: u32, geometry: (u32, u32, u32, u32)) -> (u32, u32, u32, u32) {
    let (resized_width, resized_height, crop_width, crop_height) = geometry;
    let part = |side: u32, resized: u32, crop: u32| -> u32 {
        let scaled = (u64::from(crop) * u64::from(side)).div_ceil(u64::from(resized.max(1)));
        u32::try_from(scaled).unwrap_or(side).clamp(1, side)
    };
    let rect_width = part(width, resized_width, crop_width);
    let rect_height = part(height, resized_height, crop_height);
    ((width - rect_width) / 2, (height - rect_height) / 2, rect_width, rect_height)
}

/// The size of the first stage of a staged resize, or `None` when one resize is cheap enough: a part of the source that
/// is more than 2 times the output on both sides is first reduced (a box average, no buffer of 16 bytes for each pixel)
/// to 2 times the output on the side with the smaller ratio, with the ratio of the part kept.
fn stage_size(rect_width: u32, rect_height: u32, output: (u32, u32)) -> Option<(u32, u32)> {
    let (rect_width, rect_height) = (u64::from(rect_width), u64::from(rect_height));
    let (double_width, double_height) = (2 * u64::from(output.0), 2 * u64::from(output.1));
    if rect_width <= double_width || rect_height <= double_height {
        return None;
    }
    // Compares `rect_width / double_width` with `rect_height / double_height` with no division.
    let (width, height) = if rect_width * double_height <= rect_height * double_width {
        (double_width, (rect_height * double_width).div_ceil(rect_width))
    } else {
        ((rect_width * double_height).div_ceil(rect_height), double_height)
    };
    Some((u32::try_from(width).ok()?, u32::try_from(height).ok()?))
}

/// The most bytes that the work after the decode holds at one time, with the decoded image in memory: the crop (a
/// copy), the resize (a buffer of 16 bytes for each pixel of `rect width × output height`, then the output), and the
/// turn and the encode (copies of the output). Each term is the real buffer type and size of `image` 0.25.10.
fn work_peak(
    total_bytes: u64,
    bytes_per_pixel: u64,
    rect: (u32, u32, u32, u32),
    source: (u32, u32),
    output: (u32, u32),
    stage: Option<(u32, u32)>,
) -> u64 {
    let area = |width: u32, height: u32| u64::from(width) * u64::from(height);
    if let Some((stage_width, stage_height)) = stage {
        // The reduce reads the decoded image through a view of the part and writes an 8-bit RGBA image (4 bytes for
        // each pixel); then the decoded image is dropped and the exact resize works on the small image.
        let staged_bytes = area(stage_width, stage_height) * 4;
        let output_pixels = area(output.0, output.1);
        let reduce = total_bytes + staged_bytes;
        let resize = staged_bytes + area(stage_width, output.1) * 16 + output_pixels * 4;
        let encode = output_pixels * 4 * 2 + output_pixels * 8;
        return reduce.max(resize).max(encode);
    }
    let cropped = (rect.2, rect.3) != source;
    let rect_bytes = area(rect.2, rect.3) * bytes_per_pixel;
    let held = if cropped { rect_bytes } else { total_bytes };
    let output_pixels = area(output.0, output.1);
    let output_bytes = output_pixels * bytes_per_pixel;
    let resized = (rect.2, rect.3) != output;
    let resize = if resized { held + area(rect.2, output.1) * 16 + output_bytes } else { held };
    let crop = if cropped { total_bytes + rect_bytes } else { 0 };
    // The turned copy, the 8-bit copy for the encoder (at most 4 bytes for each pixel) and the buffer of the encoder.
    let encode = output_bytes * 2 + output_pixels * 8;
    crop.max(resize).max(encode)
}

/// The box of the resize: the sides are swapped when the orientation turns the image by a quarter.
fn oriented_box(size: ThumbSize, orientation: Orientation) -> ThumbSize {
    match orientation {
        Orientation::Rotate90 | Orientation::Rotate270 | Orientation::Rotate90FlipH | Orientation::Rotate270FlipH => {
            ThumbSize { width: size.height, height: size.width }
        }
        _ => ThumbSize { width: size.width, height: size.height },
    }
}

/// Makes the thumbnail of `source` (blocking: call it on a blocking thread).
///
/// # Errors
/// `ThumbError`.
pub fn make_thumb(source: File, format: SourceFormat, size: ThumbSize) -> Result<Thumb, ThumbError> {
    let length = source.metadata().map_err(|_| ThumbError::Io)?.len();
    if length > SOURCE_MAX_BYTES {
        return Err(ThumbError::SourceTooLarge);
    }

    // The JPEG decoder of `image` runs in its tolerant mode (it cannot be set to strict): it fills the rest of a cut
    // file with gray. A cut file is not an image: refuse it. The walk gives the frame header too (the memory estimate).
    let mut source = source;
    let mut frame = None;
    if format == SourceFormat::Jpeg {
        let scan = jpeg::scan(&mut source).map_err(|_| ThumbError::Io)?;
        if !scan.complete {
            return Err(ThumbError::Undecodable);
        }
        frame = scan.frame;
    }

    // No cap on the width or the height of its own: the pixel count below is the rule.
    // (`Limits` is non-exhaustive: start from none and set the one limit.)
    let mut limits = Limits::no_limits();
    limits.max_alloc = Some(MAX_ALLOC);
    let mut reader = ImageReader::with_format(BufReader::new(source), format.image_format());
    reader.limits(limits.clone());
    let mut decoder = reader.into_decoder().map_err(|error| decode_error(&error))?;

    // The header gives the size. Nothing of the pixels is read or allocated before these two checks.
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(ThumbError::TooManyPixels);
    }
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let has_alpha = decoder.color_type().has_alpha();
    let total_bytes = decoder.total_bytes();

    // The output side is known from the header: a side over the limit of WebP is refused before the decode.
    let wanted = oriented_box(size, orientation);
    let shape = geometry(width, height, wanted);
    let turned = oriented_box(ThumbSize { width: shape.2, height: shape.3 }, orientation);
    if turned.width > WEBP_MAX_SIDE || turned.height > WEBP_MAX_SIDE {
        return Err(ThumbError::Encode);
    }

    // The whole memory of the work is reserved from the header, before the pixels: the decoder (`image` checks the
    // dimensions only, and the output is allocated at once, so the output is reserved here), the crop, the resize and
    // the encode. The peak of the work is the greatest of them, as each one is dropped before the next.
    let rect = source_rect(width, height, shape);
    let bytes_per_pixel = u64::from(decoder.color_type().bytes_per_pixel());
    let decode_peak = match &frame {
        Some(_) => jpeg_peak(total_bytes, u64::from(width) * u64::from(height), frame.as_ref()),
        None => total_bytes,
    };
    let stage = stage_size(rect.2, rect.3, (shape.2, shape.3));
    let peak = decode_peak.max(work_peak(total_bytes, bytes_per_pixel, rect, (width, height), (shape.2, shape.3), stage));
    limits.clone().reserve(peak).map_err(|error| decode_error(&error))?;
    // The decoder keeps what is left after its output, as `ImageReader::decode` does.
    let mut budget = limits;
    budget.reserve(total_bytes).map_err(|error| decode_error(&error))?;
    decoder.set_limits(budget).map_err(|error| decode_error(&error))?;
    let decoded = DynamicImage::from_decoder(decoder).map_err(|error| decode_error(&error))?;

    // A cover crops the source first (the part that the thumbnail shows), then resizes that part.
    let (x, y, rect_width, rect_height) = rect;
    let part = if let Some((stage_width, stage_height)) = stage {
        // The reduce reads a view of the part: no copy of the part is made. It works in 8 bit (the output is 8 bit).
        let view = imageops::crop_imm(&decoded, x, y, rect_width, rect_height);
        let reduced = imageops::thumbnail(&*view, stage_width, stage_height);
        drop(decoded);
        DynamicImage::ImageRgba8(reduced)
    } else if (rect_width, rect_height) == (width, height) {
        decoded
    } else {
        // The copy of the part, then the source is dropped: the estimate counts one of them at the resize.
        let part = decoded.crop_imm(x, y, rect_width, rect_height);
        drop(decoded);
        part
    };
    let mut cropped =
        if (rect_width, rect_height) == (shape.2, shape.3) { part } else { part.resize_exact(shape.2, shape.3, FilterType::CatmullRom) };
    cropped.apply_orientation(orientation);

    let (width, height) = (cropped.width(), cropped.height());
    let mut webp = Vec::new();
    let encoder = WebPEncoder::new_lossless(&mut webp);
    let encoded = if has_alpha {
        encoder.encode(cropped.to_rgba8().as_raw(), width, height, ExtendedColorType::Rgba8)
    } else {
        encoder.encode(cropped.to_rgb8().as_raw(), width, height, ExtendedColorType::Rgb8)
    };
    encoded.map_err(|_| ThumbError::Encode)?;
    Ok(Thumb { webp, width, height })
}
