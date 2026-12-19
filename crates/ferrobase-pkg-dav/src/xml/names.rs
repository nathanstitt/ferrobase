//! The namespaces and the element names of the DAV layer.

/// The namespace `DAV:`.
pub const NS_DAV: &str = "DAV:";
/// The namespace of CalDAV (RFC 4791).
pub const NS_CALDAV: &str = "urn:ietf:params:xml:ns:caldav";
/// The namespace of CardDAV (RFC 6352).
pub const NS_CARDDAV: &str = "urn:ietf:params:xml:ns:carddav";
/// The namespace of the CalendarServer extensions.
pub const NS_CALSERVER: &str = "http://calendarserver.org/ns/";
/// The namespace of the Apple iCal extensions.
pub const NS_APPLE: &str = "http://apple.com/ns/ical/";
/// The namespace of the Ferrobase elements.
pub const NS_FERROBASE: &str = "urn:ferrobase:dav";

/// A property name: the namespace URI and the local name.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PropName {
    /// The namespace URI; empty when the name has no namespace.
    pub ns: String,
    /// The local name.
    pub local: String,
}

impl PropName {
    /// A name from its namespace and its local name.
    #[must_use]
    pub fn new(ns: &str, local: &str) -> PropName {
        PropName { ns: ns.to_string(), local: local.to_string() }
    }

    /// A name in the namespace `DAV:`.
    #[must_use]
    pub fn dav(local: &str) -> PropName {
        PropName::new(NS_DAV, local)
    }
}

/// The prefix that the writers use for a namespace, or `None` for a namespace with no fixed prefix.
#[must_use]
pub fn prefix_for(ns: &str) -> Option<&'static str> {
    match ns {
        NS_DAV => Some("D"),
        NS_CALDAV => Some("C"),
        NS_CARDDAV => Some("CARD"),
        NS_CALSERVER => Some("CS"),
        NS_APPLE => Some("A"),
        NS_FERROBASE => Some("F"),
        _ => None,
    }
}

/// Each fixed prefix with its namespace, in the order that a root element declares them.
pub const PREFIXES: [(&str, &str); 6] =
    [("D", NS_DAV), ("C", NS_CALDAV), ("CARD", NS_CARDDAV), ("CS", NS_CALSERVER), ("A", NS_APPLE), ("F", NS_FERROBASE)];
