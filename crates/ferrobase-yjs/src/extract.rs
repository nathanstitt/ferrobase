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
    // A missing root gives no text, and the read creates no root (M3). The read of a root that the document holds
    // still fixes its kind (y-octo has no read of a root that leaves its kind open).
    if !doc.keys().iter().any(|name| name == from.root()) {
        return Ok(out);
    }
    match from {
        Extractor::Text(root) => push_delta(&mut out, &doc.get_or_create_text(root)?.to_delta()),
        Extractor::XmlFragment(root) => push_xml(&mut out, doc.get_or_create_xml_fragment(root)?.iter().collect()),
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

/// One step of the walk of an XML tree: a node to read, or the end of an element.
enum Step {
    Node(Value),
    Close,
}

/// Appends the text of the XML nodes `nodes` and of each node below them, in document order. The walk keeps its own
/// stack on the heap, not the call stack: a client sets the depth of the tree (C1).
fn push_xml(out: &mut String, nodes: Vec<Value>) {
    let mut stack: Vec<Step> = nodes.into_iter().rev().map(Step::Node).collect();
    while let Some(step) = stack.pop() {
        match step {
            Step::Node(Value::XMLText(text)) => push_delta(out, &text.to_delta()),
            Step::Node(Value::XMLElement(element)) => {
                stack.push(Step::Close);
                let children: Vec<Value> = element.iter().collect();
                stack.extend(children.into_iter().rev().map(Step::Node));
            }
            Step::Node(_) => {}
            Step::Close => {
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push('\n');
                }
            }
        }
    }
}
