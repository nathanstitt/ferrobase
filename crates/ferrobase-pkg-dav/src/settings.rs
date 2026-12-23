//! The settings of the DAV package (spec 21): each key is `pkg.dav.<key>`.

use std::time::Duration;

use ferrobase_packages::rust_package::PackageContext;

use crate::object::PAGE_BYTES;
use crate::xml::XmlLimits;

/// The default of `maxAnswerBytes`, the most bytes of the answer body of one REPORT (P6): 64 MiB.
pub const ANSWER_BYTES: usize = 64 * 1024 * 1024;

/// The most that `maxObjectBytes` can be: half of one page of a read (`PAGE_BYTES`, P7), so that a row with a text of
/// that size and its other columns always fits in a page, and a list never leaves out a row that a PUT stored (final
/// review A, M6).
pub const MAX_OBJECT_BYTES: u64 = PAGE_BYTES / 2;

/// The value of `maxObjectBytes` for the configured value `configured`: at most [`MAX_OBJECT_BYTES`].
#[must_use]
pub fn object_bytes(configured: u64) -> u64 {
    configured.min(MAX_OBJECT_BYTES)
}

/// The settings of the package, with the defaults of spec 21.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DavSettings {
    /// The realm of the Basic challenge.
    pub realm: String,
    /// The most bytes of one calendar object or contact; at most [`MAX_OBJECT_BYTES`].
    pub max_object_bytes: u64,
    /// The most bytes of an XML request body.
    pub max_xml_bytes: usize,
    /// The deepest element nesting of an XML request.
    pub max_xml_depth: usize,
    /// The most recurrence instances that one query or free-busy request expands.
    pub max_expand_instances: usize,
    /// The most instances that the index computes for one series with COUNT.
    pub max_series_instances: usize,
    /// The most hrefs in one multiget.
    pub max_multiget_hrefs: usize,
    /// The most bytes of the answer body of one REPORT (`calendar-query`, `calendar-multiget`, `sync-collection` of a
    /// calendar, the principal reports).
    pub max_answer_bytes: usize,
    /// The most rows of one folder list, of one first sync (a folder or a calendar), of a calendar home and of one
    /// `principal-property-search`, of one folder DELETE, COPY or MOVE, and the most folders above a row in a walk up
    /// the tree.
    pub max_tree_items: usize,
    /// How long departures and tombstones of a mapped collection are kept.
    pub sync_retention: Duration,
    /// The longest lock timeout.
    pub lock_max_duration: Duration,
    /// The most locks at one time.
    pub max_locks: usize,
    /// The most locks of one user at one time.
    pub max_locks_per_user: usize,
}

impl DavSettings {
    /// The limits of the XML reader.
    #[must_use]
    pub fn xml_limits(&self) -> XmlLimits {
        XmlLimits { max_bytes: self.max_xml_bytes, max_depth: self.max_xml_depth }
    }

    /// The settings of `cx`; a key with no value has its default.
    #[must_use]
    pub fn from_context(cx: &PackageContext) -> DavSettings {
        let number = |key: &str, default: u64| cx.setting(key).and_then(serde_json::Value::as_u64).unwrap_or(default);
        let count = |key: &str, default: u64| usize::try_from(number(key, default)).unwrap_or(usize::MAX);
        // A duration is in milliseconds in a context: the binary parses the text of the configuration.
        let duration =
            |key: &str, default: Duration| Duration::from_millis(number(key, u64::try_from(default.as_millis()).unwrap_or(u64::MAX)));
        DavSettings {
            realm: cx.setting("realm").and_then(serde_json::Value::as_str).unwrap_or("Ferrobase").to_string(),
            max_object_bytes: object_bytes(number("maxObjectBytes", 10_485_760)),
            max_xml_bytes: count("maxXmlBytes", 1_048_576),
            max_xml_depth: count("maxXmlDepth", 64),
            max_expand_instances: count("maxExpandInstances", 1000),
            max_series_instances: count("maxSeriesInstances", 100_000),
            max_multiget_hrefs: count("maxMultigetHrefs", 1000),
            max_answer_bytes: count("maxAnswerBytes", u64::try_from(ANSWER_BYTES).unwrap_or(u64::MAX)),
            max_tree_items: count("maxTreeItems", 10_000),
            sync_retention: duration("syncRetention", Duration::from_secs(30 * 24 * 3600)),
            lock_max_duration: duration("lockMaxDuration", Duration::from_secs(600)),
            max_locks: count("maxLocks", 10_000),
            max_locks_per_user: count("maxLocksPerUser", 100),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Final review A, M6: `maxObjectBytes` is at most half of a page, so a row that a PUT stored always fits in one
    /// page of a list. The twin: a value below the bound is kept.
    #[test]
    fn max_object_bytes_fits_in_a_page() {
        assert_eq!(object_bytes(u64::MAX), PAGE_BYTES / 2);
        assert_eq!(object_bytes(PAGE_BYTES), PAGE_BYTES / 2);
        assert_eq!(object_bytes(10_485_760), 10_485_760);
    }
}
