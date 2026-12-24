//! The `address-data` element of a CardDAV report (RFC 6352 section 10.4). Task 3 gives the type only, which
//! [`super::convert::asked_version`] reads; Task 4 adds its parse and the render of a card.

use calcard::vcard::VCardVersion;

/// What an `address-data` element asks for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AddressDataRequest {
    /// The names of the properties to give (in upper case); `None`: each property.
    pub props: Option<Vec<String>>,
    /// The vCard version of the answer; `None`: the stored version.
    pub version: Option<VCardVersion>,
}
