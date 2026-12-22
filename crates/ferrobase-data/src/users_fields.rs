//! The extra fields of `users` that an app declares in `<app>/users.ts`: the merge of the extension's compiled schema
//! into the compiled built-in schema, at the JSON level.
use std::collections::BTreeSet;

use serde_json::{Value, json};

use crate::{CollectionName, FieldType, PackageName, Schema, SchemaError, schema::FORMAT_VERSION};

/// The file of the app that declares the extra fields; each refusal names it.
const FILE: &str = "users.ts";

/// The collection that the extension extends.
const USERS: &str = "users";

/// The update rule of `users` when the app has an extension: the user of the row, or a manager (the compiled form of
/// `userOrManager`, the same text as the read rules of the private fields). The marker is filled with
/// `auth.managerRoles` after the merge, as in each read rule. Create and delete stay `null`: no client makes or removes
/// a user.
const UPDATE_RULE: &str = r#"{"_or":[{"id":{"_eq":{"_user":"id"}}},{"_user":{"role":{"_in":["$managerRoles"]}}}]}"#;

/// The compiled built-in schema with the extra fields of `users`, and the names of those fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergedUsers {
    /// The compiled built-in schema (JSON text): `users` has the built-in fields, then the extra fields in the order of
    /// `users.ts`.
    pub compiled: String,
    /// The names of the extra fields.
    pub fields: BTreeSet<String>,
}

/// Appends the fields of `extension` (the compiled schema that `users.ts` gives) to `users` of `core` (a compiled
/// built-in schema).
///
/// # Errors
///
/// `SchemaError::Parse` for a `core` that is not JSON of a compiled schema with `users`; else `SchemaError::Invalid` with
/// the collection `users`, the field where there is one, and a message that names `users.ts`.
pub fn merge_user_fields(core: &str, extension: &str) -> Result<MergedUsers, SchemaError> {
    let mut merged: Value = serde_json::from_str(core).map_err(SchemaError::Parse)?;
    let extra = extra_fields(&merged, extension)?;
    let update: Value = serde_json::from_str(UPDATE_RULE).map_err(SchemaError::Parse)?;
    let no_users = || SchemaError::Invalid {
        collection: USERS.into(),
        field: None,
        message: "the compiled built-in schema has no fields or no rules of users".into(),
    };
    let users = merged.pointer_mut("/collections/users").and_then(Value::as_object_mut).ok_or_else(no_users)?;
    let rules = users.get_mut("rules").and_then(Value::as_object_mut).ok_or_else(no_users)?;
    rules.insert("update".into(), update);
    let fields = users.get_mut("fields").and_then(Value::as_object_mut).ok_or_else(no_users)?;
    let mut names = BTreeSet::new();
    for (name, field) in extra {
        names.insert(name.clone());
        fields.insert(name, field);
    }
    // The update rule opens the row to its user and to a manager; each field that has no write rule of its own is then
    // closed to every client: each built-in field (also one that a later version adds) and each extra field with no
    // `write` (owner answer 9). An explicit null is no write rule too: the parser reads it as "each user who may write
    // the row". Each field is an object here: `Schema::from_compiled` in `extra_fields` refuses a field that is not.
    for field in fields.values_mut().filter_map(Value::as_object_mut) {
        if field.get("write").is_none_or(Value::is_null) {
            field.insert("write".into(), json!({ "_or": [] }));
        }
    }
    Ok(MergedUsers { compiled: serde_json::to_string(&merged).map_err(SchemaError::Parse)?, fields: names })
}

/// The refusal of `users.ts`: the collection `users`, the field where there is one, and a message that names the file.
fn refused(field: Option<&str>, message: impl std::fmt::Display) -> SchemaError {
    SchemaError::Invalid { collection: USERS.into(), field: field.map(str::to_string), message: format!("{FILE}: {message}") }
}

/// The text of an error and of each of its sources.
fn describe(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(inner) = source {
        text.push_str(&format!(": {inner}"));
        source = inner.source();
    }
    text
}

