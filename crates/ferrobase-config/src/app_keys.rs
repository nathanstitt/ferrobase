//! The one list of the top keys of `"ferrobase"` in an app's `package.json`: the settings (`auth`, `http`, `seed`,
//! `operator`, `api`, `upgrades`),
//! the settings of the packages (`pkg`), the packages that come from a source (`packages`), the build's options
//! (`reactCompiler`, `nativeAppName`, `nativeFiles`), the bundle id of `dev` on iOS (`iosBundleId`), the packages
//! that the shell imports with `?optional` (`optionalPackages`), the shell route directories where the routes of
//! the packages mount (`packageRoutes`) and the client-only folders of the app (`clientOnly`). Each reader
//! names a variant, so a reader cannot read a key that the list does not have, and the start refuses each other key.
//! A new key is a new variant.

use serde_json::Value;

/// A top key of `"ferrobase"` in `package.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AppKey {
    /// `auth`: the settings of the sign-in.
    Auth,
    /// `http`: the settings of the HTTP server.
    Http,
    /// `seed`: the settings of the seed.
    Seed,
    /// `pkg`: the settings of the packages.
    Pkg,
    /// `packages`: the packages of the app that come from a source, and the section of the package deployment keys.
    Packages,
    /// `reactCompiler`: the build's React Compiler option.
    ReactCompiler,
    /// `nativeAppName`: the name of the native app.
    NativeAppName,
    /// `nativeFiles`: the native files of the build.
    NativeFiles,
    /// `iosBundleId`: the bundle id that `dev` starts on iOS.
    IosBundleId,
    /// `optionalPackages`: the npm name of each package that the shell imports with `?optional`, by package name.
    OptionalPackages,
    /// `packageRoutes`: the shell route directories below which the routes of the packages mount (`dir`) and their
    /// public routes (`publicDir`).
    PackageRoutes,
    /// `operator`: the groups of the operator functions of each role (`operator.permissions`).
    Operator,
    /// `api`: the settings of the API (`api.tokenStepUp`).
    Api,
    /// `upgrades`: the settings of the upgrades on a schedule.
    Upgrades,
    /// `clientOnly`: the folders of the app, relative to it, whose files server code may not import.
    ClientOnly,
}

/// `"ferrobase"` in `package.json` is not an object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotAnObject;

impl AppKey {
    /// Each key, in the order of the docs.
    pub const ALL: [AppKey; 15] = [
        AppKey::Auth,
        AppKey::Http,
        AppKey::Seed,
        AppKey::Pkg,
        AppKey::Packages,
        AppKey::ReactCompiler,
        AppKey::NativeAppName,
        AppKey::NativeFiles,
        AppKey::IosBundleId,
        AppKey::OptionalPackages,
        AppKey::PackageRoutes,
        AppKey::Operator,
        AppKey::Api,
        AppKey::Upgrades,
        AppKey::ClientOnly,
    ];

    /// The name of the key in `package.json`.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            AppKey::Auth => "auth",
            AppKey::Http => "http",
            AppKey::Seed => "seed",
            AppKey::Pkg => "pkg",
            AppKey::Packages => "packages",
            AppKey::ReactCompiler => "reactCompiler",
            AppKey::NativeAppName => "nativeAppName",
            AppKey::NativeFiles => "nativeFiles",
            AppKey::IosBundleId => "iosBundleId",
            AppKey::OptionalPackages => "optionalPackages",
            AppKey::PackageRoutes => "packageRoutes",
            AppKey::Operator => "operator",
            AppKey::Api => "api",
            AppKey::Upgrades => "upgrades",
            AppKey::ClientOnly => "clientOnly",
        }
    }

    /// The key of `name`, or `None` for a name that is not in the list.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|key| key.name() == name)
    }
}

/// The object `"ferrobase"` of `package_json`, or `None` when there is none.
fn section(package_json: &Value) -> Result<Option<&serde_json::Map<String, Value>>, NotAnObject> {
    match package_json.get("ferrobase") {
        None => Ok(None),
        Some(ferrobase) => ferrobase.as_object().map(Some).ok_or(NotAnObject),
    }
}

/// The value of `ferrobase.<key>` in `package_json`, or `None` when it is not there.
///
/// # Errors
///
/// [`NotAnObject`] when `ferrobase` is there and is not an object.
pub fn app_key(package_json: &Value, key: AppKey) -> Result<Option<&Value>, NotAnObject> {
    Ok(section(package_json)?.and_then(|keys| keys.get(key.name())))
}

