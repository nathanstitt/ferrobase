//! The reader of request bodies (spec 13.2, 20.1, 21).

use quick_xml::escape::escape;
use quick_xml::events::{BytesStart, Event};
use quick_xml::name::ResolveResult;
use quick_xml::reader::NsReader;

use crate::error::DavError;
use crate::xml::names::{NS_DAV, PropName};

/// The limits of the reader: the settings `maxXmlBytes` and `maxXmlDepth`.
#[derive(Debug, Clone, Copy)]
pub struct XmlLimits {
    /// The most bytes of a body.
    pub max_bytes: usize,
    /// The deepest element nesting.
    pub max_depth: usize,
}

/// The value of a property as XML text (the inner XML, namespaces made explicit).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XmlValue(pub String);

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

/// An element of the parsed body.
struct Element {
    name: PropName,
    /// The attributes with no namespace prefix (and `xml:`); a namespaced attribute is dropped.
    attrs: Vec<(String, String)>,
    children: Vec<Node>,
}

enum Node {
    Text(String),
    Element(Element),
}

impl Element {
    fn elements(&self) -> impl Iterator<Item = &Element> {
        self.children.iter().filter_map(|node| match node {
            Node::Element(element) => Some(element),
            Node::Text(_) => None,
        })
    }

    fn child(&self, local: &str) -> Option<&Element> {
        self.elements().find(|element| element.name.ns == NS_DAV && element.name.local == local)
    }

    /// The text of the element with no element inside, trimmed.
    fn text(&self) -> String {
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
}

fn write_nodes(out: &mut String, nodes: &[Node], parent_ns: Option<&str>) {
    for node in nodes {
        match node {
            Node::Text(text) => out.push_str(&escape(text.as_str())),
            Node::Element(element) => write_element(out, element, parent_ns),
        }
    }
}

fn write_element(out: &mut String, element: &Element, parent_ns: Option<&str>) {
    out.push('<');
    out.push_str(&element.name.local);
    if parent_ns != Some(element.name.ns.as_str()) {
        out.push_str(" xmlns=\"");
        out.push_str(&escape(element.name.ns.as_str()));
        out.push('"');
    }
    for (key, value) in &element.attrs {
        out.push(' ');
        out.push_str(key);
        out.push_str("=\"");
        out.push_str(&escape(value.as_str()));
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

fn open_element(resolved: &ResolveResult<'_>, start: &BytesStart<'_>) -> Result<Element, DavError> {
    let name = PropName { ns: namespace(resolved)?, local: start.local_name().as_ref().to_string() };
    let mut attrs = Vec::new();
    for attribute in start.attributes() {
        let attribute = attribute.map_err(|_| invalid())?;
        let key: &str = attribute.key.as_ref();
        if key == "xmlns" || key.starts_with("xmlns:") || (key.contains(':') && !key.starts_with("xml:")) {
            continue;
        }
        let value = attribute.normalized_value(quick_xml::XmlVersion::Implicit1_0).map_err(|_| invalid())?;
        attrs.push((key.to_string(), value.into_owned()));
    }
    Ok(Element { name, attrs, children: Vec::new() })
}

/// A reference `&name;` or `&#n;` as text. Only the five XML entities and character references pass: the reader has
/// no DTD, so another entity has no definition.
fn resolve_reference(reference: &quick_xml::events::BytesRef<'_>) -> Result<String, DavError> {
    if reference.is_char_ref() {
        let character = reference.resolve_char_ref().map_err(|_| invalid())?.ok_or_else(invalid)?;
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
        match event {
            Event::Start(start) => {
                if stack.len() + 1 > max_depth {
                    return Err(refusal("dav_xml_too_deep"));
                }
                if stack.is_empty() && root.is_some() {
                    return Err(invalid());
                }
                stack.push(open_element(&resolved, &start)?);
            }
            Event::Empty(start) => {
                if stack.len() + 1 > max_depth {
                    return Err(refusal("dav_xml_too_deep"));
                }
                let element = open_element(&resolved, &start)?;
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
            ops.push(if set { PatchOp::Set(name, XmlValue(property.inner_xml())) } else { PatchOp::Remove(name) });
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
                set.push((property.name.clone(), XmlValue(property.inner_xml())));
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
    let root = parse(text, limits.max_depth)?;
    let body = if root.name.ns == NS_DAV {
        match root.name.local.as_str() {
            "propfind" => propfind(&root)?,
            "propertyupdate" => proppatch(&root)?,
            "lockinfo" => lockinfo(&root)?,
            "sync-collection" => sync_collection(&root)?,
            "mkcol" => mkcol(&root)?,
            _ => RequestBody::Other { root: root.name.clone(), raw: text.to_string() },
        }
    } else {
        RequestBody::Other { root: root.name.clone(), raw: text.to_string() }
    };
    Ok(Some(body))
}
