//! Facts B2 and B3 of docs/plans/2026-12-13-services-1e-files-facts.md.

#[test]
fn b2_what_infer_finds() {
    let cases: [(&str, &[u8]); 7] = [
        ("png", b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"),
        ("jpeg", b"\xff\xd8\xff\xe0\0\x10JFIF\0"),
        ("pdf", b"%PDF-1.7\n"),
        ("html", b"<!DOCTYPE html><html><body>x</body></html>"),
        ("svg", b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>"),
        ("xml svg", b"<?xml version=\"1.0\"?><svg xmlns=\"http://www.w3.org/2000/svg\"></svg>"),
        ("text", b"hello"),
    ];
    for (what, bytes) in cases {
        println!("B2 {what}: {:?}", infer::get(bytes).map(|kind| kind.mime_type()));
    }
    assert_eq!(infer::get(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR").map(|kind| kind.mime_type()), Some("image/png"));
}

#[test]
fn b3_percent_decoding() {
    let text = percent_encoding::percent_decode_str("a%20b%E2%82%AC").decode_utf8().unwrap();
    assert_eq!(text, "a b€");
    assert!(percent_encoding::percent_decode_str("%FF").decode_utf8().is_err());
}
