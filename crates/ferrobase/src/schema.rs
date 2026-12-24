//! The schema of an app: each package's `schema.ts`, bundled, evaluated in the pure context and merged.
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    time::Instant,
};

use anyhow::Context;
use ferrobase_data::{AuditRegistration, AuditSet, PackageName, Peers, Schema};
use ferrobase_packages::rust::audit_registrations;

use crate::app::{Origin, Package, base_set};
use crate::core_package::ManagerRoles;

/// The merged and validated schema of the app in `app`: the core schema (`users`) first, then each package's `packages/<package>/schema.ts` in dependency order. A package with no
/// `schema.ts` has no collections. A relation or an `exists` can name a collection of a required peer.
///
/// The core rules have no manager roles here. This is the schema of the migration tools: the manager roles
/// change only rules, and a rule does not change a table. `serve` loads the app with the roles of its settings.
///
/// # Errors
///
/// An app directory or package directory that cannot be read or has a name that is not valid; a
/// `schema.ts` that does not build, throws, is not pure or gives a compiled schema that is not valid
/// (the error names the file relative to the app); or a merged schema that is not valid.
pub async fn load_schema(app: &Path) -> anyhow::Result<Schema> {
    let rust = crate::rust_packages::compiled_in()?;
    Ok(compiled_schemas(app, &base_set(app, &mut BTreeSet::new(), &rust).await?, &ManagerRoles::NONE).await?.0)
}

/// As `load_schema` with `manager_roles` in the core rules (`marker`) and in the audit set (`managers`), and also the
/// compiled schema (JSON text) of core, with the roles filled in, then of each package that has a `schema.ts` (as
/// `schema.ts` gives it), in the dependency order of `packages` (the schema version hashes the texts in this order).
pub(crate) async fn compiled_schemas(
    app: &Path,
    packages: &[Package],
    manager_roles: &ManagerRoles,
) -> anyhow::Result<(Schema, Vec<(PackageName, String)>)> {
    compiled_schemas_with_files(app, packages, &mut BTreeSet::new(), manager_roles).await
}

/// As `compiled_schemas`; `read` gets each file that the schema bundles read (canonical), also when a schema fails:
/// the dev session watches them, so that their fix loads the schemas again.
pub(crate) async fn compiled_schemas_with_files(
    app: &Path,
    packages: &[Package],
    read: &mut BTreeSet<PathBuf>,
    roles: &ManagerRoles,
) -> anyhow::Result<(Schema, Vec<(PackageName, String)>)> {
    let manager_roles = roles.marker();
    let extension = users_extension(app, read).await?;
    let invalid = match extension {
        Some(_) => format!("{} is not valid with the core schema", ferrobase_build::USERS_FILE),
        None => "the core schema compiled into ferrobase is not valid".to_string(),
    };
    let (core, user_fields) =
        crate::core_package::compiled_schema_with_users(manager_roles, extension.as_deref()).with_context(|| invalid.clone())?;
    let mut schema = Schema::from_compiled(&PackageName::builtin(), &core).with_context(|| invalid.clone())?;
    schema.set_app_user_fields(user_fields);
    let mut texts = vec![(PackageName::builtin(), core)];
    for package in packages {
        let (compiled, file) = match (package.local_dir(), package.rust()) {
            (Some(dir), _) => {
                if !dir.join("schema.ts").is_file() {
                    continue;
                }
                let file = match package.npm() {
                    Some(npm) => format!("node_modules/{}/schema.ts", npm.as_str()),
                    None => format!("packages/{}/schema.ts", package.name),
                };
                (evaluate(app, package, &file, read).await?, format!("the schema {file}"))
            }
            // The schema of a Rust package is compiled into the binary (ruling 4); the server fills its manager
            // marker as the core's (ruling 41 of plan mail-2).
            (None, Some(rust)) => match rust.decl().schema {
                Some(json) => {
                    let file = format!("the schema of the Rust package {}", package.name);
                    let filled = crate::core_package::fill_package_manager_roles(json, manager_roles)
                        .with_context(|| format!("{file} is not valid"))?;
                    (filled, file)
                }
                None => continue,
            },
            (None, None) => continue,
        };
        // Only the built-in text (with the extra fields of `users.ts`) has the marker filled with the manager roles; in a
        // package schema it would stay, and its rule would never match a manager.
        if crate::core_package::has_manager_roles_marker(&compiled) {
            anyhow::bail!(
                "{file} has the marker \"{}\", which is only for {}",
                crate::core_package::MANAGER_ROLES_MARKER,
                ferrobase_build::USERS_FILE
            );
        }
        let part = Schema::from_compiled_with_peers(&package.name, &compiled, &peers_of(package)?)
            .with_context(|| format!("{file} is not valid"))?;
        schema.merge(part).with_context(|| format!("{file} cannot be merged with the schemas before it"))?;
        texts.push((package.name.clone(), compiled));
    }
    schema.validate().context("the schema of the app is not valid")?;
    let registrations: Vec<AuditRegistration> =
        packages.iter().filter_map(|package| Some(audit_registrations(&package.name, package.rust()?.decl()))).flatten().collect();
    let audit = audit_set(&schema, &registrations, roles)?;
    schema.set_audit(audit);
    Ok((schema, texts))
}

