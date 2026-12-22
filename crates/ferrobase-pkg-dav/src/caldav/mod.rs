//! CalDAV (spec 14): the typed `dav.calendars` entry and its check ([`entry`]), the calendar home and its calendars
//! ([`home`]), MKCALENDAR ([`mkcalendar`]), the properties of a calendar ([`props`]), the index of a calendar object
//! ([`index`]), the zones of a text ([`zones`]), the walk of a series ([`series`]), the structure check of a text
//! ([`scan`]) and the iCalendar codec of a PUT ([`codec`]).

pub mod codec;
pub mod entry;
pub mod home;
pub mod index;
pub mod mkcalendar;
pub mod props;
pub mod scan;
pub mod series;
pub mod zones;
