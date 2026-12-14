//! Decode with limits, resize, and encode (rulings 14 and 15).

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};

use image::codecs::webp::WebPEncoder;
use image::imageops::FilterType;
use image::metadata::Orientation;
use image::{DynamicImage, ExtendedColorType, ImageDecoder, ImageError, ImageFormat, ImageReader, Limits};

use crate::size::{ThumbSize, geometry};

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
        _ => ThumbError::Undecodable,
    }
}

/// True when an end-of-image marker (`FF D9`) follows the last start-of-scan marker (`FF DA`). Inside the entropy data
/// each `FF` byte is followed by `00` or a restart marker, so both markers are real markers. The file is read in
/// blocks, then set back to its start.
fn jpeg_is_complete(file: &mut File) -> std::io::Result<bool> {
    let mut block = [0u8; 64 * 1024];
    let mut previous = 0u8;
    let mut ended = false;
    loop {
        let read = file.read(&mut block)?;
        if read == 0 {
            break;
        }
        for &byte in &block[..read] {
            if previous == 0xFF {
                match byte {
                    0xDA => ended = false,
                    0xD9 => ended = true,
                    _ => {}
                }
            }
            previous = byte;
        }
    }
    file.seek(SeekFrom::Start(0))?;
    Ok(ended)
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
    // file with gray. A cut file is not an image: refuse it.
    let mut source = source;
    if format == SourceFormat::Jpeg && !jpeg_is_complete(&mut source).map_err(|_| ThumbError::Io)? {
        return Err(ThumbError::Undecodable);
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
    // `DynamicImage::from_decoder` allocates the whole output at once and no decoder checks its size against the
    // limit first (the PNG decoder checks the dimensions only), so the output is reserved here, as
    // `ImageReader::decode` does.
    let mut budget = limits;
    budget.reserve(decoder.total_bytes()).map_err(|error| decode_error(&error))?;

    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let has_alpha = decoder.color_type().has_alpha();
    let decoded = DynamicImage::from_decoder(decoder).map_err(|error| decode_error(&error))?;

    let wanted = oriented_box(size, orientation);
    let (resized_width, resized_height, crop_width, crop_height) = geometry(decoded.width(), decoded.height(), wanted);
    let resized = if (resized_width, resized_height) == (decoded.width(), decoded.height()) {
        decoded
    } else {
        decoded.resize_exact(resized_width, resized_height, FilterType::CatmullRom)
    };
    let mut cropped = resized.crop_imm((resized_width - crop_width) / 2, (resized_height - crop_height) / 2, crop_width, crop_height);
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