/// The collections that the audit log records: each `AuditDecl` of the Rust packages, checked against the merged schema
/// `schema` (design of the audit log, section 3.3), with the roles of a manager of `roles`. `compile_rust` checked each
/// decl against the schema of its package alone; only the merged schema has the read rule of a built-in target of a
/// parent. The roles are start-time settings, so the set keeps them for the life of the server; each install of the JS
/// entries keeps them too (`AuditSet::declared`).
///
/// # Errors
/// `audit_registration` with the reason: the start stops.
fn audit_set(schema: &Schema, registrations: &[AuditRegistration], roles: &ManagerRoles) -> anyhow::Result<AuditSet> {
    Ok(AuditSet::checked(schema, registrations)?.with_managers(roles.managers().to_vec()))
}

/// The peers that the manifest of `package` names.
///
/// # Errors
/// A peer name that is not a package name: the manifest check refuses it before, so this is a guard.
pub(crate) fn peers_of(package: &Package) -> anyhow::Result<Peers> {
    let parse =
        |name: &str| PackageName::parse(name).with_context(|| format!("the peer \"{name}\" of {} is not a package name", package.name));
    Ok(Peers {
        required: package.manifest.required_peers().into_iter().map(parse).collect::<anyhow::Result<_>>()?,
        optional: package.manifest.optional_peers.iter().map(|name| parse(name)).collect::<anyhow::Result<_>>()?,
    })
}

/// Builds and evaluates one package's `schema.ts`; the result is the compiled schema's JSON text. `read` gets the
/// files that the bundle read, also when it fails.
async fn evaluate(app: &Path, package: &Package, file: &str, read: &mut BTreeSet<PathBuf>) -> anyhow::Result<String> {
    let outside = package.origin == Origin::Operator || package.npm().is_some();
    let bundle = match (outside, package.local_dir()) {
        // An operator package and an npm package are outside `packages/`: the schema builds from the package's own
        // directory, with the builder of the app (ruling 4 of plan 4c, fact B7 of plan 4g).
        (true, Some(dir)) => ferrobase_build::build_schema_bundle_at(&dir.join("schema.ts"), app).await?,
        _ => {
            let (bundle, files) = ferrobase_build::build_schema_bundle_with_files(app, package.name.as_str()).await;
            read.extend(files);
            bundle?
        }
    };
    let span = tracing::info_span!(
        "schema_evaluation",
        package = %package.name,
        duration_us = tracing::field::Empty,
        size = tracing::field::Empty
    );
    evaluate_bundle(bundle, span, file).await
}

/// The compiled extension of `users` that `<app>/users.ts` gives, or `None` when the app has no such file. `read` gets
/// the files that the bundle read, also when it fails.
async fn users_extension(app: &Path, read: &mut BTreeSet<PathBuf>) -> anyhow::Result<Option<String>> {
    let file = ferrobase_build::USERS_FILE;
    if !app.join(file).is_file() {
        return Ok(None);
    }
    let (bundle, files) = ferrobase_build::build_users_bundle_with_files(app).await;
    read.extend(files);
    let span = tracing::info_span!(
        "schema_evaluation",
        package = ferrobase_data::APP_PACKAGE,
        duration_us = tracing::field::Empty,
        size = tracing::field::Empty
    );
    evaluate_bundle(bundle?, span, file).await.map(Some)
}

