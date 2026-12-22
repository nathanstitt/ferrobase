//! `ferrobase dev trust` (spec 14 of 5e): the development CA goes into the TLS trust store of the host and of the
//! devices that the user names (`--udid`, `--serial`, or `--all-booted` for each booted iOS simulator and each running
//! Android emulator); with none of them only the host changes. `--remove` takes it out and deletes the CA directory. A
//! program starts with an argument list and never through a shell, and each argument that comes from a tool is checked
//! first.
use std::path::{Path, PathBuf};

use anyhow::Context;

use super::{
    ca::{DevCa, write_install_file},
    device::{
        DeviceResult, Output, Runner, failure, failure_message, is_device_id, note, parse_adb_devices, parse_simctl, printable, run_checked,
    },
};

/// The place of the CA file on an emulator, where the Settings app finds it.
const ON_EMULATOR: &str = "/sdcard/Download/ferrobase-dev-ca.pem";

/// The name of the host in a result.
const HOST: &str = "this computer";

/// The login keychain of the user whose home is `home` (macOS).
#[must_use]
pub fn login_keychain(home: &Path) -> PathBuf {
    home.join("Library").join("Keychains").join("login.keychain-db")
}

/// `text` as one word of a POSIX shell, for a command that the user copies.
fn shell_word(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// The result of the host: one program run, or (on a system with no command that does it) the commands to run.
fn host_result(id: &'static str, action: String, outcome: Result<String, String>) -> DeviceResult {
    let ok = outcome.is_ok();
    let message = match outcome {
        Ok(message) | Err(message) => message,
    };
    DeviceResult { platform: "host", id: id.to_string(), name: HOST.to_string(), action, ok, message: Some(message) }
}

/// The host: on macOS `security` with the login keychain and the TLS policy only; else the commands of the
/// distributions, printed (they need root).
fn host(remove: bool, macos: bool, login_keychain: &Path, pem: &str, runner: &dyn Runner) -> DeviceResult {
    if !macos {
        let file = shell_word(pem);
        let message = if remove {
            "run as root. Debian and Ubuntu: sudo rm -f /usr/local/share/ca-certificates/ferrobase-dev-ca.crt && sudo update-ca-certificates --fresh. \
             Fedora: sudo rm -f /etc/pki/ca-trust/source/anchors/ferrobase-dev-ca.pem && sudo update-ca-trust"
                .to_string()
        } else {
            format!(
                "run as root. Debian and Ubuntu: sudo cp {file} /usr/local/share/ca-certificates/ferrobase-dev-ca.crt && sudo update-ca-certificates. \
                 Fedora: sudo cp {file} /etc/pki/ca-trust/source/anchors/ferrobase-dev-ca.pem && sudo update-ca-trust"
            )
        };
        return host_result("linux", "print".to_string(), Ok(message));
    }
    let keychain = login_keychain.to_string_lossy();
    let args: Vec<&str> = if remove {
        vec!["remove-trusted-cert", pem]
    } else {
        // `-p ssl`: the CA is trusted for TLS only (CA review of Task 31, item 2).
        vec!["add-trusted-cert", "-r", "trustRoot", "-p", "ssl", "-k", &keychain, pem]
    };
    let action = format!("security {}", args.join(" "));
    let outcome = match runner.run("security", &args) {
        Ok(output) if output.status == 0 && remove => Ok("the CA is no longer trusted by this user".to_string()),
        Ok(output) if output.status == 0 => Ok("the CA is trusted for TLS by this user".to_string()),
        Ok(output) => Err(failure_message(&output)),
        Err(error) => Err(format!("security did not start: {error}")),
    };
    host_result("macos", action, outcome)
}

/// A device that gets no command: its id has characters that are not allowed.
fn skipped(platform: &'static str, id: &str, name: &str, action: String) -> DeviceResult {
    DeviceResult {
        platform,
        id: printable(id),
        name: printable(name),
        action,
        ok: true,
        message: Some("skipped: the id has characters that are not allowed".to_string()),
    }
}

/// The result of one command on one device.
fn device_result(
    platform: &'static str,
    id: String,
    name: String,
    action: String,
    ran: std::io::Result<Output>,
    done: Option<String>,
) -> DeviceResult {
    let (ok, message) = match ran {
        Ok(output) if output.status == 0 => (true, done),
        Ok(output) => (false, Some(failure_message(&output))),
        Err(error) => (false, Some(format!("the program did not start: {error}"))),
    };
    DeviceResult { platform, id, name, action, ok, message }
}

/// The simulators that change: each named UDID, and with `all_booted` each booted simulator that the list gives. With
/// neither, no program runs (not even the list). A named UDID is changed whether or not it is booted: `simctl` says so.
fn simulators(remove: bool, pem: &str, runner: &dyn Runner, named: &[String], all_booted: bool) -> Vec<DeviceResult> {
    let mut simulators: Vec<(String, String)> = Vec::new();
    for udid in named {
        if !simulators.iter().any(|(known, _)| known == udid) {
            simulators.push((udid.clone(), udid.clone()));
        }
    }
    if all_booted {
        let listed = match run_checked(runner, "ios", "xcrun", &["simctl", "list", "devices", "booted", "--json"]) {
            Ok(output) => output,
            Err(result) => return vec![result],
        };
        match parse_simctl(&listed.stdout) {
            Ok(booted) => {
                for (udid, name) in booted {
                    if !simulators.iter().any(|(known, _)| *known == udid) {
                        simulators.push((udid, name));
                    }
                }
            }
            Err(error) => {
                return vec![failure(
                    "ios",
                    "xcrun simctl list devices booted --json",
                    format!("the list of simulators is not JSON: {error}"),
                )];
            }
        }
    }
    let mut results = Vec::new();
    for (udid, name) in simulators {
        if !is_device_id(&udid) {
            results.push(skipped("ios", &udid, &name, "xcrun simctl keychain".to_string()));
            continue;
        }
        if remove {
            results.push(DeviceResult {
                platform: "ios",
                message: Some(format!("erase the simulator's trust with: xcrun simctl keychain {udid} reset")),
                id: udid,
                name: printable(&name),
                action: "skip".to_string(),
                ok: true,
            });
            continue;
        }
        let args = ["simctl", "keychain", &udid, "add-root-cert", pem];
        let action = format!("xcrun {}", args.join(" "));
        let ran = runner.run("xcrun", &args);
        results.push(device_result("ios", udid.clone(), printable(&name), action, ran, None));
    }
    results
}

/// The Android devices that change: each named serial, and with `all_booted` each running emulator (a serial
/// `emulator-<port>` of `adb devices` in the state `device`). The CA file goes to the Download folder, and the message
/// has the steps in the Settings app (a stock image installs a user CA only there). With neither, no program runs.
fn emulators(remove: bool, pem: &str, runner: &dyn Runner, named: &[String], all_booted: bool) -> Vec<DeviceResult> {
    let mut serials: Vec<String> = Vec::new();
    for serial in named {
        if !serials.contains(serial) {
            serials.push(serial.clone());
        }
    }
    if all_booted {
        let listed = match run_checked(runner, "android", "adb", &["devices"]) {
            Ok(output) => output,
            Err(result) => return vec![result],
        };
        for serial in parse_adb_devices(&listed.stdout).into_iter().filter(|serial| serial.starts_with("emulator-")) {
            if !serials.contains(&serial) {
                serials.push(serial);
            }
        }
    }
    let mut results = Vec::new();
    for serial in serials {
        if !is_device_id(&serial) {
            results.push(skipped("android", &serial, &serial, "adb".to_string()));
            continue;
        }
        let (args, done) = if remove {
            (
                vec!["-s", &serial, "shell", "rm", "-f", ON_EMULATOR],
                "the file is deleted; remove the CA in Settings > Security & privacy > More security settings > Encryption & credentials > \
                 Trusted credentials > User",
            )
        } else {
            (
                vec!["-s", &serial, "push", pem, ON_EMULATOR],
                "install it in Settings > Security & privacy > More security settings > Encryption & credentials > Install a certificate > \
                 CA certificate, and pick Download/ferrobase-dev-ca.pem",
            )
        };
        let action = format!("adb {}", args.join(" "));
        let ran = runner.run("adb", &args);
        results.push(device_result("android", serial.clone(), serial.clone(), action, ran, Some(done.to_string())));
    }
    results
}

/// What `ferrobase dev trust` is made from.
#[derive(Debug, Clone, Default)]
pub struct TrustArgs {
    /// Take the CA out, and delete the CA directory.
    pub remove: bool,
    /// Print one JSON object.
    pub json: bool,
    /// The UDIDs of the iOS simulators that change.
    pub udids: Vec<String>,
    /// The serials of the Android devices and emulators that change.
    pub serials: Vec<String>,
    /// Also each booted simulator and each running emulator (the opt-in of the ruling of Task 33).
    pub all_booted: bool,
}

/// Installs (or with `remove` takes out) the CA of `dir` on the host, and on the devices that `args` names (with
/// `all_booted`, also on each booted simulator and each running emulator). With none of them, only the host changes.
/// `macos` selects the host commands; on another system the host result has `ok: true`, the action `print`, and the
/// commands in `message`.
///
/// The order of the results: the host, the simulators, the emulators. `--remove` deletes the CA directory after the
/// steps, also when a step failed (the failure stays in the results, so the exit code is 1). A removal with no CA file
/// runs no program.
///
/// # Errors
///
/// The CA cannot be read or made, its path is not UTF-8, or (with `remove`) `dir` is a link or no directory.
pub fn trust(
    args: &TrustArgs,
    dir: &Path,
    macos: bool,
    login_keychain: &Path,
    runner: &dyn Runner,
    now: time::OffsetDateTime,
) -> anyhow::Result<Vec<DeviceResult>> {
    let mut fingerprint = None;
    // The programs get the checked bytes in a private file (Trust review, items 1 to 3), not the file `ca.pem`.
    let file = if args.remove {
        // An ended CA or one of an older form is removed too: `load` would refuse it, and the removal is its fix. A
        // `ca.pem` that is not the certificate of our CA, or a directory that others can open, is an error: no trust
        // store changes and nothing is deleted.
        let Some(pem) = DevCa::removable_pem(dir).context("the development CA")? else {
            DevCa::remove(dir).with_context(|| format!("the CA directory {}", dir.display()))?;
            return Ok(vec![note("host", "remove", format!("no development CA in {}: nothing to remove", dir.display()))]);
        };
        write_install_file(dir, &pem).context("the development CA")?
    } else {
        let ca = DevCa::load_or_create(dir, now).context("the development CA")?;
        fingerprint = Some(ca.fingerprint());
        ca.write_install_file(dir).context("the development CA")?
    };
    // Review 36, item 2: the copy is deleted when the install calls are done, on each path (also an error).
    let _install_file = InstallFile(file.clone());
    let pem = file.to_str().with_context(|| format!("the path {} is not UTF-8", file.display()))?;
    let mut host = host(args.remove, macos, login_keychain, pem, runner);
    // TLS review, item 1: a phone gets the CA over plain HTTP; the user compares this value on the phone.
    if let (Some(fingerprint), Some(message)) = (fingerprint, host.message.as_mut()) {
        message.push_str(&format!(
            ". The SHA-256 fingerprint of the CA is {fingerprint}: compare it on a phone before you trust the CA there"
        ));
    }
    let mut results = vec![host];
    results.extend(simulators(args.remove, pem, runner, &args.udids, args.all_booted));
    results.extend(emulators(args.remove, pem, runner, &args.serials, args.all_booted));
    if args.remove {
        let action = format!("delete {}", dir.display());
        match DevCa::remove(dir) {
            Ok(()) => results.push(note("host", &action, format!("the development CA in {} is deleted", dir.display()))),
            Err(error) => results.push(failure("host", &action, format!("the CA directory is not deleted: {error}"))),
        }
    }
    Ok(results)
}

/// The install file of the CA directory; deleted when dropped. A failed delete is only a log line: the next `trust`
/// writes the file again, and the CA loader removes a leftover one.
struct InstallFile(PathBuf);

impl Drop for InstallFile {
    fn drop(&mut self) {
        match std::fs::remove_file(&self.0) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                tracing::warn!(path = %self.0.display(), %error, "the copy of the CA for the installers is not deleted");
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{
        super::{
            ca::{DevCa, INSTALL_FILE},
            device::{
                exit_code,
                fake::{FakeRunner, call, failed, ok},
            },
        },
        *,
    };

    const ADB: &str = "List of devices attached\nemulator-5554\tdevice\nR58M123\tdevice\n\n";
    const SIMCTL: &str =
        r#"{"devices":{"com.apple.CoreSimulator.SimRuntime.iOS-26-0":[{"udid":"AAAA-1111","name":"iPhone 17","state":"Booted"}]}}"#;
    const KEYCHAIN: &str = "/Users/someone/Library/Keychains/login.keychain-db";
    const ON_EMULATOR: &str = "/sdcard/Download/ferrobase-dev-ca.pem";

    fn now() -> time::OffsetDateTime {
        time::OffsetDateTime::now_utc()
    }

    /// Each booted device, as the ruling of Task 33 makes it opt-in.
    fn install() -> TrustArgs {
        TrustArgs { all_booted: true, ..TrustArgs::default() }
    }

    fn remove() -> TrustArgs {
        TrustArgs { remove: true, all_booted: true, ..TrustArgs::default() }
    }

    #[test]
    fn with_no_device_named_no_device_program_runs() {
        let (_parent, dir) = ca_dir("dev-ca");
        let runner = FakeRunner::with(ADB, SIMCTL);
        for args in [TrustArgs::default(), TrustArgs { remove: true, ..TrustArgs::default() }] {
            let results = trust(&args, &dir, true, Path::new(KEYCHAIN), &runner, now()).unwrap();
            assert!(results.iter().all(|r| r.platform == "host"), "{results:?}");
        }
        assert!(runner.calls().iter().all(|c| c[0] == "security"), "{:?}", runner.calls());
    }

    /// Trust review, items 1 and 3: a `ca.pem` that is more than our certificate, or not our CA, reaches no program,
    /// and a directory that other users can open is refused.
    #[cfg(unix)]
    #[test]
    fn a_file_that_is_not_our_ca_reaches_no_program() {
        use std::os::unix::fs::PermissionsExt;
        let (_parent, dir) = ca_dir("dev-ca");
        let ca = DevCa::load_or_create(&dir, now()).unwrap();
        let runner = FakeRunner::with(ADB, SIMCTL);
        let padded = format!("{}-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n", ca.cert_pem());
        std::fs::write(dir.join("ca.pem"), padded).unwrap();
        for args in [install(), remove()] {
            assert!(trust(&args, &dir, true, Path::new(KEYCHAIN), &runner, now()).is_err());
        }
        std::fs::write(dir.join("ca.pem"), "not our CA").unwrap();
        assert!(trust(&remove(), &dir, true, Path::new(KEYCHAIN), &runner, now()).is_err());
        std::fs::write(dir.join("ca.pem"), ca.cert_pem()).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(trust(&remove(), &dir, true, Path::new(KEYCHAIN), &runner, now()).is_err());
        assert!(runner.calls().is_empty(), "{:?}", runner.calls());
        assert!(dir.join("ca.key").exists(), "a refused removal deleted the CA");
    }

    #[test]
    fn a_named_device_changes_and_no_list_is_read() {
        let (_parent, dir) = ca_dir("dev-ca");
        let runner = FakeRunner::with(ADB, SIMCTL);
        let named = TrustArgs { udids: vec!["BBBB-2222".into()], serials: vec!["R58M123".into()], ..TrustArgs::default() };
        let results = trust(&named, &dir, false, Path::new(KEYCHAIN), &runner, now()).unwrap();
        let pem = pem_of(&dir);
        assert_eq!(
            runner.calls(),
            [
                call(&["xcrun", "simctl", "keychain", "BBBB-2222", "add-root-cert", &pem]),
                call(&["adb", "-s", "R58M123", "push", &pem, ON_EMULATOR]),
            ]
        );
        assert_eq!(results.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["linux", "BBBB-2222", "R58M123"], "{results:?}");
    }

    #[test]
    fn a_named_device_that_all_booted_lists_again_changes_one_time() {
        let (_parent, dir) = ca_dir("dev-ca");
        let runner = FakeRunner::with(ADB, SIMCTL);
        let both =
            TrustArgs { udids: vec!["AAAA-1111".into()], serials: vec!["emulator-5554".into()], all_booted: true, ..TrustArgs::default() };
        trust(&both, &dir, false, Path::new(KEYCHAIN), &runner, now()).unwrap();
        let changes = runner.calls().iter().filter(|c| c.contains(&"add-root-cert".to_string()) || c.contains(&"push".to_string())).count();
        assert_eq!(changes, 2, "{:?}", runner.calls());
    }

    /// A temporary directory and the CA directory in it (not made yet).
    fn ca_dir(name: &str) -> (tempfile::TempDir, PathBuf) {
        let parent = ferrobase_testlog::private_tempdir();
        let dir = parent.path().join(name);
        (parent, dir)
    }

    fn pem_of(dir: &Path) -> String {
        dir.join(INSTALL_FILE).to_str().unwrap().to_string()
    }

    #[test]
    fn trust_makes_the_ca_and_installs_it_on_the_host_and_each_device() {
        let (_parent, dir) = ca_dir("dev-ca");
        let runner = FakeRunner::with(ADB, SIMCTL);
        let results = trust(&install(), &dir, true, Path::new(KEYCHAIN), &runner, now()).unwrap();
        let pem = pem_of(&dir);
        assert_eq!(
            runner.calls(),
            [
                call(&["security", "add-trusted-cert", "-r", "trustRoot", "-p", "ssl", "-k", KEYCHAIN, &pem]),
                call(&["xcrun", "simctl", "list", "devices", "booted", "--json"]),
                call(&["xcrun", "simctl", "keychain", "AAAA-1111", "add-root-cert", &pem]),
                call(&["adb", "devices"]),
                // The USB phone `R58M123` is no emulator: it gets nothing.
                call(&["adb", "-s", "emulator-5554", "push", &pem, ON_EMULATOR]),
            ]
        );
        let ca = DevCa::load(&dir, now()).unwrap().expect("the CA was not made");
        // TLS review, item 1: the output has the SHA-256 fingerprint of the CA, for the comparison on a phone.
        assert!(results[0].message.as_deref().unwrap_or_default().contains(&ca.fingerprint()), "{results:?}");
        assert_eq!(results.iter().map(|r| r.platform).collect::<Vec<_>>(), ["host", "ios", "android"], "{results:?}");
        assert!(results.iter().all(|r| r.ok), "{results:?}");
        assert_eq!((results[1].id.as_str(), results[2].id.as_str()), ("AAAA-1111", "emulator-5554"));
        let steps = results[2].message.as_deref().unwrap_or_default();
        assert!(steps.contains("Settings") && steps.contains("CA certificate"), "{steps}");
        assert_eq!(exit_code(&results), 0);
    }

    /// Review 36, item 2: the install file is deleted after the install calls, on each path.
    #[test]
    fn the_install_file_is_deleted_after_the_calls() {
        let (_parent, dir) = ca_dir("dev-ca");
        let runner = FakeRunner::with(ADB, SIMCTL);
        trust(&install(), &dir, true, Path::new(KEYCHAIN), &runner, now()).unwrap();
        assert!(!dir.join(INSTALL_FILE).exists(), "the install file stayed after an install");
        let failing = FakeRunner::new(|program, args| match (program, args) {
            ("security", _) => Ok(failed("refused")),
            ("adb", ["devices"]) => Ok(ok(ADB)),
            ("xcrun", ["simctl", "list", "devices", "booted", "--json"]) => Ok(ok(SIMCTL)),
            _ => Ok(ok("")),
        });
        let results = trust(&install(), &dir, true, Path::new(KEYCHAIN), &failing, now()).unwrap();
        assert!(results.iter().any(|r| !r.ok), "{results:?}");
        assert!(!dir.join(INSTALL_FILE).exists(), "the install file stayed after a failed install");
    }

    #[test]
    fn on_linux_the_host_commands_are_printed_and_not_run() {
        let (_parent, dir) = ca_dir("dev-ca");
        let runner = FakeRunner::with(ADB, SIMCTL);
        let results = trust(&install(), &dir, false, Path::new(KEYCHAIN), &runner, now()).unwrap();
        let programs: Vec<String> = runner.calls().into_iter().map(|c| c[0].clone()).collect();
        for program in ["security", "update-ca-certificates", "update-ca-trust", "trust", "sudo"] {
            assert!(!programs.iter().any(|p| p == program), "{program} ran: {programs:?}");
        }
        let host = &results[0];
        assert_eq!((host.platform, host.action.as_str(), host.ok), ("host", "print", true), "{host:?}");
        let message = host.message.as_deref().unwrap_or_default();
        // Debian and Ubuntu, and Fedora, with the file of the CA.
        assert!(message.contains("update-ca-certificates") && message.contains("/usr/local/share/ca-certificates/"), "{message}");
        assert!(message.contains("update-ca-trust") && message.contains("/etc/pki/ca-trust/source/anchors/"), "{message}");
        assert!(message.contains(&pem_of(&dir)), "{message}");
        let fingerprint = DevCa::load(&dir, now()).unwrap().unwrap().fingerprint();
        assert!(message.contains(&fingerprint), "{message}");
        // The removal prints the commands that take it out.
        let results = trust(&remove(), &dir, false, Path::new(KEYCHAIN), &runner, now()).unwrap();
        let message = results[0].message.as_deref().unwrap_or_default();
        assert!(message.contains("update-ca-certificates --fresh") && message.contains("update-ca-trust"), "{message}");
        assert_eq!(results[0].action, "print");
    }

    #[test]
    fn remove_takes_it_out_and_deletes_the_directory() {
        let (_parent, dir) = ca_dir("dev-ca");
        DevCa::load_or_create(&dir, now()).unwrap();
        let runner = FakeRunner::with(ADB, SIMCTL);
        let results = trust(&remove(), &dir, true, Path::new(KEYCHAIN), &runner, now()).unwrap();
        let pem = pem_of(&dir);
        assert_eq!(
            runner.calls(),
            [
                call(&["security", "remove-trusted-cert", &pem]),
                call(&["xcrun", "simctl", "list", "devices", "booted", "--json"]),
                call(&["adb", "devices"]),
                call(&["adb", "-s", "emulator-5554", "shell", "rm", "-f", ON_EMULATOR]),
            ]
        );
        let ios = results.iter().find(|r| r.platform == "ios").unwrap_or_else(|| panic!("{results:?}"));
        assert_eq!((ios.id.as_str(), ios.action.as_str(), ios.ok), ("AAAA-1111", "skip", true), "{ios:?}");
        assert_eq!(ios.message.as_deref(), Some("erase the simulator's trust with: xcrun simctl keychain AAAA-1111 reset"));
        assert!(!dir.exists(), "the CA directory is still there");
        assert_eq!(exit_code(&results), 0, "{results:?}");
    }

    #[test]
    fn remove_with_no_ca_is_exit_0_with_a_message() {
        let (_parent, dir) = ca_dir("dev-ca");
        let runner = FakeRunner::with(ADB, SIMCTL);
        let results = trust(&remove(), &dir, true, Path::new(KEYCHAIN), &runner, now()).unwrap();
        assert!(runner.calls().is_empty(), "{:?}", runner.calls());
        assert_eq!(results.len(), 1, "{results:?}");
        assert!(results[0].ok, "{results:?}");
        assert!(results[0].message.as_deref().is_some_and(|m| m.contains("no development CA")), "{results:?}");
        assert_eq!(exit_code(&results), 0);
        assert!(!dir.exists());
    }

    #[test]
    fn a_failed_host_step_is_exit_1_and_the_devices_still_run() {
        let answer = |program: &str, args: &[&str]| match (program, args) {
            ("security", _) => Ok(failed("SecTrustSettingsSetTrustSettings: The authorization was denied")),
            ("adb", ["devices"]) => Ok(ok(ADB)),
            ("xcrun", ["simctl", "list", ..]) => Ok(ok(SIMCTL)),
            _ => Ok(ok("")),
        };
        let (_parent, dir) = ca_dir("dev-ca");
        let runner = FakeRunner::new(answer);
        let results = trust(&install(), &dir, true, Path::new(KEYCHAIN), &runner, now()).unwrap();
        assert!(!results[0].ok, "{results:?}");
        assert!(results[0].message.as_deref().is_some_and(|m| m.contains("authorization was denied")), "{results:?}");
        let calls = runner.calls();
        assert!(calls.iter().any(|c| c.contains(&"add-root-cert".to_string())), "{calls:?}");
        assert!(calls.iter().any(|c| c.contains(&"push".to_string())), "{calls:?}");
        assert_eq!(exit_code(&results), 1);
        // `--remove` deletes the directory also when a step failed; the failure stays in the results.
        let runner = FakeRunner::new(answer);
        let results = trust(&remove(), &dir, true, Path::new(KEYCHAIN), &runner, now()).unwrap();
        assert!(!results[0].ok, "{results:?}");
        assert!(runner.calls().iter().any(|c| c.contains(&"rm".to_string())), "{:?}", runner.calls());
        assert_eq!(exit_code(&results), 1);
        assert!(!dir.exists(), "the CA directory is still there");
    }

    /// S17, the second half: a serial or a UDID with other characters gets no command.
    #[test]
    fn a_serial_with_shell_characters_is_skipped() {
        let adb = "List of devices attached\nemulator-5554;rm -rf ~\tdevice\nemulator-$(touch x)\tdevice\n";
        let simctl = r#"{"devices":{"r":[{"udid":"A B","name":"x","state":"Booted"},{"udid":"-x","name":"y","state":"Booted"}]}}"#;
        let (_parent, dir) = ca_dir("dev-ca");
        let runner = FakeRunner::with(adb, simctl);
        let results = trust(&install(), &dir, true, Path::new(KEYCHAIN), &runner, now()).unwrap();
        let calls = runner.calls();
        assert!(calls.iter().all(|c| !c.contains(&"push".to_string()) && !c.contains(&"add-root-cert".to_string())), "{calls:?}");
        let skipped: Vec<_> = results.iter().filter(|r| r.platform != "host").collect();
        assert_eq!(skipped.len(), 4, "{results:?}");
        assert!(skipped.iter().all(|r| r.message.as_deref().is_some_and(|m| m.starts_with("skipped"))), "{results:?}");
        // The text of a refused id is shown with its control characters escaped.
        assert!(skipped.iter().all(|r| r.id.chars().all(|c| c.is_ascii_graphic() || c == ' ')), "{results:?}");
    }

    #[test]
    fn the_ca_path_argument_is_the_file_of_the_directory() {
        let (_parent, dir) = ca_dir("my dev ca");
        let runner = FakeRunner::with(ADB, SIMCTL);
        trust(&install(), &dir, true, Path::new(KEYCHAIN), &runner, now()).unwrap();
        let pem = pem_of(&dir);
        let calls = runner.calls();
        assert_eq!(calls[0].last(), Some(&pem), "{calls:?}");
        for c in calls.iter().filter(|c| c.contains(&"add-root-cert".to_string()) || c.contains(&"push".to_string())) {
            assert!(c.contains(&pem), "the path is not one argument: {c:?}");
        }
        // Review 36, item 2: the file is only for the install calls.
        assert!(!Path::new(&pem).exists());
    }
}
