//! The reader of request bodies (spec 13.2, 20.1, 21).

use quick_xml::events::{BytesStart, Event};
use quick_xml::name::{NamespaceResolver, ResolveResult};
use quick_xml::reader::NsReader;

use crate::error::DavError;
use crate::xml::names::{NS_CALDAV, NS_DAV, PropName};
use crate::xml::text::{esc, is_xml_char};

/// The limits of the reader: the settings `maxXmlBytes` and `maxXmlDepth`.
#[derive(Debug, Clone, Copy)]
pub struct XmlLimits {
    /// The most bytes of a body.
    pub max_bytes: usize,
    /// The deepest element nesting.
    pub max_depth: usize,
}

/// The value of a dead property (RFC 4918 section 4.3): what the server must keep and give back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XmlValue {
    /// The inner XML. Each child element declares its namespace, and keeps each attribute, also one with a prefix.
    pub xml: String,
    /// The `xml:lang` in scope on the property element: its own, or the one of an ancestor.
    pub lang: Option<String>,
}

/// What a PROPFIND asks for.
#[derive(Debug, Clone, PartialEq)]
pub enum PropRequest {
    /// `allprop`, with the names of `include`.
    AllProp {
        /// The names that `DAV:include` adds.
        include: Vec<PropName>,
    },
    /// `propname`.
    PropName,
    /// `prop`: the named properties.
    Prop(Vec<PropName>),
}

/// One change of a PROPPATCH.
#[derive(Debug, Clone, PartialEq)]
pub enum PatchOp {
    /// `set`.
    Set(PropName, XmlValue),
    /// `remove`.
    Remove(PropName),
}

/// A parsed request body.
#[derive(Debug, Clone, PartialEq)]
pub enum RequestBody {
    /// A PROPFIND.
    Propfind(PropRequest),
    /// A PROPPATCH: the changes in document order.
    Proppatch(Vec<PatchOp>),
    /// A LOCK.
    LockInfo {
        /// Whether the scope is exclusive.
        exclusive: bool,
        /// The owner as its XML text.
        owner: Option<String>,
    },
    /// A `sync-collection` REPORT.
    SyncCollection {
        /// The sync token, if the client has one.
        token: Option<String>,
        /// The sync level.
        level: String,
        /// The most results.
        limit: Option<usize>,
        /// The requested properties.
        props: Vec<PropName>,
    },
    /// An extended MKCOL (RFC 5689).
    Mkcol {
        /// The resource types.
        resource_types: Vec<PropName>,
        /// The other properties to set.
        set: Vec<(PropName, XmlValue)>,
    },
    /// Another body, for a reader of a later task.
    Other {
        /// The root element.
        root: PropName,
        /// The body text.
        raw: String,
    },
}

/// A refusal with the status 400.
fn refusal(code: &'static str) -> DavError {
    DavError::Status { status: 400, precondition: None, code }
}

fn invalid() -> DavError {
    refusal("dav_xml_invalid")
}

/// The namespace of the prefix `xml`.
const NS_XML: &str = "http://www.w3.org/XML/1998/namespace";

/// An attribute with its namespace (empty for an attribute with no prefix).
struct Attr {
    ns: String,
    local: String,
    value: String,
}

/// An element of the parsed body.
pub(crate) struct Element {
    pub(crate) name: PropName,
    /// Each attribute but a namespace declaration.
    attrs: Vec<Attr>,
    /// The `xml:lang` in scope: the own one, or the one of the nearest ancestor that has one.
    lang: Option<String>,
    children: Vec<Node>,
}

enum Node {
    Text(String),
    Element(Element),
}

impl Element {
    /// The value of the attribute `local` with no namespace.
    pub(crate) fn attr(&self, local: &str) -> Option<&str> {
        self.attrs.iter().find(|attr| attr.ns.is_empty() && attr.local == local).map(|attr| attr.value.as_str())
    }

    /// The child elements, in document order.
    pub(crate) fn elements(&self) -> impl Iterator<Item = &Element> {
        self.children.iter().filter_map(|node| match node {
            Node::Element(element) => Some(element),
            Node::Text(_) => None,
        })
    }

    fn child(&self, local: &str) -> Option<&Element> {
        self.elements().find(|element| element.name.ns == NS_DAV && element.name.local == local)
    }

    /// The text of the element with no element inside, trimmed.
    pub(crate) fn text(&self) -> String {
        let mut text = String::new();
        for node in &self.children {
            if let Node::Text(part) = node {
                text.push_str(part);
            }
        }
        text.trim().to_string()
    }

