//! The size of a thumbnail and the geometry of its resize and crop (ruling 14).

/// The largest side of a thumbnail (spec section 9).
const MAX_SIDE: u32 = 2048;

/// A thumbnail size (spec section 9): each side 0 to 2048, not both 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThumbSize {
    /// The width; 0 keeps the ratio.
    pub width: u32,
    /// The height; 0 keeps the ratio.
    pub height: u32,
}

impl ThumbSize {
    /// The size of a text `<w>x<h>` by the rule of the schema (fact F21); `None` else.
    #[must_use]
    pub fn parse(text: &str) -> Option<ThumbSize> {
        let (width, height) = text.split_once('x')?;
        let width = parse_side(width)?;
        let height = parse_side(height)?;
        if width == 0 && height == 0 {
            return None;
        }
        Some(ThumbSize { width, height })
    }
}

/// A side: decimal digits only, no sign and no leading zero, at most 2048.
fn parse_side(text: &str) -> Option<u32> {
    let digits = text.as_bytes();
    if digits.is_empty() || digits.len() > 4 || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    if digits.len() > 1 && digits[0] == b'0' {
        return None;
    }
    let side: u32 = text.parse().ok()?;
    (side <= MAX_SIDE).then_some(side)
}

/// The side of the resized image: at least 1.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is at most the source side (the scale is at most 1) and is not negative; `as` also saturates"
)]
fn scaled(side: u32, scale: f64) -> u32 {
    ((f64::from(side) * scale).round() as u32).max(1)
}

/// The resize and the crop of ruling 14 for a source of `width` × `height` (after its orientation):
/// `(resized_width, resized_height, crop_width, crop_height)`, each at least 1; the crop is centered.
#[must_use]
pub fn geometry(width: u32, height: u32, size: ThumbSize) -> (u32, u32, u32, u32) {
    let width = width.max(1);
    let height = height.max(1);
    let (w, h) = (f64::from(width), f64::from(height));
    let (box_w, box_h) = (f64::from(size.width), f64::from(size.height));
    let (scale, covers) = match (size.width, size.height) {
        (0, 0) => (1.0, false),
        (0, _) => ((box_h / h).min(1.0), false),
        (_, 0) => ((box_w / w).min(1.0), false),
        _ => ((box_w / w).max(box_h / h).min(1.0), true),
    };
    let resized_width = scaled(width, scale);
    let resized_height = scaled(height, scale);
    if covers {
        (resized_width, resized_height, size.width.min(resized_width), size.height.min(resized_height))
    } else {
        (resized_width, resized_height, resized_width, resized_height)
    }
}
