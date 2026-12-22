//! CalDAV (spec 14): the typed `dav.calendars` entry and its check ([`entry`]), the calendar home and its calendars
//! ([`home`]), MKCALENDAR ([`mkcalendar`]), the properties of a calendar ([`props`]), the index of a calendar object
//! ([`index`]), the zones of a text ([`zones`]) and the walk of a series ([`series`]).

pub mod entry;
pub mod home;
pub mod index;
pub mod mkcalendar;
pub mod props;
pub mod series;
pub mod zones;
