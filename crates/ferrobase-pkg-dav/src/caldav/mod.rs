//! CalDAV (spec 14): the typed `dav.calendars` entry and its check ([`entry`]), the calendar home and its calendars
//! ([`home`]), the expansion of a text in a time range ([`expand`]), MKCALENDAR ([`mkcalendar`]), the properties of a
//! calendar ([`props`]), the index of a calendar object ([`index`]), the zones of a text ([`zones`]), the walk of a
//! series ([`series`]), the structure check of a text ([`scan`]), the iCalendar codec of a PUT ([`codec`]), the text
//! built from the index ([`build`]), the merge of web edits into a stored text ([`merge`]), and the `calendar-query`
//! REPORT ([`query`]) with its filter ([`filter`]) and its `calendar-data` ([`calendar_data`]), and the
//! `calendar-multiget` REPORT ([`multiget`]).

pub mod build;
pub mod calendar_data;
pub mod codec;
pub mod entry;
pub mod expand;
pub mod filter;
pub mod home;
pub mod index;
pub mod merge;
pub mod mkcalendar;
pub mod multiget;
pub mod props;
pub mod query;
pub mod scan;
pub mod series;
pub mod zones;
