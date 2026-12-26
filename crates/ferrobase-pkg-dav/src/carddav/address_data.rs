//! The `address-data` element of a CardDAV report (RFC 6352 section 10.4; spec 15; ruling 5, O1): its parse and the
//! render of a card.
//!
//! With no option, the text is the text that GET answers, byte for byte. A `prop` selection keeps the content lines of
//! the selected properties, and the lines that vCard asks for (`BEGIN`, `VERSION`, `UID`, `FN`, `END`), as they are in
//! the GET text (folds and group prefixes too). A `version` that is not the version of the text gives the selected
//! card in that version (`convert`). The ETag of the answer stays the ETag of the GET text (O1).

use calcard::vcard::{VCard, VCardEntry, VCardProperty, VCardVersion};

use super::convert::convert;
use super::index::{APPLE_KIND, APPLE_MEMBER};
use crate::error::{DavError, Precondition};
use crate::xml::names::{NS_CARDDAV, NS_DAV};
use crate::xml::read::Element;

/// What an `address-data` element asks for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AddressDataRequest {
    /// The names of the properties to give (in upper case); `None`: each property.
    pub props: Option<Vec<String>>,
    /// The vCard version of the answer; `None`: the stored version.
    pub version: Option<VCardVersion>,
}

/// 403 `supported-address-data` (`dav_address_data_unsupported`): a media type or a version that `dav` does not serve.
#[must_use]
pub fn unsupported_address_data() -> DavError {
    DavError::Status {
        status: 403,
        precondition: Some(Precondition::carddav("supported-address-data")),
        code: "dav_address_data_unsupported",
    }
}

/// The request of one `address-data` element. `allprop`, or no `prop`, asks for each property.
fn request_of(element: &Element) -> Result<AddressDataRequest, DavError> {
    let content_type = element.attr("content-type").map(str::trim);
    if !content_type.is_none_or(|kind| kind.eq_ignore_ascii_case("text/vcard")) {
        return Err(unsupported_address_data());
    }
    let version = match element.attr("version").map(str::trim) {
        None => None,
        Some("3.0") => Some(VCardVersion::V3_0),
        Some("4.0") => Some(VCardVersion::V4_0),
        Some(_) => return Err(unsupported_address_data()),
    };
    let mut all = false;
    let mut names: Vec<String> = Vec::new();
    for child in element.elements().filter(|child| child.name.ns == NS_CARDDAV) {
        match child.name.local.as_str() {
            "allprop" => all = true,
            "prop" => match child.attr("name").map(str::trim) {
                Some(name) if !name.is_empty() => names.push(name.to_ascii_uppercase()),
                _ => return Err(DavError::Status { status: 400, precondition: None, code: "dav_address_data_invalid" }),
            },
            // Another element is an extension.
            _ => {}
        }
    }
    let props = if all || names.is_empty() { None } else { Some(names) };
    Ok(AddressDataRequest { props, version })
}

/// The `address-data` request of the REPORT body `root` (in its `DAV:prop`); `None` when the body asks no
/// `address-data`.
///
/// # Errors
/// 403 `supported-address-data` for another media type or version; 400 for a `prop` with no name.
pub(crate) fn address_data_of(root: &Element) -> Result<Option<AddressDataRequest>, DavError> {
    let prop = root.elements().find(|child| child.name.ns == NS_DAV && child.name.local == "prop");
    let data = prop.and_then(|prop| prop.elements().find(|child| child.name.ns == NS_CARDDAV && child.name.local == "address-data"));
    data.map(request_of).transpose()
}

/// True for a property that each answer keeps (vCard asks for it).
fn always_kept(name: &str) -> bool {
    ["BEGIN", "END", "VERSION", "UID", "FN"].iter().any(|kept| name.eq_ignore_ascii_case(kept))
}

/// True when `names` selects the property `name`: by its name, or by the name of the other vCard version (`KIND` and
/// `X-ADDRESSBOOKSERVER-KIND`, `MEMBER` and `X-ADDRESSBOOKSERVER-MEMBER`).
fn selects(names: &[String], name: &str) -> bool {
    let other = if name.eq_ignore_ascii_case(APPLE_KIND) {
        Some("KIND")
    } else if name.eq_ignore_ascii_case(APPLE_MEMBER) {
        Some("MEMBER")
    } else if name.eq_ignore_ascii_case("KIND") {
        Some(APPLE_KIND)
    } else if name.eq_ignore_ascii_case("MEMBER") {
        Some(APPLE_MEMBER)
    } else {
        None
    };
    always_kept(name) || names.iter().any(|selected| selected.eq_ignore_ascii_case(name) || other.is_some_and(|other| selected == other))
}

/// True when `names` selects the entry `entry` of a parsed card.
fn keeps(names: &[String], entry: &VCardEntry) -> bool {
    matches!(entry.name, VCardProperty::Version | VCardProperty::Begin | VCardProperty::End) || selects(names, entry.name.as_str())
}

/// The property name of the content line `line` (the start of a logical line): the text before the first `;` or `:`,
/// with no group prefix (`item1.ADR` is `ADR`).
fn line_name(line: &str) -> &str {
    let end = line.find([';', ':']).unwrap_or(line.len());
    let name = &line[..end];
    name.rsplit_once('.').map_or(name, |(_, name)| name)
}

/// The lines of `raw` whose property `names` selects, with their fold lines, byte for byte.
fn selected_lines(raw: &str, names: &[String]) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut keep = false;
    for line in raw.split_inclusive('\n') {
        if !line.starts_with([' ', '\t']) {
            keep = selects(names, line_name(line.trim_end_matches(['\r', '\n'])));
        }
        if keep {
            out.push_str(line);
        }
    }
    out
}

/// The `address-data` of the card `raw` (the GET text; its parse `card`) for `request`: the text byte for byte with no
/// option; the selected lines with a `prop` selection; the card (or its selected properties) in the asked version when
/// that is not the version of the text. Call it in `resolve::blocking` (a conversion writes the card).
#[must_use]
pub fn render_card(raw: &str, card: &VCard, request: &AddressDataRequest) -> String {
    let to = request.version.filter(|version| card.version() != Some(*version));
    match (&request.props, to) {
        (None, None) => raw.to_string(),
        (None, Some(to)) => convert(raw, card, to),
        (Some(names), None) => selected_lines(raw, names),
        (Some(names), Some(to)) => {
            let kept = VCard { entries: card.entries.iter().filter(|entry| keeps(names, entry)).cloned().collect() };
            convert(raw, &kept, to)
        }
    }
}
