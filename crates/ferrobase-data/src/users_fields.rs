//! The extra fields of `users` that an app declares in `<app>/users.ts`: the merge of the extension's compiled schema
//! into the compiled built-in schema, at the JSON level.
use std::collections::BTreeSet;

use serde_json::Value;

use crate::{CollectionName, FieldType, PackageName, Schema, SchemaError, schema::FORMAT_VERSION};

/// The file of the app that declares the extra fields; each refusal names it.
const FILE: &str = "users.ts";

/// The collection that the extension extends.
const USERS: &str = "users";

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
    let extra = extra_fields(core, extension)?;
    let mut merged: Value = serde_json::from_str(core).map_err(SchemaError::Parse)?;
    let Some(fields) = merged.pointer_mut("/collections/users/fields").and_then(Value::as_object_mut) else {
        return Err(SchemaError::Invalid {
            collection: USERS.into(),
            field: None,
            message: "the compiled built-in schema has no fields of users".into(),
        });
    };
    let mut names = BTreeSet::new();
    for (name, field) in extra {
        names.insert(name.clone());
        fields.insert(name, field);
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
fn extra_fields(core: &str, extension: &str) -> Result<Vec<(String, Value)>, SchemaError> {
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
    let core_value: Value = serde_json::from_str(core).map_err(SchemaError::Parse)?;
    let builtin: BTreeSet<&str> = core_value
        .pointer("/collections/users/fields")
        .and_then(Value::as_object)
        .map(|fields| fields.keys().map(String::as_str).collect())
        .unwrap_or_default();
    for (name, _) in &declared {
        let Some(field) = users.fields.get(name) else {
            return Err(refused(Some(name), "the field is not in the parsed extension"));
        };
        if name == "id" || builtin.contains(name.as_str()) {
            return Err(refused(Some(name), "the name is a built-in field of users; give the extra field another name"));
        }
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
        assert_eq!(
            value["collections"]["users"]["fields"]["level"],
            json!({"type": "int", "required": true, "default": 0, "read": {"id": {"_eq": {"_user": "id"}}}})
        );
        // The rest of the built-in text is as it was.
        assert_eq!(value["collections"]["users"]["rules"], json!({"read": {}, "create": null, "update": null, "delete": null}));
        assert_eq!(
            value["collections"]["users"]["fields"]["role"],
            serde_json::from_str::<Value>(&core()).unwrap()["collections"]["users"]["fields"]["role"]
        );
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