/// Evaluates a schema bundle in the pure context; `file` names it in the error.
async fn evaluate_bundle(bundle: String, span: tracing::Span, file: &str) -> anyhow::Result<String> {
    // QuickJS blocks for up to the load limit; keep it off the async worker threads. The span lives on that thread,
    // so it closes when the evaluation ends: a build that a limit stopped drops its wait, not the evaluation.
    let result = ferrobase_log::spawn_blocking(move || {
        #[cfg(feature = "test-support")]
        crate::test_hooks::hold_schema_evaluation(&bundle);
        let started = Instant::now();
        let result = ferrobase_js::evaluate_pure(&bundle, ferrobase_js::LOAD_LIMIT);
        span.record("duration_us", u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX));
        if let Ok(json) = &result {
            span.record("size", json.len());
        }
        result
    })
    .await
    .context("the schema evaluation thread panicked")?;
    result.with_context(|| format!("the schema {file} failed to evaluate"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The built-in `users` (each signed-in user reads it) and `demo/notes`, read by its owner only.
    fn merged() -> Schema {
        let core = r#"{"formatVersion":6,"collections":{"users":{"fields":{"name":{"type":"text","required":false}},"indexes":[],"rules":{"read":{},"create":null,"update":null,"delete":null}}}}"#;
        let demo = r#"{"formatVersion":6,"collections":{"notes":{"fields":{
            "title":{"type":"text","required":false},
            "owner":{"type":"relation","target":"users","required":true,"onDelete":"cascade"}
        },"indexes":[],"rules":{"read":{"owner":{"_eq":{"_user":"id"}}},"create":null,"update":null,"delete":null}}}}"#;
        let mut schema = Schema::from_compiled(&PackageName::builtin(), core).unwrap();
        schema.merge(Schema::from_compiled(&PackageName::parse("demo").unwrap(), demo).unwrap()).unwrap();
        schema.validate().unwrap();
        schema
    }

    fn notes(parent: Option<&str>) -> AuditRegistration {
        AuditRegistration {
            package: PackageName::parse("demo").unwrap(),
            collection: "notes".into(),
            fields: vec!["title".into()],
            redact: Vec::new(),
            parent: parent.map(str::to_string),
            readers: ferrobase_data::AuditReaders::Rule,
        }
    }

    /// A2 (controller ruling R-P1): a parent into the built-in `users`, which each signed-in user reads, on a collection
    /// that only its owner reads, stops the start: `compile_rust` sees the package schema alone, so this check is the one
    /// that refuses it. The twin with no parent gives the set.
    #[test]
    fn a_rust_parent_into_a_wider_built_in_collection_stops_the_start() {
        let error = audit_set(&merged(), &[notes(Some("owner"))], &ManagerRoles::NONE).unwrap_err();
        assert_eq!(
            format!("{error:#}"),
            "audit_registration: the parent \"owner\" of demo/notes is wider than the record: each signed-in user reads users"
        );
        let set = audit_set(&merged(), &[notes(None)], &ManagerRoles::NONE).unwrap();
        assert_eq!(set.iter().map(|(name, _)| name.to_string()).collect::<Vec<_>>(), ["demo/notes"]);
    }

    /// A3 (audit-read Task 1): the set of the start has the roles of a manager of the settings (`managers`, not
    /// `marker`), and a Rust decl with `Managers` keeps its readers in the set.
    #[test]
    fn the_audit_set_of_the_start_has_the_manager_roles() {
        let roles = ManagerRoles::for_test(vec!["admin".into(), "ghost".into()], vec!["admin".into()]);
        let managed = AuditRegistration { readers: ferrobase_data::AuditReaders::Managers, ..notes(None) };
        let set = audit_set(&merged(), &[managed], &roles).unwrap();
        assert_eq!(set.managers(), ["admin".to_string()]);
        let notes = ferrobase_data::CollectionName::parse("demo/notes").unwrap();
        assert_eq!(set.get(&notes).map(|entry| entry.readers), Some(ferrobase_data::AuditReaders::Managers));
    }
}
