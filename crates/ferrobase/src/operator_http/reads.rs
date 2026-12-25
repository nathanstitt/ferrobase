//! The reads of packages, package operations, backups and MFA (plan G16 PR 2, ruling 19). No read needs a step-up, and
//! no answer holds a secret. Where a control op gives the data, the read calls the same op with the actor of the caller.
use std::collections::BTreeMap;

use axum::http::Uri;
use axum::response::Response;
use ferrobase_auth::settings::OrgSettings;
use ferrobase_auth::{Actor, Auth, AuthError};
use ferrobase_data::package_ops::OPS_PAGE_MAX;
use percent_encoding::percent_decode_str;
use serde_json::{Value, json};

use super::{OperatorCaller, OperatorService, auth_refusal, invalid, query_of, query_refusal, stopped};
use crate::data_http::errors::ApiError;
use crate::data_http::{DataApi, Refusal, json_answer, run_held};
use crate::routes_http::{busy, refuse};

/// The operations of a page with no `limit`.
const OPS_PAGE_DEFAULT: u32 = 50;
/// The most bytes of `before`.
const OP_ID_BYTES: usize = 64;
/// The most bytes of a package name in a path (the longest npm name).
const NAME_BYTES: usize = 214;

/// `GET operator/packages`: the live set with its grants, the build of the server code and the server version.
pub(crate) async fn packages(api: &DataApi, checked: OperatorCaller, request_id: &str) -> Result<Response, Refusal> {
    let OperatorCaller { auth, actor, place, .. } = checked;
    let _held = place;
    let listed = op(&auth, &actor, "package.list", json!({}), request_id).await?;
    let grants = grants_by_name(&auth, request_id).await?;
    let mut packages = Vec::new();
    for row in listed["packages"].as_array().into_iter().flatten() {
        // An operation removed the package after the list.
        let Some(shown) = row["name"].as_str().and_then(|name| grants.get(name)) else { continue };
        packages.push(json!({
            "name": row["name"],
            "version": row["version"],
            "origin": row["origin"],
            "kind": row["kind"],
            "source": row["source"],
            "grants": {"asked": shown["capabilities"], "granted": shown["grants"]},
            "state": row["state"],
        }));
    }
    let Some(backend) = api.backend() else { return Err(Box::new(busy())) };
    Ok(json_answer(&json!({
        "packages": packages,
        "build": backend.build,
        "server": {"version": env!("CARGO_PKG_VERSION")},
    })))
}

/// The answer of `package.grants` for each installed package, with one read of `_packages`.
async fn grants_by_name(auth: &Auth, request_id: &str) -> Result<BTreeMap<String, Value>, Refusal> {
    let database = auth.database().clone();
    let shown = ferrobase_log::spawn_blocking(move || {
        let rows = database.package_rows().map_err(|error| AuthError::storage(error.to_string()))?;
        rows.iter()
            .map(|row| {
                let shown = crate::grants_command::show(row).map_err(|error| AuthError::storage(format!("{error:#}")))?;
                Ok((row.name.clone(), shown))
            })
            .collect::<Result<BTreeMap<_, _>, AuthError>>()
    });
    shown.await.map_err(|error| stopped(&error, request_id))?.map_err(|error| auth_refusal(&error, request_id))
}

/// `GET operator/packages/ops?before&limit`: the package operations, newest first.
pub(crate) async fn package_ops(checked: OperatorCaller, uri: &Uri, request_id: &str) -> Result<Response, Refusal> {
    let [before, limit] = query_of(uri, ["before", "limit"])?;
    if before.as_ref().is_some_and(|before| before.len() > OP_ID_BYTES) {
        return Err(invalid("before is not an operation id"));
    }
    let limit = match limit {
        Some(text) => text.parse().ok().filter(|limit| (1..=OPS_PAGE_MAX).contains(limit)).ok_or_else(|| invalid("limit is 1 to 100"))?,
        None => OPS_PAGE_DEFAULT,
    };
    let OperatorCaller { auth, place, .. } = checked;
    let database = auth.database().clone();
    drop(auth);
    let (ops, next) = run_held(place, move || database.ops_page(before.as_deref(), limit))
        .await
        .map_err(|error| stopped(&error, request_id))?
        .map_err(|error| query_refusal(&error, request_id))?;
    Ok(json_answer(&json!({"ops": ops, "next": next})))
}

/// `GET operator/packages/{name}/grants`: the answer of the control op `package.grants`.
pub(crate) async fn package_grants(checked: OperatorCaller, uri: &Uri, request_id: &str) -> Result<Response, Refusal> {
    let name = uri
        .path()
        .strip_suffix("/grants")
        .and_then(|path| path.rsplit_once('/'))
        .and_then(|(_, name)| percent_decode_str(name).decode_utf8().ok())
        .filter(|name| name.len() <= NAME_BYTES)
        .ok_or_else(|| Box::new(ApiError::new(404, "package_not_installed", "no package of this name is installed").response()))?;
    let OperatorCaller { auth, actor, place, .. } = checked;
    let _held = place;
    let shown = op(&auth, &actor, "package.grants", json!({ "name": name }), request_id).await?;
    Ok(json_answer(&shown))
}

/// `GET operator/backups?from=target|pre-migration`: the sealed sets. `target` is the default.
pub(crate) async fn backups(service: &OperatorService, checked: OperatorCaller, uri: &Uri, request_id: &str) -> Result<Response, Refusal> {
    let [from] = query_of(uri, ["from"])?;
    let OperatorCaller { auth, actor, place, .. } = checked;
    let _held = place;
    let sets = match from.as_deref() {
        None | Some("target") => op(&auth, &actor, "backup.list", json!({}), request_id).await?,
        Some("pre-migration") => {
            let Some(data) = service.data.as_deref() else { return Err(unavailable()) };
            crate::backup_service::list_pre_migration(data).await.map_err(|error| auth_refusal(&error, request_id))?
        }
        Some(_) => return Err(invalid("from is target or pre-migration")),
    };
    Ok(json_answer(&sets))
}

/// `GET operator/mfa`: the org setting `requireMfa`.
pub(crate) async fn mfa(checked: OperatorCaller, request_id: &str) -> Result<Response, Refusal> {
    let OperatorCaller { auth, place, .. } = checked;
    let require = run_held(place, move || OrgSettings::require_mfa(auth.database()))
        .await
        .map_err(|error| stopped(&error, request_id))?
        .map_err(|error| auth_refusal(&error, request_id))?;
    Ok(json_answer(&json!({ "requireMfa": require })))
}

/// The answer of the extra op `name`. A server that does not have the op is `503 unavailable_here`.
async fn op(auth: &Auth, actor: &Actor, name: &str, args: Value, request_id: &str) -> Result<Value, Refusal> {
    let Some(extra) = auth.extra_ops().cloned().filter(|extra| extra.names().contains(&name)) else { return Err(unavailable()) };
    extra.run(actor, name, args).await.map_err(|error: AuthError| match error.code {
        "unknown_op" => unavailable(),
        _ => auth_refusal(&error, request_id),
    })
}

pub(super) fn unavailable() -> Refusal {
    Box::new(refuse(503, "unavailable_here", "this server does not give this read"))
}
