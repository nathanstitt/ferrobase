//! The registries of the core (docs/specs/2026-12-14-js-3c-registries-listeners-design.md, section 6).
//!
//! A registry is a named extension point that Rust declares with a [`RegistryDecl`]. Server code gives entries to it while
//! its entry module loads (`registries.provide`). This crate declares no registry: the embedder gives the [`Catalogue`]
//! in `PoolSettings::registries`, with the declarations of each Rust package of the server that it holds, so no package
//! name is in the core. A consumer reads the data entries (`Pool::registry_data`) or calls the function entries
//! (`Pool::call_registry`).
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use crate::Pool;

/// The longest registry name, in bytes.
pub const MAX_REGISTRY_NAME_BYTES: usize = 64;

/// The largest time limit of a function registry: the call limit of part 3a.
pub const MAX_REGISTRY_LIMIT: Duration = Duration::from_secs(10);

/// The longest JSON text of a data value: the limit of a job payload.
pub const MAX_REGISTRY_VALUE_BYTES: usize = ferrobase_data::MAX_JOB_PAYLOAD;

/// The longest JSON text of the result of a function entry.
pub const MAX_REGISTRY_RESULT_BYTES: usize = 1024 * 1024;

/// The form of the entries of a registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegistryForm {
    /// An entry is a JSON value, read one time at load. It is never called.
    Data,
    /// An entry is a function, which the core calls as a top-level call on a shared thread.
    Function,
}

/// How many entries a registry takes from one package.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cardinality {
    /// Any number of entries.
    Many,
    /// At most one entry; a second one refuses the bundle (`registry_conflict`).
    One,
}

/// Where a value fails the check of its registry, and why. `path` is `$` for the value, `$.name` for a member and
/// `$[2]` for an item. The texts can hold text of server code: a message escapes them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValueFault {
    /// The path of the part that fails.
    pub path: String,
    /// Why it fails.
    pub why: String,
}

impl ValueFault {
    /// A fault at `path`.
    pub fn new(path: impl Into<String>, why: impl Into<String>) -> ValueFault {
        ValueFault { path: path.into(), why: why.into() }
    }
}

/// The check of a value of a registry: a data value, or the result of a function entry.
pub type ValueCheck = fn(&Value) -> Result<(), ValueFault>;

/// One registry, as a part of the core or a Rust package of the server declares it.
#[derive(Debug, Clone, Copy)]
pub struct RegistryDecl {
    /// The name: [`registry_name_ok`]. It names what the registry is, never a package of an app.
    pub name: &'static str,
    /// Data or function.
    pub form: RegistryForm,
    /// Many entries, or one.
    pub cardinality: Cardinality,
    /// The check of a data value (`Data`) or of a result (`Function`).
    pub check: ValueCheck,
    /// The time limit of one call of a function entry, at most [`MAX_REGISTRY_LIMIT`]; zero for a data registry.
    pub limit: Duration,
    /// What a failed entry means to the consumer, for the docs.
    pub failure: &'static str,
}

/// Why a list of declarations is not a catalogue.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CatalogueError {
    /// The name does not match `[a-z][a-z0-9]*(\.[a-z][a-z0-9]*)*` or is longer than 64 bytes.
    #[error("the registry name `{0}` is not valid: use 1 to 64 bytes of `[a-z][a-z0-9]*(.[a-z][a-z0-9]*)*`")]
    Name(String),
    /// Two declarations have the same name.
    #[error("the registry `{0}` is declared two times")]
    Twice(String),
    /// A function registry has a limit of zero or above 10 s, or a data registry has a limit.
    #[error("the registry `{0}` has a limit out of its range: a function registry has 1 ns to 10 s, a data registry zero")]
    Limit(String),
}

/// The registries that a pool knows: the declarations that the embedder gives (`PoolSettings::registries`).
#[derive(Debug, Clone)]
pub struct Catalogue {
    decls: Arc<[RegistryDecl]>,
}

impl Default for Catalogue {
    fn default() -> Catalogue {
        Catalogue::empty()
    }
}

impl Catalogue {
    /// A catalogue with no registry: each `registries.provide` refuses the bundle (`unknown_registry`).
    #[must_use]
    pub fn empty() -> Catalogue {
        Catalogue { decls: Arc::from(Vec::new()) }
    }

    /// The catalogue of `decls`, in their order.
    ///
    /// # Errors
    ///
    /// The first declaration with a name that is not valid, a name that an earlier one has, or a limit out of its range.
    pub fn new(decls: &[RegistryDecl]) -> Result<Catalogue, CatalogueError> {
        for (at, decl) in decls.iter().enumerate() {
            if !registry_name_ok(decl.name) {
                return Err(CatalogueError::Name(decl.name.to_string()));
            }
            if decls[..at].iter().any(|other| other.name == decl.name) {
                return Err(CatalogueError::Twice(decl.name.to_string()));
            }
            let limit_ok = match decl.form {
                RegistryForm::Data => decl.limit.is_zero(),
                RegistryForm::Function => !decl.limit.is_zero() && decl.limit <= MAX_REGISTRY_LIMIT,
            };
            if !limit_ok {
                return Err(CatalogueError::Limit(decl.name.to_string()));
            }
        }
        Ok(Catalogue { decls: Arc::from(decls.to_vec()) })
    }

    /// The declaration of the registry `name`.
    #[must_use]
    pub fn find(&self, name: &str) -> Option<&RegistryDecl> {
        self.decls.iter().find(|decl| decl.name == name)
    }

