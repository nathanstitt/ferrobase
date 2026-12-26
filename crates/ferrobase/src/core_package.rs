//! The core package: the collections that every app has (`users`, `user_groups`, `group_members`, `app_passwords` and
//! `audit` in this version) and their
//! migrations, compiled into the binary.
//!
//! The binary needs core's compiled schema with no JavaScript runtime at build time, so
//! `core/schema.compiled.json` is checked in beside `core/schema.ts`. A test evaluates `schema.ts`
//! and asserts that it equals the checked-in file. The core migrations are checked in and checked
//! against the generator step by step: each file after the first is what the generator writes from the
//! shape that the files before it make. A released file is history and is never written again.
use std::collections::BTreeSet;

use ferrobase_data::{PackageName, Schema, SchemaError};
use ferrobase_migrate::{MigrationFile, PackageMigrations};
use serde_json::Value;

/// The compiled core schema, as `core/schema.ts` gives it: with the marker of the manager roles, not filled in.
pub const COMPILED_SCHEMA: &str = include_str!("../core/schema.compiled.json");

/// The core migration files, by file name.
pub const MIGRATIONS: [(&str, &str); 10] = [
    ("0001_users.sql", include_str!("../core/migrations/0001_users.sql")),
    ("0002_role.sql", include_str!("../core/migrations/0002_role.sql")),
    ("0003_seq.sql", include_str!("../core/migrations/0003_seq.sql")),
    ("0004_users_auth.sql", include_str!("../core/migrations/0004_users_auth.sql")),
    ("0005_groups.sql", include_str!("../core/migrations/0005_groups.sql")),
    ("0006_app_passwords.sql", include_str!("../core/migrations/0006_app_passwords.sql")),
    ("0007_users_deleted.sql", include_str!("../core/migrations/0007_users_deleted.sql")),
    ("0008_audit.sql", include_str!("../core/migrations/0008_audit.sql")),
    ("0009_users_demo_package.sql", include_str!("../core/migrations/0009_users_demo_package.sql")),
    ("0010_users_role_id.sql", include_str!("../core/migrations/0010_users_role_id.sql")),
];

/// The marker of the manager roles in the compiled core schema (spec 1c, section 5.1). `core/schema.ts` writes
/// each private field's read rule of `users` with `inList(user.role, ['$managerRoles'])`; the server cannot run
/// the schema builder at start, so it puts the roles of `auth.managerRoles` in place of the marker. A role matches
/// `[a-z][a-z0-9_]*`, so the marker is never a role.
pub const MANAGER_ROLES_MARKER: &str = "$managerRoles";

/// The manager roles of the start-time auth settings, in the two forms that the loader of the app uses. The settings
/// are read at start only (`auth.roles` and `auth.managerRoles` are start-time keys), so a running server never changes
/// them.
///
/// The fields are private: outside the tests, a list of managers comes only from [`ManagerRoles::of`], so it is always
/// the `is_manager` definition of auth (R-D1), never a second definition.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ManagerRoles {
    /// `auth.managerRoles` as set: the loader puts them in place of the marker in the core rules (and in a Rust package
    /// schema), so the schema version changes with them.
    marker: Vec<String>,
    /// The roles of a manager, as `is_manager` of auth defines it (in `auth.managerRoles` and in `auth.roles`,
    /// [`ferrobase_auth::manage::manager_roles`]): the loader gives them to the audit set, for its `managers` readers.
    managers: Vec<String>,
}

impl ManagerRoles {
    /// No manager role: no rule matches a manager.
    pub const NONE: ManagerRoles = ManagerRoles { marker: Vec::new(), managers: Vec::new() };

    /// The manager roles of `settings`.
    #[must_use]
    pub fn of(settings: &ferrobase_auth::settings::AuthSettings) -> ManagerRoles {
        ManagerRoles { marker: settings.manager_roles.clone(), managers: ferrobase_auth::manage::manager_roles(settings) }
    }