    /// The names of the child elements.
    fn names(&self) -> Vec<PropName> {
        self.elements().map(|element| element.name.clone()).collect()
    }

    /// The content as XML text, with the namespace of each element declared on it.
    fn inner_xml(&self) -> String {
        let mut out = String::new();
        write_nodes(&mut out, &self.children, None);
        out
    }

    /// The element as the value of a dead property.
    fn value(&self) -> XmlValue {
        XmlValue { xml: self.inner_xml(), lang: self.lang.clone() }
    }
}

fn write_nodes(out: &mut String, nodes: &[Node], parent_ns: Option<&str>) {
    for node in nodes {
        match node {
            Node::Text(text) => out.push_str(&esc(text)),
            Node::Element(element) => write_element(out, element, parent_ns),
        }
    }
}

fn write_element(out: &mut String, element: &Element, parent_ns: Option<&str>) {
    out.push('<');
    out.push_str(&element.name.local);
    if parent_ns != Some(element.name.ns.as_str()) {
        out.push_str(" xmlns=\"");
        out.push_str(&esc(&element.name.ns));
        out.push('"');
    }
    let mut generated = 0_usize;
    for attr in &element.attrs {
        out.push(' ');
        let prefix = match attr.ns.as_str() {
            "" => String::new(),
            NS_XML => "xml:".to_string(),
            ns => {
                generated += 1;
                out.push_str(&format!("xmlns:p{generated}=\"{}\" ", esc(ns)));
                format!("p{generated}:")
            }
        };
        out.push_str(&prefix);
        out.push_str(&attr.local);
        out.push_str("=\"");
        out.push_str(&esc(&attr.value));
        out.push('"');
    }
    if element.children.is_empty() {
        out.push_str("/>");
        return;
    }
    out.push('>');
    write_nodes(out, &element.children, Some(element.name.ns.as_str()));
    out.push_str("</");
    out.push_str(&element.name.local);
    out.push('>');
}

fn namespace(resolved: &ResolveResult<'_>) -> Result<String, DavError> {
    match resolved {
        ResolveResult::Bound(ns) => Ok(ns.as_ref().to_string()),
        ResolveResult::Unbound => Ok(String::new()),
        ResolveResult::Unknown(_) => Err(invalid()),
    }
}

/// An element from its start tag. `parent_lang` is the `xml:lang` in scope outside it. An attribute with a prefix that
/// no declaration binds is refused, like an element with such a prefix.
fn open_element(resolver: &NamespaceResolver, ns: String, start: &BytesStart<'_>, parent_lang: Option<&str>) -> Result<Element, DavError> {
    let name = PropName { ns, local: start.local_name().as_ref().to_string() };
    let mut attrs = Vec::new();
    let mut lang = parent_lang.map(str::to_string);
    for attribute in start.attributes() {
        let attribute = attribute.map_err(|_| invalid())?;
        let key: &str = attribute.key.as_ref();
        if key == "xmlns" || key.starts_with("xmlns:") {
            continue;
        }
        let (resolved_attr, local) = resolver.resolve_attribute(attribute.key);
        let ns = namespace(&resolved_attr)?;
        let value = attribute.normalized_value(quick_xml::XmlVersion::Implicit1_0).map_err(|_| invalid())?.into_owned();
        if !value.chars().all(is_xml_char) {
            return Err(invalid());
        }
        let local = local.as_ref().to_string();
        if ns == NS_XML && local == "lang" {
            lang = Some(value.clone()).filter(|lang| !lang.is_empty());
        }
        attrs.push(Attr { ns, local, value });
    }
    Ok(Element { name, attrs, lang, children: Vec::new() })
}

/// A reference `&name;` or `&#n;` as text. Only the five XML entities and character references pass: the reader has
/// no DTD, so another entity has no definition.
fn resolve_reference(reference: &quick_xml::events::BytesRef<'_>) -> Result<String, DavError> {
    if reference.is_char_ref() {
        let character = reference.resolve_char_ref().map_err(|_| invalid())?.ok_or_else(invalid)?;
        // `&#1;` is a well-formed reference to a character that XML 1.0 forbids.
        if !is_xml_char(character) {
            return Err(invalid());
        }
        return Ok(character.to_string());
    }
    match &**reference {
        "lt" => Ok("<".to_string()),
        "gt" => Ok(">".to_string()),
        "amp" => Ok("&".to_string()),
        "apos" => Ok("'".to_string()),
        "quot" => Ok("\"".to_string()),
        _ => Err(invalid()),
    }
}