    /// Each declaration, in the order of `new`.
    #[must_use]
    pub fn decls(&self) -> &[RegistryDecl] {
        &self.decls
    }
}

/// Why a consumer's request of a registry is refused: a fault of the consumer's code, not of the app (ruling 14).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RegistryError {
    /// The catalogue has no registry of the name.
    #[error("the catalogue has no registry `{0}`")]
    Unknown(String),
    /// A data registry was called, or a function registry was read as data.
    #[error("the registry `{0}` has the other form: read data with registry_data, call a function with call_registry")]
    Form(String),
}

impl RegistryError {
    /// The stable code: `unknown_registry` or `registry_form`.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            RegistryError::Unknown(_) => "unknown_registry",
            RegistryError::Form(_) => "registry_form",
        }
    }
}

impl Pool {
    /// The declaration of `name`.
    pub(crate) fn registry_decl(&self, name: &str) -> Result<RegistryDecl, RegistryError> {
        self.catalogue().find(name).copied().ok_or_else(|| RegistryError::Unknown(name.to_string()))
    }

    /// The values of the data entries of the registry `name` in the current generation, in registration order; an empty
    /// list when the bundle gives none. A consumer reads them again after each change of `Pool::swapped` (ruling 8).
    ///
    /// # Errors
    ///
    /// `RegistryError::Unknown` when the catalogue has no `name`; `RegistryError::Form` for a function registry.
    pub fn registry_data(&self, name: &str) -> Result<Vec<Value>, RegistryError> {
        if self.registry_decl(name)?.form != RegistryForm::Data {
            return Err(RegistryError::Form(name.to_string()));
        }
        let registrations = self.registrations();
        Ok(registrations
            .registries
            .get(name)
            .map(|entries| entries.iter().filter_map(|entry| entry.value.clone()).collect())
            .unwrap_or_default())
    }
}

/// True when `name` matches `[a-z][a-z0-9]*(\.[a-z][a-z0-9]*)*` and has at most [`MAX_REGISTRY_NAME_BYTES`].
#[must_use]
pub fn registry_name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_REGISTRY_NAME_BYTES
        && name.split('.').all(|part| {
            let mut characters = part.chars();
            matches!(characters.next(), Some('a'..='z')) && characters.all(|c| matches!(c, 'a'..='z' | '0'..='9'))
        })
}

/// The registries of the tests of this crate and of the binary (feature `test-support`). No product build has them.
#[cfg(feature = "test-support")]
pub mod test_registries {
    use std::time::Duration;

    use serde_json::Value;

    use super::{Cardinality, Catalogue, CatalogueError, RegistryDecl, RegistryForm, ValueFault};

    /// A function registry: the input is `{ name }`, the result exactly `{ greeting: <text of 1 to 256 bytes> }`.
    pub const GREETERS: RegistryDecl = RegistryDecl {
        name: "test.greeters",
        form: RegistryForm::Function,
        cardinality: Cardinality::Many,
        check: greeting,
        limit: Duration::from_secs(10),
        failure: "the consumer of a test leaves out the greeting of a failed entry",
    };

    /// A data registry: an array of 1 to 16 texts of 1 to 64 bytes.
    pub const LABELS: RegistryDecl = RegistryDecl {
        name: "test.labels",
        form: RegistryForm::Data,
        cardinality: Cardinality::Many,
        check: labels,
        limit: Duration::ZERO,
        failure: "a data entry is never called",
    };

    /// A data registry of one entry: a text of 1 to 64 bytes.
    pub const THEME: RegistryDecl = RegistryDecl {
        name: "test.theme",
        form: RegistryForm::Data,
        cardinality: Cardinality::One,
        check: theme,
        limit: Duration::ZERO,
        failure: "a data entry is never called",
    };

    /// The catalogue of the three test registries.
    ///
    /// # Errors
    ///
    /// None for these declarations; the type is the one of `Catalogue::new`.
    pub fn catalogue() -> Result<Catalogue, CatalogueError> {
        Catalogue::new(&[GREETERS, LABELS, THEME])
    }

    fn text_of(value: &Value, most: usize) -> bool {
        value.as_str().is_some_and(|text| !text.is_empty() && text.len() <= most)
    }

    fn greeting(value: &Value) -> Result<(), ValueFault> {
        let Some(object) = value.as_object() else {
            return Err(ValueFault::new("$", "is not an object"));
        };
        if let Some(key) = object.keys().find(|key| key.as_str() != "greeting") {
            return Err(ValueFault::new(format!("$.{key}"), "is not a member of a greeting"));
        }
        match object.get("greeting") {
            Some(text) if text_of(text, 256) => Ok(()),
            _ => Err(ValueFault::new("$.greeting", "is not a text of 1 to 256 bytes")),
        }
    }

    fn labels(value: &Value) -> Result<(), ValueFault> {
        let Some(items) = value.as_array().filter(|items| (1..=16).contains(&items.len())) else {
            return Err(ValueFault::new("$", "is not an array of 1 to 16 texts"));
        };
        match items.iter().position(|item| !text_of(item, 64)) {
            Some(at) => Err(ValueFault::new(format!("$[{at}]"), "is not a text of 1 to 64 bytes")),
            None => Ok(()),
        }
    }

    fn theme(value: &Value) -> Result<(), ValueFault> {
        if text_of(value, 64) { Ok(()) } else { Err(ValueFault::new("$", "is not a text of 1 to 64 bytes")) }
    }
}