    /// Two lists as given, for a unit test that must set a marker list apart from the managers list.
    #[cfg(test)]
    pub(crate) fn for_test(marker: Vec<String>, managers: Vec<String>) -> ManagerRoles {
        ManagerRoles { marker, managers }
    }

    /// `auth.managerRoles` as set, for the marker of the core rules.
    #[must_use]
    pub fn marker(&self) -> &[String] {
        &self.marker
    }

    /// The roles of a manager, as `is_manager` defines them, for the audit set.
    #[must_use]
    pub fn managers(&self) -> &[String] {
        &self.managers
    }
}

/// The compiled core schema with `manager_roles` in place of each marker: the text that the server validates and
/// that the schema version hashes.
///
/// # Errors
///
/// As [`fill_manager_roles`]; a test keeps the embedded schema right.
pub fn compiled_schema(manager_roles: &[String]) -> Result<String, SchemaError> {
    fill_manager_roles(COMPILED_SCHEMA, manager_roles)
}

/// As [`compiled_schema`], with the extra fields of `users` of `extension` (the compiled schema that the app's
/// `users.ts` gives) appended to `users` before the roles are filled in, and the names of those fields. With no
/// extension, the text of [`compiled_schema`] and no field.
///
/// # Errors
///
/// As [`compiled_schema`]; an extension that [`ferrobase_data::merge_user_fields`] refuses.
pub fn compiled_schema_with_users(manager_roles: &[String], extension: Option<&str>) -> Result<(String, BTreeSet<String>), SchemaError> {
    let Some(extension) = extension else {
        return Ok((compiled_schema(manager_roles)?, BTreeSet::new()));
    };
    let merged = ferrobase_data::merge_user_fields(COMPILED_SCHEMA, extension)?;
    // The built-in text has each marker in a correct place, so a wrong place is in `users.ts`.
    let filled = fill_manager_roles(&merged.compiled, manager_roles).map_err(|error| match error {
        SchemaError::Invalid { collection, field, message } => {
            SchemaError::Invalid { collection, field, message: format!("{}: {message}", ferrobase_build::USERS_FILE) }
        }
        other => other,
    })?;
    Ok((filled, merged.fields))
}

/// `text` (a compiled core schema) with each list `{"_user": {"role": {"_in": ["$managerRoles"]}}}` replaced by
/// `manager_roles`. An empty list makes that part of the rule false.
///
/// # Errors
///
/// Text that is not JSON; no marker at all; or a marker in another place (a default, a list of a field or of
/// `_user.id`, a list with other items, a key). Each of these stops the start.
pub fn fill_manager_roles(text: &str, manager_roles: &[String]) -> Result<String, SchemaError> {
    let (json, filled) = fill_strict(text, manager_roles, "users")?;
    if filled == 0 {
        return Err(SchemaError::Invalid {
            collection: "users".into(),
            field: None,
            message: format!("the compiled core schema has no marker \"{MANAGER_ROLES_MARKER}\" for the manager roles"),
        });
    }
    serde_json::to_string(&json).map_err(SchemaError::Parse)
}

/// `text` (a compiled package schema) with each `{"_user": {"role": {"_in": ["$managerRoles"]}}}` filled with
/// `manager_roles`, as [`fill_manager_roles`] fills the core schema (ruling 41 of plan mail-2). A text with no
/// marker is given back unchanged; a marker in another place is an error.
///
/// # Errors
///
/// Text that is not JSON, or a marker in another place than the one item of `_user.role._in`. Each stops the start.
pub fn fill_package_manager_roles(text: &str, manager_roles: &[String]) -> Result<String, SchemaError> {
    let (json, filled) = fill_strict(text, manager_roles, "(no collection)")?;
    if filled == 0 {
        // No marker: the text stays byte for byte as the package gives it, so its schema version does not change.
        return Ok(text.to_string());
    }
    serde_json::to_string(&json).map_err(SchemaError::Parse)
}

