//! The `If` header of RFC 4918 section 10.4: untagged lists, or tagged lists (each after a resource tag), each list a
//! row of conditions in parentheses; a condition is a state token in angle brackets or an entity tag in square brackets,
//! with `Not` before it to invert it.
//!
//! ```text
//! If = ( 1*No-tag-list | 1*Tagged-list )
//! No-tag-list = List
//! Tagged-list = Resource-Tag 1*List
//! List = "(" 1*Condition ")"
//! Condition = ["Not"] (State-token | "[" entity-tag "]")
//! ```

use crate::error::DavError;

/// What one condition tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Test {
    /// A state token (a lock token, or `DAV:no-lock`, which no lock has), with no angle brackets.
    Token(String),
    /// An entity tag as the header gives it, with its quotes and a `W/` of a weak tag.
    Etag(String),
}

/// One condition of a list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Condition {
    /// True for `Not`: the condition holds when the test fails.
    pub not: bool,
    /// The test.
    pub test: Test,
}

/// A parsed `If` header: each list with the resource tag that it follows (`None` for an untagged list, which is about
/// the resource of the request).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IfHeader {
    /// The lists in the order of the header.
    pub lists: Vec<(Option<String>, Vec<Condition>)>,
}

impl IfHeader {
    /// The state tokens that the header submits (RFC 4918 section 7.5): each token of a condition with no `Not`, in each
    /// list, also in a list that is about another resource.
    #[must_use]
    pub fn tokens(&self) -> Vec<&str> {
        self.lists
            .iter()
            .flat_map(|(_, conditions)| conditions.iter())
            .filter_map(|condition| match (&condition.test, condition.not) {
                (Test::Token(token), false) => Some(token.as_str()),
                _ => None,
            })
            .collect()
    }
}

/// 400 `dav_if_invalid`.
fn invalid() -> DavError {
    DavError::Status { status: 400, precondition: None, code: "dav_if_invalid" }
}

/// The reader of one header value.
struct Reader<'a> {
    rest: &'a str,
}

impl<'a> Reader<'a> {
    /// The rest after the white space (LWS of RFC 4918) at its start.
    fn skip_space(&mut self) {
        self.rest = self.rest.trim_start_matches([' ', '\t', '\r', '\n']);
    }

    fn peek(&mut self) -> Option<char> {
        self.skip_space();
        self.rest.chars().next()
    }

    /// The text up to `end` (not empty, and with no white space for a coded URL), after the open character.
    fn until(&mut self, end: char) -> Result<&'a str, DavError> {
        let close = self.rest.find(end).ok_or_else(invalid)?;
        let text = &self.rest[..close];
        self.rest = &self.rest[close + end.len_utf8()..];
        if text.is_empty() { Err(invalid()) } else { Ok(text) }
    }

    /// A coded URL `<...>`, with no white space in it.
    fn coded_url(&mut self) -> Result<&'a str, DavError> {
        self.rest = self.rest.strip_prefix('<').ok_or_else(invalid)?;
        let url = self.until('>')?;
        if url.chars().any(char::is_whitespace) {
            return Err(invalid());
        }
        Ok(url)
    }

    /// An entity tag `[W/]"<etagc>*"` (RFC 7232 section 2.3) and the `]` after it, after the `[`. A `]` inside the
    /// quotes is part of the tag.
    fn entity_tag(&mut self) -> Result<String, DavError> {
        self.skip_space();
        let weak = self.rest.starts_with("W/");
        let body = if weak { &self.rest[2..] } else { self.rest };
        let inner = body.strip_prefix('"').ok_or_else(invalid)?;
        let close = inner.find('"').ok_or_else(invalid)?;
        let tag = &self.rest[..self.rest.len() - inner.len() + close + 1];
        self.rest = &inner[close + 1..];
        self.skip_space();
        self.rest = self.rest.strip_prefix(']').ok_or_else(invalid)?;
        Ok(tag.to_string())
    }

    /// One list `( 1*Condition )`.
    fn list(&mut self) -> Result<Vec<Condition>, DavError> {
        self.skip_space();
        self.rest = self.rest.strip_prefix('(').ok_or_else(invalid)?;
        let mut conditions = Vec::new();
        loop {
            let not = match self.peek() {
                Some(')') => {
                    self.rest = &self.rest[1..];
                    break;
                }
                Some('n' | 'N') => {
                    let word = self.rest.get(..3).ok_or_else(invalid)?;
                    if !word.eq_ignore_ascii_case("not") {
                        return Err(invalid());
                    }
                    self.rest = &self.rest[3..];
                    // `Not` is a word: white space (LWS, also a line end) or a bracket follows it.
                    if !self.rest.starts_with([' ', '\t', '\r', '\n', '<', '[']) {
                        return Err(invalid());
                    }
                    true
                }
                Some(_) => false,
                None => return Err(invalid()),
            };
            let test = match self.peek() {
                Some('<') => Test::Token(self.coded_url()?.to_string()),
                Some('[') => {
                    self.rest = &self.rest[1..];
                    Test::Etag(self.entity_tag()?)
                }
                _ => return Err(invalid()),
            };
            conditions.push(Condition { not, test });
        }
        if conditions.is_empty() {
            return Err(invalid());
        }
        Ok(conditions)
    }
}

/// The parsed `If` header `text`.
///
/// # Errors
/// 400 `dav_if_invalid` for a header that does not follow the grammar: an empty header or list, a list with no close, a
/// tag with no list, a mix of tagged and untagged lists, or text after the last list.
pub fn parse_if(text: &str) -> Result<IfHeader, DavError> {
    let mut reader = Reader { rest: text };
    let mut lists = Vec::new();
    // `None` until the first item; then whether the header is tagged.
    let mut tagged: Option<bool> = None;
    let mut tag: Option<String> = None;
    while let Some(next) = reader.peek() {
        match next {
            '<' => {
                if tagged == Some(false) {
                    return Err(invalid());
                }
                tagged = Some(true);
                tag = Some(reader.coded_url()?.to_string());
                // A resource tag has one list or more.
                if reader.peek() != Some('(') {
                    return Err(invalid());
                }
            }
            '(' => {
                if tagged == Some(true) && tag.is_none() {
                    return Err(invalid());
                }
                tagged.get_or_insert(false);
                lists.push((tag.clone(), reader.list()?));
            }
            _ => return Err(invalid()),
        }
    }
    if lists.is_empty() {
        return Err(invalid());
    }
    Ok(IfHeader { lists })
}