/// The fields of the extension, in the order of `users.ts`, after every check: the field parser of the server (as for a
/// package schema), then the rules of the extension (ruling 3 of the plan of app fields on users).
fn extra_fields(core: &Value, extension: &str) -> Result<Vec<(String, Value)>, SchemaError> {
    let value: Value =
        serde_json::from_str(extension).map_err(|error| refused(None, format!("the default export is not a compiled schema: {error}")))?;
    let version = value.get("formatVersion");
    if version.and_then(Value::as_u64) != Some(FORMAT_VERSION) {
        let found = version.map_or_else(|| "null".to_string(), ToString::to_string);
        return Err(refused(
            None,
            format!(
                "the compiled extension has formatVersion {found}; this server reads formatVersion {FORMAT_VERSION}: use a @ferrobase/client version that writes it"
            ),
        ));
    }
    let collections = value.get("collections").and_then(Value::as_object);
    if let Some(other) = collections.into_iter().flat_map(|map| map.keys()).find(|name| *name != USERS) {
        return Err(refused(None, format!("the extension has the collection \"{other}\"; users.ts extends only users")));
    }
    // The parser of a compiled schema refuses a field of an unknown type, a bad name, a bad rule and a key given twice.
    let schema = Schema::from_compiled(&PackageName::builtin(), extension).map_err(|error| match error {
        SchemaError::Invalid { field, message, .. } => refused(field.as_deref(), message),
        other => refused(None, describe(&other)),
    })?;
    let users = CollectionName::new(&PackageName::builtin(), USERS).ok().and_then(|name| schema.collections.get(&name).cloned());
    let Some(users) = users else {
        return Err(refused(None, "the extension has no collection users"));
    };
    let declared: Vec<(String, Value)> = value
        .pointer("/collections/users/fields")
        .and_then(Value::as_object)
        .map(|fields| fields.iter().map(|(name, field)| (name.clone(), field.clone())).collect())
        .unwrap_or_default();
    let Some((first, _)) = declared.first() else {
        return Err(refused(None, "extendUsers declares no field; remove users.ts or declare a field"));
    };
    if let Some(index) = users.indexes.first() {
        let field = index.fields.first().map_or(first.as_str(), String::as_str);
        return Err(refused(Some(field), "an extra field of users cannot be unique or have an index"));
    }
    if let Some(search) = &users.search {
        let field = search.fields.first().map_or(first.as_str(), String::as_str);
        return Err(refused(Some(field), "an extra field of users cannot be in a search index"));
    }
    let rules = &users.rules;
    if rules.read.is_some() || rules.create.is_some() || rules.update.is_some() || rules.delete.is_some() {
        return Err(refused(None, "the extension has a row rule; the row rules of users are Ferrobase's"));
    }
    let builtin: BTreeSet<&str> = core
        .pointer("/collections/users/fields")
        .and_then(Value::as_object)
        .map(|fields| fields.keys().map(String::as_str).collect())
        .unwrap_or_default();
    if let Some((name, _)) = declared.iter().find(|(name, _)| name == "id" || builtin.contains(name.as_str())) {
        return Err(refused(Some(name), "the name is a built-in field of users; give the extra field another name"));
    }
    // `declared` and `users` come from the same text, so the parsed fields with a declared name are the extra fields
    // (the parser adds `id`, which no declared name is after the check above).
    let parsed = users.fields.iter().filter(|(name, _)| declared.iter().any(|(declared, _)| declared == *name));
    for (name, field) in parsed {
        if matches!(field.field_type, FieldType::Relation { .. }) {
            return Err(refused(Some(name), "an extra field of users cannot be a relation"));
        }
        if field.required && field.default.is_none() {
            return Err(refused(
                Some(name),
                "a required extra field needs a default: Ferrobase makes users with no value for an extra field",
            ));
        }
        if field.read.is_none() {
            return Err(refused(
                Some(name),
                format!("the field has no read rule; each extra field of users needs one: fieldRules: {{ {name}: {{ read: ... }} }}"),
            ));
        }
    }
    Ok(declared)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use serde_json::{Value, json};

    use super::merge_user_fields;
    use crate::SchemaError;

    /// A built-in schema in the form of `core/schema.compiled.json`: `users` with a public and a private field.
    fn core() -> String {
        json!({
            "formatVersion": 6,
            "collections": {
                "users": {
                    "fields": {
                        "name": {"type": "text", "required": true, "default": ""},
                        "role": {
                            "type": "text",
                            "required": true,
                            "default": "member",
                            "read": {"_or": [{"id": {"_eq": {"_user": "id"}}}, {"_user": {"role": {"_in": ["$managerRoles"]}}}]}
                        }
                    },
                    "indexes": [],
                    "rules": {"read": {}, "create": null, "update": null, "delete": null}
                }
            }
        })
        .to_string()
    }

    /// An extension with these fields, as `extendUsers` compiles it.
    fn extension(fields: &Value) -> Value {
        json!({
            "formatVersion": 6,
            "collections": {
                "users": {"fields": fields, "indexes": [], "rules": {"read": null, "create": null, "update": null, "delete": null}}
            }
        })
    }

    fn nickname_and_level() -> Value {
        extension(&json!({
            "nickname": {"type": "text", "required": false, "read": {}},
            "level": {"type": "int", "required": true, "default": 0, "read": {"id": {"_eq": {"_user": "id"}}}}
        }))
    }

    #[test]
    fn an_extension_appends_its_fields_after_the_builtin_ones() {
        let merged = merge_user_fields(&core(), &nickname_and_level().to_string()).unwrap();
        let value: Value = serde_json::from_str(&merged.compiled).unwrap();
        let fields: Vec<&str> = value["collections"]["users"]["fields"].as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(fields, ["name", "role", "nickname", "level"]);
        assert_eq!(merged.fields, BTreeSet::from(["nickname".to_string(), "level".to_string()]));
        // The field as `users.ts` declares it, and the write rule that closes it (no `write` declared).
        assert_eq!(
            value["collections"]["users"]["fields"]["level"],
            json!({"type": "int", "required": true, "default": 0, "read": {"id": {"_eq": {"_user": "id"}}}, "write": {"_or": []}})
        );
        // The rest of the built-in text is as it was, but for the update rule and the write rules.
        let mut role = serde_json::from_str::<Value>(&core()).unwrap()["collections"]["users"]["fields"]["role"].clone();
        role["write"] = json!({"_or": []});
        assert_eq!(value["collections"]["users"]["fields"]["role"], role);
        assert_eq!(value["collections"]["users"]["rules"]["read"], json!({}));
    }

    #[test]
    fn the_merge_adds_the_update_rule_and_the_nobody_writes() {
        let mut fields = nickname_and_level();
        fields["collections"]["users"]["fields"]["nickname"]["write"] = json!({"id": {"_eq": {"_user": "id"}}});
        // An explicit null is no write rule, which the parser would read as "each user who may write the row".
        fields["collections"]["users"]["fields"]["level"]["write"] = Value::Null;
        let merged = merge_user_fields(&core(), &fields.to_string()).unwrap();
        let value: Value = serde_json::from_str(&merged.compiled).unwrap();
        let users = &value["collections"]["users"];
        assert_eq!(
            users["rules"],
            json!({
                "read": {},
                "create": null,
                "update": {"_or": [{"id": {"_eq": {"_user": "id"}}}, {"_user": {"role": {"_in": ["$managerRoles"]}}}]},
                "delete": null
            })
        );
        let nobody = json!({"_or": []});
        for name in ["name", "role", "level"] {
            assert_eq!(users["fields"][name]["write"], nobody, "{name}");
        }
        assert_eq!(users["fields"]["nickname"]["write"], json!({"id": {"_eq": {"_user": "id"}}}));
        let names: BTreeSet<&str> = users["fields"].as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(names, BTreeSet::from(["name", "role", "nickname", "level"]));
    }

    #[test]
    fn each_refusal_names_users_ts_and_the_field() {
        let read = json!({});
        let rules_of = |rules: Value| {
            let mut value = nickname_and_level();
            value["collections"]["users"]["rules"] = rules;
            value
        };
        let with_users = |key: &str, part: Value| {
            let mut value = nickname_and_level();
            value["collections"]["users"][key] = part;
            value
        };
        let cases: Vec<(&str, Value, Option<&str>)> = vec![
            ("no read rule", extension(&json!({"nickname": {"type": "text", "required": false}})), Some("nickname")),
            ("a built-in name", extension(&json!({"role": {"type": "text", "required": false, "read": read}})), Some("role")),
            ("the name id", extension(&json!({"id": {"type": "text", "required": true, "read": read}})), Some("id")),
            (
                "a relation",
                extension(
                    &json!({"friend": {"type": "relation", "target": "users", "onDelete": "setNull", "required": false, "read": read}}),
                ),
                Some("friend"),
            ),
            ("a unique index", with_users("indexes", json!([{"fields": ["nickname"], "unique": true}])), Some("nickname")),
            (
                "a search index",
                with_users("search", json!({"fields": ["nickname"], "analyzer": "words", "prefixIndex": true})),
                Some("nickname"),
            ),
            ("a rule that is not null", rules_of(json!({"read": {}, "create": null, "update": null, "delete": null})), None),
            (
                "a second collection",
                {
                    let mut value = nickname_and_level();
                    value["collections"]["notes"] = value["collections"]["users"].clone();
                    value
                },
                None,
            ),
            ("no field", extension(&json!({})), None),
            (
                "formatVersion 5",
                {
                    let mut value = nickname_and_level();
                    value["formatVersion"] = json!(5);
                    value
                },
                None,
            ),
            ("required with no default", extension(&json!({"level": {"type": "int", "required": true, "read": read}})), Some("level")),
        ];
        for (case, input, expected) in cases {
            match merge_user_fields(&core(), &input.to_string()) {
                Err(SchemaError::Invalid { collection, field, message }) => {
                    assert_eq!(collection, "users", "{case}");
                    assert_eq!(field.as_deref(), expected, "{case}: {message}");
                    assert!(message.contains("users.ts"), "{case}: {message}");
                }
                other => panic!("{case}: {other:?}"),
            }
        }
    }
}