/// The root element of a body, or an error. The depth is counted at each start tag.
fn parse(text: &str, max_depth: usize) -> Result<Element, DavError> {
    let mut reader = NsReader::from_str(text);
    let mut stack: Vec<Element> = Vec::new();
    let mut root: Option<Element> = None;
    loop {
        let (resolved, event) = reader.read_resolved_event().map_err(|_| invalid())?;
        // Owned at once: `resolved` borrows the reader, and the attributes need the reader's resolver.
        let element_ns = namespace(&resolved);
        match event {
            Event::Start(start) => {
                if stack.len() + 1 > max_depth {
                    return Err(refusal("dav_xml_too_deep"));
                }
                if stack.is_empty() && root.is_some() {
                    return Err(invalid());
                }
                let lang = stack.last().and_then(|parent| parent.lang.clone());
                stack.push(open_element(reader.resolver(), element_ns?, &start, lang.as_deref())?);
            }
            Event::Empty(start) => {
                if stack.len() + 1 > max_depth {
                    return Err(refusal("dav_xml_too_deep"));
                }
                let lang = stack.last().and_then(|parent| parent.lang.clone());
                let element = open_element(reader.resolver(), element_ns?, &start, lang.as_deref())?;
                match stack.last_mut() {
                    Some(parent) => parent.children.push(Node::Element(element)),
                    None if root.is_none() => root = Some(element),
                    None => return Err(invalid()),
                }
            }
            Event::End(_) => {
                let element = stack.pop().ok_or_else(invalid)?;
                match stack.last_mut() {
                    Some(parent) => parent.children.push(Node::Element(element)),
                    None => root = Some(element),
                }
            }
            Event::Text(part) => push_text(&mut stack, &part.xml10_content())?,
            Event::CData(part) => push_text(&mut stack, &part.xml10_content())?,
            Event::GeneralRef(reference) => push_text(&mut stack, &resolve_reference(&reference)?)?,
            Event::DocType(_) => return Err(invalid()),
            Event::Comment(_) | Event::PI(_) | Event::Decl(_) => {}
            Event::Eof => break,
        }
    }
    match (stack.is_empty(), root) {
        (true, Some(root)) => Ok(root),
        _ => Err(invalid()),
    }
}

/// Adds text to the open element. Text outside the root element must be white space.
fn push_text(stack: &mut [Element], text: &str) -> Result<(), DavError> {
    match stack.last_mut() {
        Some(parent) => {
            match parent.children.last_mut() {
                Some(Node::Text(last)) => last.push_str(text),
                _ => parent.children.push(Node::Text(text.to_string())),
            }
            Ok(())
        }
        None if text.trim().is_empty() => Ok(()),
        None => Err(invalid()),
    }
}

fn propfind(root: &Element) -> Result<RequestBody, DavError> {
    for child in root.elements().filter(|child| child.name.ns == NS_DAV) {
        let request = match child.name.local.as_str() {
            "allprop" => PropRequest::AllProp { include: root.child("include").map(Element::names).unwrap_or_default() },
            "propname" => PropRequest::PropName,
            "prop" => PropRequest::Prop(child.names()),
            _ => continue,
        };
        return Ok(RequestBody::Propfind(request));
    }
    Err(invalid())
}

fn proppatch(root: &Element) -> Result<RequestBody, DavError> {
    let mut ops = Vec::new();
    for child in root.elements().filter(|child| child.name.ns == NS_DAV) {
        let set = match child.name.local.as_str() {
            "set" => true,
            "remove" => false,
            _ => continue,
        };
        let prop = child.child("prop").ok_or_else(invalid)?;
        for property in prop.elements() {
            let name = property.name.clone();
            ops.push(if set { PatchOp::Set(name, property.value()) } else { PatchOp::Remove(name) });
        }
    }
    if ops.is_empty() {
        return Err(invalid());
    }
    Ok(RequestBody::Proppatch(ops))
}

fn lockinfo(root: &Element) -> Result<RequestBody, DavError> {
    let scope = root.child("lockscope").ok_or_else(invalid)?;
    let exclusive = match (scope.child("exclusive"), scope.child("shared")) {
        (Some(_), None) => true,
        (None, Some(_)) => false,
        _ => return Err(invalid()),
    };
    Ok(RequestBody::LockInfo { exclusive, owner: root.child("owner").map(Element::inner_xml) })
}

