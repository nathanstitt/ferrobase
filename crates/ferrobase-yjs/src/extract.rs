//! The text of one root of a document, for the full-text index (spec 10.1, 17).
//!
//! The extractor reads the root with the kind that it names, as a JavaScript client does (`getText`,
//! `getXmlFragment`, `getMap`). The first read fixes the kind of the root in the document; a root that the document
//! holds with another kind gives no text.

use ferrobase_data::Extractor;
use y_octo::{Doc, JwstCodecError, TextDeltaOp, TextInsert, Value};

use crate::doc::{DocError, YDoc};

/// The text of the root that `from` names: `text:<root>` the characters of the text (no embed); `xmlFragment:<root>`
/// the text nodes in order, with a newline after each element (a block) when the text before it does not end with one;
/// `map:<root>` each `Y.Text` value of the map, keys sorted, one line each. A missing root, or a root of another kind,
/// gives no text. The text has no newline at its end.
///
/// # Errors
/// [`DocError::Poisoned`] when the document is poisoned, also when the read panics (the document is then poisoned).
pub fn extract_text(doc: &YDoc, from: &Extractor) -> Result<String, DocError> {
    doc.run(DocError::Poisoned, |inner| match read(inner, from) {
        Ok(text) => Ok(text.trim_end_matches('\n').to_string()),
        Err(JwstCodecError::TypeCastError(_)) => Ok(String::new()),
        Err(_) => {
            doc.poison();
            Err(DocError::Poisoned)
        }
    })
}

fn read(doc: &Doc, from: &Extractor) -> Result<String, JwstCodecError> {
    let mut out = String::new();
    match from {
        Extractor::Text(root) => push_delta(&mut out, &doc.get_or_create_text(root)?.to_delta()),
        Extractor::XmlFragment(root) => {
            for child in doc.get_or_create_xml_fragment(root)?.iter() {
                push_xml(&mut out, &child);
            }
        }
        Extractor::Map(root) => {
            let mut cells: Vec<(String, Value)> = doc.get_or_create_map(root)?.iter().collect();
            cells.sort_by(|a, b| a.0.cmp(&b.0));
            for (_, value) in cells {
                if let Value::Text(text) = value {
                    push_delta(&mut out, &text.to_delta());
                    out.push('\n');
                }
            }
        }
    }
    Ok(out)
}

/// Appends the characters of a text delta (no embed, no format).
fn push_delta(out: &mut String, delta: &[TextDeltaOp]) {
    for op in delta {
        if let TextDeltaOp::Insert { insert: TextInsert::Text(text), .. } = op {
            out.push_str(text);
        }
    }
}

/// Appends the text of one node of an XML tree.
fn push_xml(out: &mut String, node: &Value) {
    match node {
        Value::XMLText(text) => push_delta(out, &text.to_delta()),
        Value::XMLElement(element) => {
            for child in element.iter() {
                push_xml(out, &child);
            }
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
        }
        _ => {}
    }
}
