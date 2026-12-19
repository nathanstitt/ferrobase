//! The shared paths of `fbtest` and the call of one package's echo (plan dav-1c, rulings 14 and 15). The test package
//! stands for `dav`: it claims each label of `fbtest.labels` that starts with `/`, with the predicate of spec 10.3.

use std::collections::HashMap;
use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use ferrobase_data::PackageName;
use ferrobase_js::EntryOutcome;
use ferrobase_packages::rust_package::{PackageContext, PackagePool};
use ferrobase_packages::shared_path::{SharedPath, SharedPredicate};
use serde_json::{Value, json};

use crate::failure;

/// The paths of the package that the fallback does not answer: its routes and its declared top-level path.
const OWN_PATHS: [&str; 2] = ["/api/fbtest", "/.well-known/fbtest"];

/// `GET /api/fbtest/echo-of`, and the fallback that answers each claimed path (ruling 14): 200 with the path and the
/// method, or 404 for a path below one of [`OWN_PATHS`].
pub(crate) fn routes(cx: &Arc<PackageContext>) -> Router {
    Router::new().route("/api/fbtest/echo-of", get(echo_of)).fallback(claimed).with_state(cx.clone())
}

/// Each label of `fbtest.labels` that starts with `/`, in the order of the registry, with the predicate of spec 10.3.
pub(crate) fn claims(pool: &PackagePool) -> Vec<SharedPath> {
    let values = match pool.registry_data("fbtest.labels") {
        Ok(values) => values,
        Err(error) => {
            tracing::warn!(error = %error, "the labels of fbtest cannot be read; fbtest claims no path");
            return Vec::new();
        }
    };
    let predicate: SharedPredicate = Arc::new(dav_request);
    values
        .into_iter()
        .filter_map(|entry| entry.value.as_str().filter(|label| label.starts_with('/')).map(str::to_owned))
        .map(|path| SharedPath { path, predicate: predicate.clone() })
        .collect()
}

/// The predicate of spec 10.3: the method is not `GET` or `HEAD`, or the `Authorization` scheme is `Basic` (case-insensitive).
/// A browser that opens the page (a `GET` with no credentials) gets the web shell.
fn dav_request(method: &Method, headers: &HeaderMap) -> bool {
    if method != Method::GET && method != Method::HEAD {
        return true;
    }
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_ascii_whitespace().next())
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("basic"))
}

/// True when `path` is `own` or lies below it.
fn below(path: &str, own: &str) -> bool {
    path.strip_prefix(own).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

async fn claimed(method: Method, uri: Uri) -> Response {
    let path = uri.path();
    if OWN_PATHS.iter().any(|own| below(path, own)) {
        return failure(StatusCode::NOT_FOUND, "not_found", "the package has no route at this path");
    }
    Json(json!({ "claimed": path, "method": method.as_str() })).into_response()
}

async fn echo_of(State(cx): State<Arc<PackageContext>>, Query(query): Query<HashMap<String, String>>) -> Response {
    let (Some(package), Some(text)) = (query.get("package"), query.get("text")) else {
        return failure(StatusCode::BAD_REQUEST, "fbtest_query_missing", "the query needs a package and a text");
    };
    let Ok(package) = PackageName::parse(package) else {
        return failure(StatusCode::BAD_REQUEST, "fbtest_package_invalid", "the package is not a package name");
    };
    let Some(pool) = cx.pool() else {
        return failure(StatusCode::SERVICE_UNAVAILABLE, "fbtest_no_pool", "the server code is not ready");
    };
    match pool.call_registry_of("fbtest.echo", &package, &json!({ "text": text }), None).await {
        Ok(answers) => {
            let rows: Vec<Value> = answers
                .into_iter()
                .map(|answer| {
                    let value = match answer.outcome {
                        EntryOutcome::Answered(value) => value,
                        other => json!({ "error": other.code() }),
                    };
                    json!({ "package": answer.package.to_string(), "answer": value })
                })
                .collect();
            Json(rows).into_response()
        }
        Err(error) => failure(StatusCode::INTERNAL_SERVER_ERROR, error.code(), &error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_authorization(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::AUTHORIZATION, value.parse().unwrap());
        headers
    }

    /// The predicate of spec 10.3. The twins: a `GET` or a `HEAD` with no credentials or with a bearer goes to the web shell.
    #[test]
    fn the_predicate_admits_dav_requests_only() {
        let none = HeaderMap::new();
        for method in ["PROPFIND", "REPORT", "PUT", "DELETE", "OPTIONS"] {
            assert!(dav_request(&method.parse().unwrap(), &none), "{method}");
        }
        for value in ["Basic dTpw", "basic dTpw", "BASIC dTpw"] {
            assert!(dav_request(&Method::GET, &with_authorization(value)), "{value}");
            assert!(dav_request(&Method::HEAD, &with_authorization(value)), "{value}");
        }
        assert!(!dav_request(&Method::GET, &none));
        assert!(!dav_request(&Method::HEAD, &none));
        assert!(!dav_request(&Method::GET, &with_authorization("Bearer abc")));
        assert!(!dav_request(&Method::GET, &with_authorization("Basicx dTpw")));
    }

    #[test]
    fn own_paths_are_not_claimed_answers() {
        assert!(below("/api/fbtest", "/api/fbtest") && below("/api/fbtest/x", "/api/fbtest"));
        assert!(!below("/api/fbtestx", "/api/fbtest"));
    }
}
