//! The vCard codec of a card (spec 15, 16; plan dav-4, Task 3). Task 2 gives the type, its content type and its file
//! extension, so that an address book lists its cards at their names; the check, the index, the build and the merge come
//! in Task 3, and until then each one is `DavError::NotImplemented` (the build: an empty text).

use crate::DavError;
use crate::object::{CodecCtx, IndexValues, ObjectCodec, Parsed};

/// The codec of `text/vcard` objects.
#[derive(Debug, Clone, Copy, Default)]
pub struct VCardCodec;

impl ObjectCodec for VCardCodec {
    fn content_type(&self) -> &'static str {
        "text/vcard"
    }

    fn extension(&self) -> &'static str {
        "vcf"
    }

    fn check(&self, _text: &str, _ctx: &CodecCtx) -> Result<(Parsed, IndexValues, String), DavError> {
        Err(DavError::NotImplemented)
    }

    fn index(&self, _text: &str, _ctx: &CodecCtx) -> Result<IndexValues, DavError> {
        Err(DavError::NotImplemented)
    }

    fn build(&self, _values: &IndexValues, _ctx: &CodecCtx) -> String {
        String::new()
    }

    fn merge(&self, _raw: &str, _stored: &IndexValues, _current: &IndexValues, _ctx: &CodecCtx) -> Result<String, DavError> {
        Err(DavError::NotImplemented)
    }
}
