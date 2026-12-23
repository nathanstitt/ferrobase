//! CardDAV (spec 15): the typed `dav.addressbooks` entry and its check ([`entry`]), the address-book home and its books
//! ([`home`]), the extended MKCOL of a book ([`mkcol`]), the properties of a book and its PROPPATCH ([`props`]), and the
//! vCard codec ([`codec`], filled in Task 3).

pub mod codec;
pub mod entry;
pub mod home;
pub mod mkcol;
pub mod props;