/// RFC 6578 makes `sync-token` and `prop` mandatory. The reader accepts a body without them on purpose: a missing token
/// is the same as an empty one (the first sync) and a missing `prop` asks for no property, so the client gets a valid
/// answer where a refusal would give it nothing. `sync-level` has no such meaning, so it stays mandatory.
fn sync_collection(root: &Element) -> Result<RequestBody, DavError> {
    let token = root.child("sync-token").map(Element::text).filter(|token| !token.is_empty());
    let level = root.child("sync-level").map(Element::text).ok_or_else(invalid)?;
    let limit = match root.child("limit") {
        Some(limit) => {
            let results = limit.child("nresults").ok_or_else(invalid)?;
            Some(results.text().parse::<usize>().map_err(|_| invalid())?)
        }
        None => None,
    };
    let props = root.child("prop").map(Element::names).unwrap_or_default();
    Ok(RequestBody::SyncCollection { token, level, limit, props })
}

fn mkcol(root: &Element) -> Result<RequestBody, DavError> {
    let mut resource_types = Vec::new();
    let mut set = Vec::new();
    for child in root.elements().filter(|child| child.name.ns == NS_DAV && child.name.local == "set") {
        let prop = child.child("prop").ok_or_else(invalid)?;
        for property in prop.elements() {
            if property.name.ns == NS_DAV && property.name.local == "resourcetype" {
                resource_types.extend(property.names());
            } else {
                set.push((property.name.clone(), property.value()));
            }
        }
    }
    Ok(RequestBody::Mkcol { resource_types, set })
}

/// Reads a request body; an empty body gives `None`. The reader counts the bytes before it parses and the depth at
/// each start tag. It refuses a DOCTYPE and each entity other than the five of XML. An unknown element inside a
/// known one is kept in a `prop` list and ignored elsewhere (RFC 4918 section 17).
///
/// # Errors
/// 400 `dav_xml_too_large`, `dav_xml_too_deep` or `dav_xml_invalid`.
pub fn read_body(bytes: &[u8], limits: XmlLimits) -> Result<Option<RequestBody>, DavError> {
    if bytes.len() > limits.max_bytes {
        return Err(refusal("dav_xml_too_large"));
    }
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(None);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| invalid())?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let root = parse_raw(text, limits)?;
    let body = if root.name.ns == NS_DAV {
        match root.name.local.as_str() {
            "propfind" => propfind(&root)?,
            "propertyupdate" => proppatch(&root)?,
            "lockinfo" => lockinfo(&root)?,
            "sync-collection" => sync_collection(&root)?,
            "mkcol" => mkcol(&root)?,
            _ => RequestBody::Other { root: root.name.clone(), raw: text.to_string() },
        }
    } else if root.name.ns == NS_CALDAV && root.name.local == "mkcalendar" {
        // A MKCALENDAR body (RFC 4791 section 5.3.1) is the `set` of an extended MKCOL of a calendar.
        let RequestBody::Mkcol { mut resource_types, set } = mkcol(&root)? else { return Err(invalid()) };
        resource_types.retain(|kind| *kind != PropName::dav("collection") && *kind != PropName::new(NS_CALDAV, "calendar"));
        resource_types.splice(0..0, [PropName::dav("collection"), PropName::new(NS_CALDAV, "calendar")]);
        RequestBody::Mkcol { resource_types, set }
    } else {
        RequestBody::Other { root: root.name.clone(), raw: text.to_string() }
    };
    Ok(Some(body))
}

/// The root element of the text of a body, with the limits of [`read_body`]: a reader of a later task parses the `raw`
/// of [`RequestBody::Other`] with it (plan dav-3, D16: `PropRequest::Prop` drops the child elements of a property).
///
/// # Errors
/// 400 `dav_xml_too_large`, `dav_xml_too_deep` or `dav_xml_invalid`.
pub(crate) fn parse_raw(text: &str, limits: XmlLimits) -> Result<Element, DavError> {
    if text.len() > limits.max_bytes {
        return Err(refusal("dav_xml_too_large"));
    }
    if !text.chars().all(is_xml_char) {
        return Err(invalid());
    }
    parse(text, limits.max_depth)
}

/// What a REPORT body asks for (`DAV:prop`, `DAV:allprop` or `DAV:propname` below its root), as a PROPFIND does; `None`
/// when it has none of them.
pub(crate) fn prop_request_of(root: &Element) -> Option<PropRequest> {
    match propfind(root) {
        Ok(RequestBody::Propfind(request)) => Some(request),
        _ => None,
    }
}
