//! The field type `file` (part 1e-2, spec 6.1; plan rulings 1 to 6).
use ferrobase_data::{FieldType, PackageName, Schema};

/// A compiled schema of the given format with one collection `notes` and the field `f`.
fn compiled_of(version: u32, field: &str) -> String {
    format!(
        r#"{{"formatVersion": {version}, "collections": {{"notes": {{"fields": {{"f": {field}}}, "indexes": [],
        "rules": {{"read": {{}}, "create": null, "update": null, "delete": null}}}}}}}}"#
    )
}

/// The format that this server no longer reads.
fn compiled(field: &str) -> String {
    compiled_of(5, field)
}

/// The format that this server reads.
fn compiled_now(field: &str) -> String {
    compiled_of(7, field)
}

fn parse(field: &str) -> Result<Schema, String> {
    Schema::from_compiled(&PackageName::parse("demo").unwrap(), &compiled_now(field)).map_err(|error| error.to_string())
}

const NONE: &str = r#""public": false, "maxBytes": null, "types": [], "thumbs": []"#;

#[test]
fn f1_a_file_field_compiles_with_its_options() {
    let schema = parse(
        r#"{"type": "file", "required": false, "public": true, "maxBytes": 1000, "types": ["image/png", "image/*"], "thumbs": ["200x200", "800x0"]}"#,
    )
    .unwrap();
    let field = &schema.collections.values().next().unwrap().fields["f"];
    let FieldType::File(options) = &field.field_type else { panic!("not a file field: {:?}", field.field_type) };
    assert!(options.public);
    assert_eq!(options.max_bytes, Some(1000));
    assert_eq!(options.types, vec!["image/png".to_string(), "image/*".to_string()]);
    assert_eq!(options.thumbs, vec!["200x200".to_string(), "800x0".to_string()]);
    assert_eq!(field.field_type.name(), "file");
    assert!(options.allows_type("image/png") && options.allows_type("image/webp") && !options.allows_type("application/pdf"));
}

#[test]
fn f2_each_option_is_checked() {
    let file = |rest: &str| format!(r#"{{"type": "file", "required": false, {rest}}}"#);
    let refused = [
        (file(r#""maxBytes": null, "types": [], "thumbs": []"#), "needs \"public\""),
        (file(r#""public": false, "types": [], "thumbs": []"#), "needs \"maxBytes\""),
        (file(r#""public": false, "maxBytes": null, "thumbs": []"#), "needs \"types\""),
        (file(r#""public": false, "maxBytes": null, "types": []"#), "needs \"thumbs\""),
        (file(r#""public": false, "maxBytes": 0, "types": [], "thumbs": []"#), "maxBytes"),
        (file(r#""public": false, "maxBytes": 9007199254740992, "types": [], "thumbs": []"#), "maxBytes"),
        (file(r#""public": false, "maxBytes": 1.5, "types": [], "thumbs": []"#), "maxBytes"),
        (file(r#""public": false, "maxBytes": "10", "types": [], "thumbs": []"#), "maxBytes"),
        (file(r#""public": false, "maxBytes": null, "types": ["image"], "thumbs": []"#), "\"image\""),
        (file(r#""public": false, "maxBytes": null, "types": ["Image/PNG"], "thumbs": []"#), "\"Image/PNG\""),
        (file(r#""public": false, "maxBytes": null, "types": ["image/png", "image/png"], "thumbs": []"#), "more than once"),
        (file(r#""public": false, "maxBytes": null, "types": [], "thumbs": ["0x0"]"#), "\"0x0\""),
        (file(r#""public": false, "maxBytes": null, "types": [], "thumbs": ["4096x10"]"#), "2048"),
        (file(r#""public": false, "maxBytes": null, "types": [], "thumbs": ["01x10"]"#), "\"01x10\""),
        (file(r#""public": false, "maxBytes": null, "types": [], "thumbs": ["+1x10"]"#), "\"+1x10\""),
        (file(r#""public": false, "maxBytes": null, "types": [], "thumbs": ["1x1", "1x1"]"#), "more than once"),
        (file(r#""public": false, "maxBytes": null, "types": [], "thumbs": ["1x1", "2x2", "3x3", "4x4", "5x5"]"#), "at most 4"),
        (file(&format!(r#"{NONE}, "default": "01J00000000000000000000000""#)), "cannot have a default"),
        (r#"{"type": "text", "required": false, "public": true}"#.to_string(), "only for a field of type file"),
        (r#"{"type": "int", "required": false, "maxBytes": null}"#.to_string(), "only for a field of type text, json or file"),
        (r#"{"type": "text", "required": false, "types": []}"#.to_string(), "only for a field of type file"),
        (r#"{"type": "text", "required": false, "thumbs": []}"#.to_string(), "only for a field of type file"),
    ];
    for (field, wanted) in &refused {
        let error = parse(field).err().unwrap_or_else(|| panic!("accepted: {field}"));
        assert!(error.contains(wanted), "{field}: {error}");
    }
    parse(&file(NONE)).unwrap();
    parse(&file(r#""public": false, "maxBytes": 9007199254740991, "types": ["a/b", "x-y.z/*"], "thumbs": ["0x2048", "2048x0"]"#)).unwrap();
}

#[test]
fn f4_a_format_before_the_file_field_is_refused() {
    assert_eq!(ferrobase_data::schema::FORMAT_VERSION, 7);
    let old = compiled(&format!(r#"{{"type": "file", "required": false, {NONE}}}"#));
    let error = Schema::from_compiled(&PackageName::parse("demo").unwrap(), &old).err().unwrap().to_string();
    assert!(error.contains("formatVersion 5") && error.contains("reads formatVersion 7"), "{error}");
}

#[test]
fn f3_a_file_field_is_compared_as_a_relation_and_never_expanded() {
    let schema = parse(&format!(r#"{{"type": "file", "required": false, {NONE}}}"#)).unwrap();
    let collection = schema.collections.values().next().unwrap();
    let user = ferrobase_data::test_user("u1", "member");
    let equal: ferrobase_data::Expr = serde_json::from_str(r#"{"f": {"_eq": "01J00000000000000000000000"}}"#).unwrap();
    collection.check_filter(&equal, &user).unwrap();
    let ordered: ferrobase_data::Expr = serde_json::from_str(r#"{"f": {"_gt": "01J00000000000000000000000"}}"#).unwrap();
    assert!(collection.check_filter(&ordered, &user).is_err(), "an ordering of a file field is refused as for a relation");
    let name = schema.collections.keys().next().unwrap().clone();
    assert!(schema.expand_plan(&name, &["f".to_string()]).is_err(), "a file field cannot be expanded");
}
