//! Thumbnails of images (part 1e-5, rulings 14 and 15): decode with limits, resize, and lossless WebP output.

mod decode;
mod jpeg;
mod size;

pub use decode::{MAX_ALLOC, MAX_PIXELS, SOURCE_MAX_BYTES, SourceFormat, Thumb, ThumbError, make_thumb};
pub use size::{ThumbSize, geometry};
