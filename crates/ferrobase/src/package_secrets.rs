//! The secrets of the packages over the auth service (plan 4b, ruling 15): `pkg.<package>.<key>` is read at each call, so
//! a secret that changes is read at once.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Weak};

use ferrobase_auth::Auth;
use ferrobase_data::PackageName;
use ferrobase_js::{PackageSecretError, PackageSecrets};
use ferrobase_packages::rust::full_key;
use zeroize::Zeroizing;

use crate::app::App;

/// The secrets of the packages. It holds the service weakly: the pool holds this value, and the service must not live
/// as long as the pool.
pub(crate) struct AuthPackageSecrets {
    auth: Weak<Auth>,
    /// The short keys that each installed package declares.
    declared: BTreeMap<PackageName, BTreeSet<String>>,
}

impl AuthPackageSecrets {
    /// The secrets of the packages of `app`, read through `auth`.
    pub(crate) fn new(auth: &Arc<Auth>, app: &App) -> AuthPackageSecrets {
        let declared =
            app.packages.iter().map(|package| (package.name.clone(), package.manifest.secrets.keys().cloned().collect())).collect();
        AuthPackageSecrets { auth: Arc::downgrade(auth), declared }
    }
}

impl PackageSecrets for AuthPackageSecrets {
    fn get(&self, package: &PackageName, key: &str) -> Result<Option<Zeroizing<String>>, PackageSecretError> {
        if !self.declared.get(package).is_some_and(|keys| keys.contains(key)) {
            return Err(PackageSecretError::Unknown { package: package.as_str().to_string(), key: key.to_string() });
        }
        let Some(auth) = self.auth.upgrade() else {
            return Err(PackageSecretError::Unavailable("the auth service is closed".to_string()));
        };
        // The text of an auth error is dropped: only its code goes on. The store holds the master key, and a value must
        // not travel in a message.
        match auth.secrets().get(&auth, &full_key(package.as_str(), key)) {
            Ok(found) => Ok(found.map(|(value, _source)| value)),
            Err(error) => Err(PackageSecretError::Unavailable(error.code.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secrets(declared: &[(&str, &[&str])]) -> AuthPackageSecrets {
        let declared = declared
            .iter()
            .map(|(package, keys)| (PackageName::parse(package).unwrap(), keys.iter().map(|key| (*key).to_string()).collect()))
            .collect();
        AuthPackageSecrets { auth: Weak::new(), declared }
    }

    /// A key that the package does not declare is `Unknown`, whichever package declares it; a package that is not
    /// installed has no key. The check comes before the service is read.
    #[test]
    fn an_undeclared_key_is_unknown() {
        let secrets = secrets(&[("crm", &["apiKey"]), ("fbtest", &["token"])]);
        let crm = PackageName::parse("crm").unwrap();
        let none = PackageName::parse("nosuch").unwrap();
        for (package, key) in [(&crm, "token"), (&crm, "other"), (&none, "apiKey")] {
            let error = secrets.get(package, key).err();
            assert_eq!(error, Some(PackageSecretError::Unknown { package: package.as_str().to_string(), key: key.to_string() }), "{key}");
        }
    }

    /// A declared key with no service behind it is `Unavailable`, and the text holds no key of the store.
    #[test]
    fn a_gone_service_is_unavailable() {
        let secrets = secrets(&[("crm", &["apiKey"])]);
        let error = secrets.get(&PackageName::parse("crm").unwrap(), "apiKey").err();
        assert!(matches!(error, Some(PackageSecretError::Unavailable(_))), "{error:?}");
    }
}
