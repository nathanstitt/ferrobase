//! CardDAV (spec 15): the typed `dav.addressbooks` entry and its check ([`entry`]), the address-book home and its books
//! ([`home`]), the extended MKCOL of a book ([`mkcol`]), the properties of a book and its PROPPATCH ([`props`]), and the
//! vCard codec ([`codec`]) with its parts: the structure check ([`scan`]), the index ([`index`]), the built card
//! ([`build`]), the merge of a web edit ([`merge`]), the conversion between 3.0 and 4.0 ([`convert`]) and the
//! `address-data` request and its render ([`address_data`]); the reports: the filter of `addressbook-query`
//! ([`filter`]), the query ([`query`]) and `addressbook-multiget` ([`multiget`]). The sync and the ctag of a book are in
//! `crate::sync`.

pub mod address_data;
pub mod build;
pub mod codec;
pub mod convert;
pub mod entry;
pub mod filter;
pub(crate) mod guard;
pub mod home;
pub mod index;
pub mod merge;
pub mod mkcol;
pub mod multiget;
pub mod props;
pub mod query;
pub mod scan;