/// `text` parsed, with each marker in its place filled with `roles`, and the count of the lists filled.
/// `fallback` is the collection that an error names when the marker is out of a collection.
fn fill_strict(text: &str, roles: &[String], fallback: &str) -> Result<(Value, usize), SchemaError> {
    let mut json: Value = ferrobase_json::from_str(text).map_err(SchemaError::Parse)?;
    let filled = fill(&mut json, roles);
    if let Some(path) = marker_at(&json, &mut Vec::new()) {
        let message = format!(
            "the marker \"{MANAGER_ROLES_MARKER}\" is at {}; it is allowed only as the one item of {{\"_user\": {{\"role\": {{\"_in\": [..]}}}}}}",
            path.join(".")
        );
        let collection = path.iter().skip_while(|part| *part != "collections").nth(1).cloned().unwrap_or_else(|| fallback.into());
        let field = path.iter().skip_while(|part| *part != "fields").nth(1).cloned();
        return Err(SchemaError::Invalid { collection, field, message });
    }
    Ok((json, filled))
}

/// Replaces each list `_user.role._in` that is exactly `[marker]` by `roles`; the count of the lists replaced.
fn fill(json: &mut Value, roles: &[String]) -> usize {
    match json {
        Value::Object(entries) => {
            let mut count = 0;
            if let Some(Value::Array(list)) =
                entries.get_mut("_user").and_then(|user| user.get_mut("role")).and_then(|role| role.get_mut("_in"))
                && list.len() == 1
                && list[0] == Value::String(MANAGER_ROLES_MARKER.into())
            {
                *list = roles.iter().cloned().map(Value::String).collect();
                count += 1;
            }
            count + entries.values_mut().map(|value| fill(value, roles)).sum::<usize>()
        }
        Value::Array(items) => items.iter_mut().map(|item| fill(item, roles)).sum(),
        _ => 0,
    }
}

/// True when the compiled schema `text` holds the marker of the manager roles in a text or a key. Text that is not JSON
/// holds none here; its parser gives the error.
#[must_use]
pub fn has_manager_roles_marker(text: &str) -> bool {
    ferrobase_json::from_str::<Value>(text).is_ok_and(|json| marker_at(&json, &mut Vec::new()).is_some())
}

/// The path of the first text or key that holds the marker, or `None`.
fn marker_at(json: &Value, path: &mut Vec<String>) -> Option<Vec<String>> {
    match json {
        Value::String(text) if text.contains(MANAGER_ROLES_MARKER) => Some(path.clone()),
        Value::Object(entries) => entries.iter().find_map(|(key, value)| {
            path.push(key.clone());
            let found = if key.contains(MANAGER_ROLES_MARKER) { Some(path.clone()) } else { marker_at(value, path) };
            path.pop();
            found
        }),
        Value::Array(items) => items.iter().enumerate().find_map(|(index, item)| {
            path.push(index.to_string());
            let found = marker_at(item, path);
            path.pop();
            found
        }),
        _ => None,
    }
}

/// The core schema, with `manager_roles` (the setting `auth.managerRoles`) in the read rules of the private
/// fields of `users`.
///
/// # Errors
///
/// A marker that is missing or out of place, or a compiled schema that is not valid; a test keeps the embedded
/// one right.
pub fn schema(manager_roles: &[String]) -> Result<Schema, SchemaError> {
    Schema::from_compiled(&PackageName::builtin(), &compiled_schema(manager_roles)?)
}

/// As [`schema`], with the extra fields of `users` of `extension` (see [`compiled_schema_with_users`]); the schema knows
/// them as its [`Schema::app_user_fields`].
///
/// # Errors
///
/// As [`compiled_schema_with_users`], and a merged schema that is not valid.
pub fn schema_with_users(manager_roles: &[String], extension: Option<&str>) -> Result<Schema, SchemaError> {
    let (compiled, fields) = compiled_schema_with_users(manager_roles, extension)?;
    let mut schema = Schema::from_compiled(&PackageName::builtin(), &compiled)?;
    schema.set_app_user_fields(fields);
    Ok(schema)
}

