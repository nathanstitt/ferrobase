//! The readers of a REPORT answer that the CalDAV report tests share (`dav_cal_query`, `dav_cal_multiget`).
use std::collections::{BTreeMap, BTreeSet};

use quick_xml::events::Event;

use super::DavAnswer;

fn shown(answer: &DavAnswer) -> String {
    format!("{} {}", answer.status, answer.xml())
}

/// The responses of a 207: each href with its `getetag` and its `calendar-data`, read by an XML reader (which changes a
/// CRLF of the text to LF, as each client's reader does).
pub fn responses(answer: &DavAnswer) -> BTreeMap<String, (Option<String>, Option<String>)> {
    responses_with_status(answer).into_iter().map(|(href, (_, etag, data))| (href, (etag, data))).collect()
}

/// [`responses`] with the status of each response: the `status` of the response, or of its first propstat.
pub fn responses_with_status(answer: &DavAnswer) -> BTreeMap<String, (String, Option<String>, Option<String>)> {
    assert_eq!(answer.status, 207, "{}", shown(answer));
    let xml = answer.xml();
    let mut reader = quick_xml::Reader::from_str(&xml);
    let mut out = BTreeMap::new();
    let mut current = Current::default();
    let mut open: Option<String> = None;
    loop {
        let event = reader.read_event().unwrap_or_else(|e| panic!("the answer is not XML: {e}\n{xml}"));
        match event {
            Event::Start(start) => {
                let name = start.local_name().as_ref().to_string();
                if ["href", "getetag", "calendar-data", "status"].contains(&name.as_str()) {
                    open = Some(name);
                }
            }
            Event::End(end) => {
                let name = end.local_name().as_ref().to_string();
                if name == "response" {
                    let done = std::mem::take(&mut current);
                    out.insert(done.href, (done.status.unwrap_or_default(), done.etag, done.data));
                }
                open = None;
            }
            Event::Text(text) => current.push(open.as_deref(), &text.xml10_content()),
            Event::GeneralRef(reference) => {
                let text = match reference.resolve_char_ref().unwrap_or_else(|e| panic!("a bad reference: {e}")) {
                    Some(character) => character.to_string(),
                    None => match &*reference {
                        "lt" => "<".to_string(),
                        "gt" => ">".to_string(),
                        "amp" => "&".to_string(),
                        "apos" => "'".to_string(),
                        "quot" => "\"".to_string(),
                        other => panic!("an unknown entity {other}"),
                    },
                };
                current.push(open.as_deref(), &text);
            }
            Event::Eof => break,
            _ => {}
        }
    }
    out
}

/// The parts of the response that the reader is in.
#[derive(Default)]
struct Current {
    href: String,
    status: Option<String>,
    etag: Option<String>,
    data: Option<String>,
}

impl Current {
    fn push(&mut self, open: Option<&str>, text: &str) {
        match open {
            Some("href") => self.href.push_str(text),
            Some("getetag") => self.etag.get_or_insert_with(String::new).push_str(text),
            Some("calendar-data") => self.data.get_or_insert_with(String::new).push_str(text),
            // The first status: of the response, or of its first propstat (one text event).
            Some("status") if self.status.is_none() => self.status = Some(text.to_string()),
            _ => {}
        }
    }
}

/// The raw XML of each `response` of a 207, in the order of the answer.
pub fn response_blocks(answer: &DavAnswer) -> Vec<String> {
    let xml = answer.xml();
    xml.split("<D:response>")
        .skip(1)
        .map(|rest| format!("<D:response>{}", rest.split_once("</D:response>").map_or(rest, |(inner, _)| inner)))
        .collect()
}

/// The content lines of a text, unfolded.
pub fn lines(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line)).filter(|line| !line.is_empty()) {
        match (line.strip_prefix(' '), out.last_mut()) {
            (Some(rest), Some(last)) => last.push_str(rest),
            _ => out.push(line.to_string()),
        }
    }
    out
}

/// The lines `DTSTART`, `RECURRENCE-ID` and `STATUS` of each VEVENT of a text, one string for each VEVENT.
pub fn instances(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut current: Option<Vec<String>> = None;
    for line in lines(text) {
        match line.as_str() {
            "BEGIN:VEVENT" => current = Some(Vec::new()),
            "END:VEVENT" => out.extend(current.take().map(|parts| parts.join(" "))),
            _ => {
                if let Some(parts) = current.as_mut()
                    && ["DTSTART", "RECURRENCE-ID", "STATUS"].iter().any(|name| line.starts_with(name))
                {
                    parts.push(line);
                }
            }
        }
    }
    out
}
