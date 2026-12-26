//! The vCard codec of a card (spec 15, 16; rulings 3-7, R-C2). The check of a PUT text: the structure check
//! ([`super::scan`]), the parse of `calcard` (one card: [`super::index::parse_card`]), the preconditions of spec 15 (a
//! version of the entry; a UID; an FN for a 3.0 card, ruling 4) and the index ([`super::index`]). The build and the merge
//! are [`super::build`] and [`super::merge`]. The member check of a group (ruling 11) reads rows, so the PUT runs it
//! (`object::put`), not the codec.

use calcard::vcard::{VCardProperty, VCardVersion};

use super::index::{index_of, parse_card, unsupported_version};
use crate::object::{CodecCtx, IndexValues, ObjectCodec, Parsed};
use crate::{DavError, Precondition};

/// The codec of `text/vcard` objects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VCardCodec {
    /// The versions of the entry; the first is the version of a built card (ruling 7).
    pub versions: Vec<VCardVersion>,
}

/// 400 `valid-address-data` (`dav_missing_fn`): a 3.0 card with no FN (ruling 4).
fn missing_fn() -> DavError {
    DavError::Status { status: 400, precondition: Some(Precondition::carddav("valid-address-data")), code: "dav_missing_fn" }
}

impl ObjectCodec for VCardCodec {
    fn content_type(&self) -> &'static str {
        "text/vcard"
    }

    fn extension(&self) -> &'static str {
        "vcf"
    }

    fn check(&self, text: &str, _ctx: &CodecCtx) -> Result<(Parsed, IndexValues, String), DavError> {
        let card = parse_card(text)?;
        let index = index_of(&card)?;
        if !self.versions.contains(&index.version) {
            return Err(unsupported_version());
        }
        if index.version == VCardVersion::V3_0 && card.property(&VCardProperty::Fn).is_none() {
            return Err(missing_fn());
        }
        Ok((Parsed::VCard(card), index.values, index.uid))
    }

    fn index(&self, text: &str, _ctx: &CodecCtx) -> Result<IndexValues, DavError> {
        // A stored text can come from the web app, which does not check it (S15).
        Ok(index_of(&parse_card(text)?)?.values)
    }

    fn build(&self, values: &IndexValues, ctx: &CodecCtx) -> String {
        super::build::build(values, self.versions.first().copied().unwrap_or_default(), ctx)
    }

    fn merge(&self, raw: &str, stored: &IndexValues, current: &IndexValues, _ctx: &CodecCtx) -> Result<String, DavError> {
        super::merge::merge(raw, stored, current)
    }
}