/// The value of the dotted `key` below `ferrobase` in `package_json` (`seed.clock` is `ferrobase.seed.clock`), when its
/// first part is a key of the list and the value is there and is not null. A first part that is not in the list, or a
/// `ferrobase` that is not an object, gives `None`: the start refuses both.
#[must_use]
pub(crate) fn app_value<'a>(package_json: &'a Value, key: &str) -> Option<&'a Value> {
    let mut parts = key.split('.');
    let top = AppKey::from_name(parts.next()?)?;
    below(app_key(package_json, top).ok()??, parts)
}

/// The value of the dotted `key` below `ferrobase` in `package_json`, also below a top key that is not in the list.
/// Only for a refusal: the layers refuse a secret, a deployment value or a key of the shard in `package.json` wherever
/// it is, with a text that names the key. A read takes [`app_value`] or [`app_key`].
#[must_use]
pub(crate) fn value_to_refuse<'a>(package_json: &'a Value, key: &str) -> Option<&'a Value> {
    below(section(package_json).ok()??.get(key.split('.').next()?)?, key.split('.').skip(1))
}

/// The value at the `parts` below `at`, when it is there and is not null.
fn below<'a, 'p>(mut at: &'a Value, parts: impl Iterator<Item = &'p str>) -> Option<&'a Value> {
    for part in parts {
        at = at.get(part)?;
    }
    (!at.is_null()).then_some(at)
}

/// The first key of `ferrobase` in `package_json` that is not in [`AppKey::ALL`], or `None`.
///
/// # Errors
///
/// [`NotAnObject`] when `ferrobase` is there and is not an object.
pub fn unknown_app_key(package_json: &Value) -> Result<Option<&str>, NotAnObject> {
    Ok(section(package_json)?.and_then(|keys| keys.keys().map(String::as_str).find(|name| AppKey::from_name(name).is_none())))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use serde_json::json;

    use super::{AppKey, NotAnObject, app_key, app_value, unknown_app_key, value_to_refuse};

    #[test]
    fn each_name_gives_its_key() {
        for key in AppKey::ALL {
            assert_eq!(AppKey::from_name(key.name()), Some(key));
        }
        assert_eq!(AppKey::from_name("nope"), None);
    }

    #[test]
    fn the_names_are_unique() {
        let names: BTreeSet<&str> = AppKey::ALL.iter().map(|key| key.name()).collect();
        let expected: BTreeSet<&str> = [
            "auth",
            "http",
            "seed",
            "pkg",
            "packages",
            "reactCompiler",
            "nativeAppName",
            "nativeFiles",
            "iosBundleId",
            "optionalPackages",
            "packageRoutes",
            "operator",
            "api",
            "upgrades",
            "clientOnly",
        ]
        .into();
        assert_eq!(names, expected);
    }

    #[test]
    fn the_accessor_reads_only_an_object() {
        let package = json!({ "ferrobase": { "seed": { "clock": "today" }, "nope": 1 } });
        assert_eq!(app_key(&package, AppKey::Seed), Ok(Some(&json!({ "clock": "today" }))));
        assert_eq!(app_key(&package, AppKey::Pkg), Ok(None));
        assert_eq!(unknown_app_key(&package), Ok(Some("nope")));
        assert_eq!(app_key(&json!({}), AppKey::Auth), Ok(None));
        assert_eq!(unknown_app_key(&json!({ "ferrobase": { "auth": {} } })), Ok(None));
        assert_eq!(app_key(&json!({ "ferrobase": [] }), AppKey::Auth), Err(NotAnObject));
        assert_eq!(unknown_app_key(&json!({ "ferrobase": "x" })), Err(NotAnObject));
    }

    #[test]
    fn a_value_is_read_only_below_a_key_of_the_list_and_refused_below_any_key() {
        let package = json!({ "ferrobase": { "seed": { "clock": "today", "env": null }, "zzz": { "x": 1 } } });
        assert_eq!(app_value(&package, "seed.clock"), Some(&json!("today")));
        assert_eq!(app_value(&package, "seed.env"), None, "a null is not a value");
        assert_eq!(app_value(&package, "zzz.x"), None);
        assert_eq!(value_to_refuse(&package, "zzz.x"), Some(&json!(1)));
        assert_eq!(value_to_refuse(&package, "seed.clock"), Some(&json!("today")));
        assert_eq!(value_to_refuse(&package, "seed.env"), None);
        assert_eq!(app_value(&json!({ "ferrobase": 1 }), "seed.clock"), None);
        assert_eq!(value_to_refuse(&json!({ "ferrobase": 1 }), "seed.clock"), None);
    }
}
