//! The network of the tests (feature `test-support` only, plan ruling 33): a file that the variable
//! `FERROBASE_TEST_MAILPROTO_NET` names holds the fake DNS table and the addresses of the test servers. A release build
//! has none of this code.
//!
//! The JSON of the file: `{"dns": <the table of FakeDns>, "connect": {"mx.example.test:25": "127.0.0.1:40025"}}`. Each
//! key is optional.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::Path;

use serde_json::Value;

use crate::dns::FakeDns;

/// The variable that names the file.
pub const ENV: &str = "FERROBASE_TEST_MAILPROTO_NET";

/// The network of the tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestNet {
    /// The table of [`FakeDns`].
    pub dns: Value,
    /// The address to connect to in place of each `host:port` of a delivery.
    pub connect: BTreeMap<String, SocketAddr>,
}

impl TestNet {
    /// The network of the file that `FERROBASE_TEST_MAILPROTO_NET` names; `None` when the variable is not set.
    ///
    /// # Errors
    /// `Some(Err)` names the file and the fault when it cannot be read or parsed.
    #[must_use]
    pub fn from_env() -> Option<Result<TestNet, String>> {
        let path = std::env::var_os(ENV)?;
        Some(read(Path::new(&path)))
    }
}

/// The network of the file at `path`. Each error names the file.
fn read(path: &Path) -> Result<TestNet, String> {
    let fault = |why: &str| format!("{ENV}: {}: {why}", path.display());
    let text = std::fs::read_to_string(path).map_err(|error| fault(&error.to_string()))?;
    let value: Value = serde_json::from_str(&text).map_err(|error| fault(&error.to_string()))?;
    let object = value.as_object().ok_or_else(|| fault("is not a JSON object"))?;
    if let Some(key) = object.keys().find(|key| !matches!(key.as_str(), "dns" | "connect")) {
        return Err(fault(&format!("has the key {key}, which is not dns or connect")));
    }
    let dns = object.get("dns").cloned().unwrap_or_else(|| Value::Object(serde_json::Map::new()));
    FakeDns::from_json(&dns).map_err(|why| fault(&format!("dns: {why}")))?;
    let mut connect = BTreeMap::new();
    if let Some(entries) = object.get("connect") {
        let entries = entries.as_object().ok_or_else(|| fault("connect is not a JSON object"))?;
        for (target, address) in entries {
            let address = address
                .as_str()
                .and_then(|text| text.parse::<SocketAddr>().ok())
                .ok_or_else(|| fault(&format!("connect.{target} is not an IP address with a port")))?;
            connect.insert(target.clone(), address);
        }
    }
    Ok(TestNet { dns, connect })
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use serde_json::json;

    use super::*;

    /// A file of `text` with mode 0600 in a directory with mode 0700.
    fn file_of(dir: &tempfile::TempDir, name: &str, text: &str) -> std::path::PathBuf {
        let path = dir.path().join(name);
        std::fs::write(&path, text).expect("the file");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("mode 0600");
        path
    }

    /// N4: a file with `dns` and `connect` parses; a bad file is an error that names the file. The variable of the test
    /// process is not read or set: the path is an argument of `read`.
    #[test]
    fn testnet_reads_its_file() {
        let dir = tempfile::tempdir().expect("a directory");
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).expect("mode 0700");
        let dns = json!({ "mx": { "example.test": [[10, "mx.example.test"]] } });
        let good = json!({ "dns": dns, "connect": { "mx.example.test:25": "127.0.0.1:2525" } });
        let net = read(&file_of(&dir, "good.json", &good.to_string())).expect("the good file");
        assert_eq!(net.dns, dns);
        assert!(!net.connect.is_empty(), "the file has a connect entry");
        let address: SocketAddr = "127.0.0.1:2525".parse().expect("an address");
        assert_eq!(net.connect, BTreeMap::from([("mx.example.test:25".to_string(), address)]));

        let bad = [
            ("text.json", "not json".to_string()),
            ("list.json", "[]".to_string()),
            ("key.json", json!({ "dns": {}, "other": {} }).to_string()),
            ("dns.json", json!({ "dns": { "srv": {} } }).to_string()),
            ("connect.json", json!({ "connect": { "mx.example.test:25": "not-an-address" } }).to_string()),
        ];
        for (name, text) in bad {
            let path = file_of(&dir, name, &text);
            let error = read(&path).expect_err(name);
            assert!(error.contains(&path.display().to_string()), "{name}: the error names the file: {error}");
        }
        let absent = dir.path().join("absent.json");
        let error = read(&absent).expect_err("an absent file");
        assert!(error.contains(&absent.display().to_string()), "the error names the file: {error}");
    }
}