/// The core migrations, for the runner.
#[must_use]
pub fn migrations() -> PackageMigrations {
    PackageMigrations {
        package: PackageName::builtin(),
        files: MIGRATIONS.iter().map(|(name, text)| MigrationFile::new(*name, *text)).collect(),
        private_tables: None,
    }
}

#[cfg(test)]
mod tests {
    //! The fill of the manager marker in a Rust package schema (ruling 58 of plan mail-2). Task 3 R5 is the proof on
    //! the mail schema from end to end.
    use super::*;

    /// A compiled package schema with `read` as the read rule of its one collection.
    fn package_schema(read: &str) -> String {
        format!(
            r#"{{"formatVersion":7,"collections":{{"notes":{{"fields":{{"label":{{"type":"text","required":false}}}},"indexes":[],"rules":{{"read":{read},"create":null,"update":null,"delete":null}}}}}}}}"#
        )
    }

    fn roles() -> Vec<String> {
        vec!["owner".into(), "admin".into()]
    }

    fn json(text: &str) -> Value {
        serde_json::from_str(text).expect("the text is JSON")
    }

    /// M1.
    #[test]
    fn a_package_marker_is_filled() {
        let text = package_schema(r#"{"_or":[{"label":{"_eq":"public"}},{"_user":{"role":{"_in":["$managerRoles"]}}}]}"#);
        let filled = fill_package_manager_roles(&text, &roles()).expect("the marker is in its place");
        let expected = package_schema(r#"{"_or":[{"label":{"_eq":"public"}},{"_user":{"role":{"_in":["owner","admin"]}}}]}"#);
        assert_eq!(json(&filled), json(&expected));
        assert!(!filled.contains(MANAGER_ROLES_MARKER), "{filled}");
    }

    /// M1 with no manager roles (the print of `migrate.rs` fills so): the marker becomes an empty list.
    #[test]
    fn a_package_marker_is_filled_with_no_roles() {
        let text = package_schema(r#"{"_or":[{"label":{"_eq":"public"}},{"_user":{"role":{"_in":["$managerRoles"]}}}]}"#);
        let filled = fill_package_manager_roles(&text, &[]).expect("the marker is in its place");
        let expected = package_schema(r#"{"_or":[{"label":{"_eq":"public"}},{"_user":{"role":{"_in":[]}}}]}"#);
        assert_eq!(json(&filled), json(&expected));
        assert!(filled.contains(r#""_in":[]"#), "{filled}");
        assert!(!filled.contains(MANAGER_ROLES_MARKER), "{filled}");
    }

    /// M2: the twin of M1 with no marker. The text comes back byte for byte.
    #[test]
    fn no_marker_is_no_change() {
        let text = package_schema(r#"{"_or":[{"label":{"_eq":"public"}},{"_user":{"role":{"_in":["owner"]}}}]}"#);
        let filled = fill_package_manager_roles(&text, &roles()).expect("a package schema with no marker is permitted");
        assert_eq!(filled, text);
    }

    /// M3.
    #[test]
    fn a_marker_elsewhere_is_refused() {
        let text = package_schema(r#"{"label":{"_eq":"$managerRoles"}}"#);
        let error = fill_package_manager_roles(&text, &roles()).expect_err("a marker as a literal of _eq is refused");
        let SchemaError::Invalid { collection, message, .. } = &error else { panic!("not Invalid: {error}") };
        assert_eq!(collection, "notes");
        assert!(message.contains("collections.notes.rules.read.label._eq"), "{message}");
        assert!(message.contains(MANAGER_ROLES_MARKER), "{message}");
    }
}
