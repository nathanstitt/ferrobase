//! `ferrobase dev device` (spec 12 of 5e): the set-up of each running device, and then the command ends. For each
//! Android device in the state `device`, `adb reverse` gives the port to the device. For each booted iOS simulator,
//! `defaults write` gives the app the `RCT_jsLocation` of the server. A program starts with an argument list and never
//! through a shell, and each argument that comes from outside is checked first.
use std::{path::PathBuf, process::Stdio};

use ferrobase_build::Platform;
use serde::Serialize;

/// What a program wrote and how it ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Output {
    /// The exit code of the program (-1 when a signal ended it).
    pub status: i32,
    /// The text on stdout.
    pub stdout: String,
    /// The text on stderr.
    pub stderr: String,
}

/// How `dev device` and `dev trust` run a program: the name and the argument list. No shell.
pub trait Runner {
    /// Runs `program` with `args` and waits for its end.
    ///
    /// # Errors
    ///
    /// The program cannot start (for example [`std::io::ErrorKind::NotFound`] when it is not installed).
    fn run(&self, program: &str, args: &[&str]) -> std::io::Result<Output>;
}

/// The runner of the product (`std::process::Command`).
pub struct SystemRunner;

impl Runner for SystemRunner {
    fn run(&self, program: &str, args: &[&str]) -> std::io::Result<Output> {
        let output = std::process::Command::new(program).args(args).stdin(Stdio::null()).output()?;
        Ok(Output {
            status: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}

/// What `dev device` did for one device, or the reason that it did nothing (a result with an empty `id`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeviceResult {
    /// `android` or `ios`.
    pub platform: &'static str,
    /// The serial or the UDID. Empty for a note about a whole platform.
    pub id: String,
    /// The name of the device.
    pub name: String,
    /// What the command did, as text.
    pub action: String,
    /// False when the action failed.
    pub ok: bool,
    /// Why the action failed, or why nothing was done.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// What `ferrobase dev device` is made from.
#[derive(Debug, Clone)]
pub struct DeviceArgs {
    /// The app directory, for the key `ferrobase.iosBundleId` of its `package.json`.
    pub app: Option<PathBuf>,
    /// The port of the running dev server.
    pub port: u16,
    /// The platforms to work on; empty is both.
    pub platforms: Vec<Platform>,
    /// The bundle id of the iOS app; it wins over the `package.json` key.
    pub ios_bundle_id: Option<String>,
    /// Print one JSON object.
    pub json: bool,
}

/// The longest serial or UDID.
const DEVICE_ID_LIMIT: usize = 128;
/// The longest bundle id.
const BUNDLE_ID_LIMIT: usize = 255;

/// A serial or a UDID: 1 to 128 characters of `[A-Za-z0-9._:-]`, and the first is not `-`.
#[must_use]
pub fn is_device_id(text: &str) -> bool {
    (1..=DEVICE_ID_LIMIT).contains(&text.len())
        && !text.starts_with('-')
        && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-'))
}

/// A bundle id: 1 to 255 characters of `[A-Za-z0-9.-]` in at least two labels, each label with at least one character,
/// and the first is not `-`. `NSGlobalDomain` has no dot: it is the defaults domain of the whole system, and a bundle
/// id never is.
#[must_use]
pub fn is_bundle_id(text: &str) -> bool {
    (1..=BUNDLE_ID_LIMIT).contains(&text.len())
        && !text.starts_with('-')
        && text.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
        && text.contains('.')
        && text.split('.').all(|label| !label.is_empty())
}

/// The lines of `adb devices` output after its header: (serial, state). A line is the serial, a tab and the state.
#[must_use]
pub fn parse_adb_entries(stdout: &str) -> Vec<(String, String)> {
    stdout
        .lines()
        .skip_while(|line| !line.starts_with("List of devices"))
        .skip(1)
        .filter_map(|line| line.split_once('\t'))
        .map(|(serial, state)| (serial.to_string(), state.trim().to_string()))
        .collect()
}

/// The devices of `adb devices` output in the state `device`.
#[must_use]
pub fn parse_adb_devices(stdout: &str) -> Vec<String> {
    parse_adb_entries(stdout).into_iter().filter(|(_, state)| state == "device").map(|(serial, _)| serial).collect()
}

/// Why a device in another state than `device` is not set up, or nothing for another state.
fn unusable_state(state: &str) -> Option<&'static str> {
    match state {
        "unauthorized" => Some("unauthorized: accept the prompt on the phone"),
        "offline" => Some("offline: the device does not answer; connect it again"),
        _ => None,
    }
}

/// The booted simulators of `xcrun simctl list devices booted --json`: (udid, name).
///
/// # Errors
///
/// The text is not the JSON of `simctl`.
pub fn parse_simctl(stdout: &str) -> Result<Vec<(String, String)>, serde_json::Error> {
    #[derive(serde::Deserialize)]
    struct Simulator {
        udid: String,
        name: String,
        state: String,
    }
    #[derive(serde::Deserialize)]
    struct List {
        devices: std::collections::BTreeMap<String, Vec<Simulator>>,
    }
    let list: List = ferrobase_json::from_str(stdout)?;
    Ok(list.devices.into_values().flatten().filter(|simulator| simulator.state == "Booted").map(|s| (s.udid, s.name)).collect())
}

/// A note about a whole platform: nothing failed, and nothing was done.
pub(crate) fn note(platform: &'static str, action: &str, message: String) -> DeviceResult {
    DeviceResult { platform, id: String::new(), name: String::new(), action: action.to_string(), ok: true, message: Some(message) }
}

/// A failure of a whole platform.
pub(crate) fn failure(platform: &'static str, action: &str, message: String) -> DeviceResult {
    DeviceResult { ok: false, ..note(platform, action, message) }
}

/// The text of `value` with each character that is not printable ASCII escaped, so that a name from a tool cannot
/// write a control sequence to the terminal.
pub(crate) fn printable(value: &str) -> String {
    value.chars().flat_map(|c| if c.is_ascii_graphic() || c == ' ' { vec![c] } else { c.escape_default().collect() }).collect()
}

/// The last line of the message of a failed program: stderr, else stdout, else the code.
pub(crate) fn failure_message(output: &Output) -> String {
    let text = if output.stderr.trim().is_empty() { &output.stdout } else { &output.stderr };
    let text = text.trim();
    if text.is_empty() { format!("exit code {}", output.status) } else { printable(&text.chars().take(300).collect::<String>()) }
}

/// Runs `program` and gives its output, or the result for a program that is not installed or that failed.
pub(crate) fn run_checked(runner: &dyn Runner, platform: &'static str, program: &str, args: &[&str]) -> Result<Output, DeviceResult> {
    let action = format!("{program} {}", args.join(" "));
    match runner.run(program, args) {
        Ok(output) if output.status == 0 => Ok(output),
        Ok(output) => Err(failure(platform, &action, failure_message(&output))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Err(note(platform, &action, format!("{program} is not installed, so no {platform} device is set up")))
        }
        Err(error) => Err(failure(platform, &action, format!("{program} did not start: {error}"))),
    }
}

/// The devices of Android: `adb reverse` for each device in the state `device`.
fn android(args: &DeviceArgs, runner: &dyn Runner) -> Vec<DeviceResult> {
    let listed = match run_checked(runner, "android", "adb", &["devices"]) {
        Ok(output) => output,
        Err(result) => return vec![result],
    };
    let port = format!("tcp:{}", args.port);
    let mut results = Vec::new();
    for (serial, state) in parse_adb_entries(&listed.stdout) {
        let action = format!("adb reverse {port} {port}");
        if let Some(reason) = unusable_state(&state) {
            let shown = printable(&serial);
            results.push(DeviceResult {
                platform: "android",
                name: shown.clone(),
                id: shown,
                action,
                ok: true,
                message: Some(reason.to_string()),
            });
            continue;
        }
        if state != "device" {
            continue;
        }
        if !is_device_id(&serial) {
            let shown = printable(&serial);
            results.push(DeviceResult {
                platform: "android",
                name: shown.clone(),
                id: shown,
                action,
                ok: false,
                message: Some("the serial has characters that are not allowed".into()),
            });
            continue;
        }
        let outcome = match runner.run("adb", &["-s", &serial, "reverse", &port, &port]) {
            Ok(output) if output.status == 0 => None,
            Ok(output) => Some(failure_message(&output)),
            Err(error) => Some(format!("adb did not start: {error}")),
        };
        results.push(DeviceResult {
            platform: "android",
            name: serial.clone(),
            id: serial,
            action,
            ok: outcome.is_none(),
            message: outcome,
        });
    }
    results
}

/// The bundle id: the flag, else the key `ferrobase.iosBundleId` of the `package.json` of the app.
fn bundle_id(args: &DeviceArgs) -> Result<String, BundleIdError> {
    if let Some(flag) = &args.ios_bundle_id {
        return Ok(flag.clone());
    }
    let missing = || {
        BundleIdError::Missing(
            "no bundle id: pass --ios-bundle-id or set \"ferrobase.iosBundleId\" in the package.json of --app".to_string(),
        )
    };
    let Some(app) = &args.app else { return Err(missing()) };
    let text = std::fs::read_to_string(app.join("package.json")).map_err(|_| missing())?;
    let json: serde_json::Value = ferrobase_json::from_str(&text).map_err(|_| missing())?;
    let id = ferrobase_config::app_key(&json, ferrobase_config::AppKey::IosBundleId)
        .ok()
        .flatten()
        .and_then(serde_json::Value::as_str)
        .ok_or_else(missing)?;
    if is_bundle_id(id) {
        Ok(id.to_string())
    } else {
        Err(BundleIdError::Invalid("the key ferrobase.iosBundleId of package.json is not a bundle id".into()))
    }
}

/// Why there is no bundle id.
enum BundleIdError {
    /// The flag and the key are not set.
    Missing(String),
    /// The key is set and is not a bundle id.
    Invalid(String),
}

/// The booted simulators of iOS: `defaults write RCT_jsLocation` for each one.
fn ios(args: &DeviceArgs, runner: &dyn Runner) -> Vec<DeviceResult> {
    let bundle = match bundle_id(args) {
        Ok(bundle) => bundle,
        Err(BundleIdError::Missing(message)) => {
            return vec![note("ios", "defaults write RCT_jsLocation", format!("the simulators are skipped: {message}"))];
        }
        // A key that is set and wrong is a mistake of the user, not a missing setting: the exit code says so.
        Err(BundleIdError::Invalid(message)) => return vec![failure("ios", "defaults write RCT_jsLocation", message)],
    };
    let listed = match run_checked(runner, "ios", "xcrun", &["simctl", "list", "devices", "booted", "--json"]) {
        Ok(output) => output,
        Err(result) => return vec![result],
    };
    let simulators = match parse_simctl(&listed.stdout) {
        Ok(simulators) => simulators,
        Err(error) => {
            return vec![failure("ios", "xcrun simctl list devices booted --json", format!("the list of simulators is not JSON: {error}"))];
        }
    };
    let location = format!("localhost:{}", args.port);
    let action = format!("defaults write {bundle} RCT_jsLocation {location}");
    let mut results = Vec::new();
    for (udid, name) in simulators {
        if !is_device_id(&udid) {
            results.push(DeviceResult {
                platform: "ios",
                name: printable(&name),
                id: printable(&udid),
                action: action.clone(),
                ok: true,
                message: Some("skipped: the UDID has characters that are not allowed".into()),
            });
            continue;
        }
        let outcome = match runner.run("xcrun", &["simctl", "spawn", &udid, "defaults", "write", &bundle, "RCT_jsLocation", &location]) {
            Ok(output) if output.status == 0 => None,
            Ok(output) => Some(failure_message(&output)),
            Err(error) => Some(format!("xcrun did not start: {error}")),
        };
        results.push(DeviceResult {
            platform: "ios",
            name: printable(&name),
            id: udid,
            action: action.clone(),
            ok: outcome.is_none(),
            message: outcome,
        });
    }
    results
}

/// Does the work of spec 12 with `runner`. The results, in the order android, ios.
///
/// # Errors
///
/// The bundle id of the flag is not a bundle id (a usage error).
pub fn device(args: &DeviceArgs, runner: &dyn Runner) -> anyhow::Result<Vec<DeviceResult>> {
    if let Some(flag) = &args.ios_bundle_id
        && !is_bundle_id(flag)
    {
        anyhow::bail!("--ios-bundle-id must have 1 to 255 characters of A-Z, a-z, 0-9, . and -, and not start with -");
    }
    let wants = |platform| args.platforms.is_empty() || args.platforms.contains(&platform);
    let mut results = Vec::new();
    if wants(Platform::Android) {
        results.extend(android(args, runner));
    }
    if wants(Platform::Ios) {
        results.extend(ios(args, runner));
    }
    Ok(results)
}

/// The exit code: 0 when each result is ok, else 1.
#[must_use]
pub fn exit_code(results: &[DeviceResult]) -> u8 {
    u8::from(results.iter().any(|result| !result.ok))
}

/// The text for stdout: one JSON object, or one line for each result.
#[must_use]
pub fn render(results: &[DeviceResult], json: bool) -> String {
    if json {
        #[derive(Serialize)]
        struct Devices<'a> {
            devices: &'a [DeviceResult],
        }
        // Plain structs keep the order of the fields; a `json!` value would sort the keys.
        let mut text = serde_json::to_string(&Devices { devices: results }).unwrap_or_else(|_| "{\"devices\":[]}".to_string());
        text.push('\n');
        return text;
    }
    if results.is_empty() {
        return "no running device\n".to_string();
    }
    let mut text = String::new();
    for result in results {
        let message = result.message.as_deref().unwrap_or_default();
        let line = match (result.id.is_empty(), result.ok) {
            (true, _) => format!("{}: {message}", result.platform),
            (false, true) if message.is_empty() => {
                format!("{} {} ({}): {}: ok", result.platform, result.name, result.id, result.action)
            }
            (false, true) => format!("{} {} ({}): {}: {message}", result.platform, result.name, result.id, result.action),
            (false, false) => format!("{} {} ({}): {}: failed: {message}", result.platform, result.name, result.id, result.action),
        };
        text.push_str(&line);
        text.push('\n');
    }
    text
}

/// A runner of the tests of `dev device` and `dev trust`: it records each call and answers from a function.
#[cfg(test)]
pub(crate) mod fake {
    use std::cell::RefCell;

    use super::{Output, Runner};

    type Answer = Box<dyn Fn(&str, &[&str]) -> std::io::Result<Output>>;

    /// A runner that records each call and answers from a function.
    pub(crate) struct FakeRunner {
        calls: RefCell<Vec<Vec<String>>>,
        answer: Answer,
    }

    impl FakeRunner {
        pub(crate) fn new(answer: impl Fn(&str, &[&str]) -> std::io::Result<Output> + 'static) -> FakeRunner {
            FakeRunner { calls: RefCell::default(), answer: Box::new(answer) }
        }

        /// A runner with the output of `adb devices` and of `simctl list`; every other call passes.
        pub(crate) fn with(adb: &'static str, simctl: &'static str) -> FakeRunner {
            FakeRunner::new(move |program, args| match (program, args) {
                ("adb", ["devices"]) => Ok(ok(adb)),
                ("xcrun", ["simctl", "list", "devices", "booted", "--json"]) => Ok(ok(simctl)),
                _ => Ok(ok("")),
            })
        }

        /// Each call: the program, then its arguments.
        pub(crate) fn calls(&self) -> Vec<Vec<String>> {
            self.calls.borrow().clone()
        }
    }

    impl Runner for FakeRunner {
        fn run(&self, program: &str, args: &[&str]) -> std::io::Result<Output> {
            let mut call = vec![program.to_string()];
            call.extend(args.iter().map(ToString::to_string));
            self.calls.borrow_mut().push(call);
            (self.answer)(program, args)
        }
    }

    /// An exit 0 with `stdout`.
    pub(crate) fn ok(stdout: &str) -> Output {
        Output { status: 0, stdout: stdout.to_string(), stderr: String::new() }
    }

    /// An exit 1 with `stderr`.
    pub(crate) fn failed(stderr: &str) -> Output {
        Output { status: 1, stdout: String::new(), stderr: stderr.to_string() }
    }

    /// A call as the list that [`FakeRunner::calls`] gives.
    pub(crate) fn call(parts: &[&str]) -> Vec<String> {
        parts.iter().map(ToString::to_string).collect()
    }
}

#[cfg(test)]
mod tests {
    use std::{io::ErrorKind, path::Path};

    use ferrobase_build::Platform;

    use super::{
        fake::{FakeRunner, call, failed, ok},
        *,
    };

    const ADB: &str = "List of devices attached\nemulator-5554\tdevice\nR58M123\toffline\nABCDEF\tunauthorized\n\n";
    const NO_ADB: &str = "List of devices attached\n\n";
    const SIMCTL: &str =
        r#"{"devices":{"com.apple.CoreSimulator.SimRuntime.iOS-26-0":[{"udid":"AAAA-1111","name":"iPhone 17","state":"Booted"}]}}"#;
    const NO_SIMCTL: &str = r#"{"devices":{}}"#;

    fn args() -> DeviceArgs {
        DeviceArgs { app: None, port: 8081, platforms: Vec::new(), ios_bundle_id: Some("org.example.app".into()), json: false }
    }

    fn package_json(text: &str) -> tempfile::TempDir {
        let dir = ferrobase_testlog::private_tempdir();
        std::fs::write(dir.path().join("package.json"), text).unwrap();
        dir
    }

    fn only_ios(app: &Path, flag: Option<&str>) -> DeviceArgs {
        DeviceArgs { app: Some(app.to_path_buf()), platforms: vec![Platform::Ios], ios_bundle_id: flag.map(str::to_string), ..args() }
    }

    #[test]
    fn adb_reverse_runs_for_each_device_in_the_state_device() {
        let runner = FakeRunner::with(ADB, NO_SIMCTL);
        let results = device(&DeviceArgs { platforms: vec![Platform::Android], ..args() }, &runner).unwrap();
        assert_eq!(runner.calls(), [call(&["adb", "devices"]), call(&["adb", "-s", "emulator-5554", "reverse", "tcp:8081", "tcp:8081"])]);
        // The devices that are offline and unauthorized are listed too, with a message; they get no `adb reverse`.
        assert_eq!(results.len(), 3);
        assert_eq!((results[0].platform, results[0].id.as_str(), results[0].ok), ("android", "emulator-5554", true));
    }

    #[test]
    fn simctl_writes_rct_js_location_for_each_booted_simulator() {
        let runner = FakeRunner::with(NO_ADB, SIMCTL);
        let results = device(&DeviceArgs { platforms: vec![Platform::Ios], ..args() }, &runner).unwrap();
        assert_eq!(
            runner.calls(),
            [
                call(&["xcrun", "simctl", "list", "devices", "booted", "--json"]),
                call(&[
                    "xcrun",
                    "simctl",
                    "spawn",
                    "AAAA-1111",
                    "defaults",
                    "write",
                    "org.example.app",
                    "RCT_jsLocation",
                    "localhost:8081"
                ]),
            ]
        );
        assert_eq!((results[0].platform, results[0].id.as_str(), results[0].name.as_str()), ("ios", "AAAA-1111", "iPhone 17"));
    }

    #[test]
    fn the_results_come_in_the_order_android_ios() {
        let runner = FakeRunner::with(ADB, SIMCTL);
        let results = device(&args(), &runner).unwrap();
        assert_eq!(results.iter().map(|r| r.platform).collect::<Vec<_>>(), ["android", "android", "android", "ios"]);
    }

    #[test]
    fn with_no_bundle_id_the_simulators_are_skipped_with_a_message() {
        let runner = FakeRunner::with(NO_ADB, SIMCTL);
        let app = package_json("{}");
        let results = device(&only_ios(app.path(), None), &runner).unwrap();
        assert!(runner.calls().is_empty(), "{:?}", runner.calls());
        assert_eq!(results.len(), 1);
        assert!(results[0].ok);
        assert!(results[0].message.as_deref().is_some_and(|m| m.contains("--ios-bundle-id")), "{results:?}");
    }

    #[test]
    fn the_bundle_id_comes_from_package_json() {
        let runner = FakeRunner::with(NO_ADB, SIMCTL);
        let app = package_json(r#"{"ferrobase":{"iosBundleId":"org.from.package"}}"#);
        device(&only_ios(app.path(), None), &runner).unwrap();
        assert!(runner.calls().iter().any(|c| c.contains(&"org.from.package".to_string())), "{:?}", runner.calls());
    }

    #[test]
    fn the_flag_wins_over_package_json() {
        let runner = FakeRunner::with(NO_ADB, SIMCTL);
        let app = package_json(r#"{"ferrobase":{"iosBundleId":"org.from.package"}}"#);
        device(&only_ios(app.path(), Some("org.from.flag")), &runner).unwrap();
        let calls = runner.calls();
        assert!(calls.iter().any(|c| c.contains(&"org.from.flag".to_string())), "{calls:?}");
        assert!(calls.iter().all(|c| !c.contains(&"org.from.package".to_string())), "{calls:?}");
    }

    #[test]
    fn a_program_that_is_not_installed_is_an_empty_list_with_a_message() {
        let runner = FakeRunner::new(|program, args| match (program, args) {
            ("adb", _) => Err(std::io::Error::from(ErrorKind::NotFound)),
            ("xcrun", ["simctl", "list", ..]) => Ok(ok(SIMCTL)),
            _ => Ok(ok("")),
        });
        let results = device(&args(), &runner).unwrap();
        let android: Vec<_> = results.iter().filter(|r| r.platform == "android").collect();
        assert_eq!(android.len(), 1, "{results:?}");
        assert!(android[0].ok && android[0].id.is_empty(), "{results:?}");
        assert!(android[0].message.as_deref().is_some_and(|m| m.contains("adb")), "{results:?}");
        assert!(results.iter().any(|r| r.platform == "ios" && r.id == "AAAA-1111" && r.ok), "{results:?}");
        assert_eq!(exit_code(&results), 0);
    }

    #[test]
    fn a_failed_action_is_exit_1() {
        let runner = FakeRunner::new(|program, args| match (program, args) {
            ("adb", ["devices"]) => Ok(ok(ADB)),
            ("adb", _) => Ok(failed("error: closed")),
            _ => Ok(ok("")),
        });
        let results = device(&DeviceArgs { platforms: vec![Platform::Android], ..args() }, &runner).unwrap();
        assert!(!results[0].ok);
        assert_eq!(results[0].message.as_deref(), Some("error: closed"));
        assert_eq!(exit_code(&results), 1);
    }

    #[test]
    fn no_device_is_exit_0() {
        let runner = FakeRunner::with(NO_ADB, NO_SIMCTL);
        let results = device(&args(), &runner).unwrap();
        assert!(results.is_empty(), "{results:?}");
        assert_eq!(exit_code(&results), 0);
    }

    #[test]
    fn an_argument_with_shell_characters_is_refused() {
        let runner = FakeRunner::with("List of devices attached\nemulator-5554; rm -rf ~\tdevice\n", NO_SIMCTL);
        // The serial is the text before the tab, so the whole text is the serial.
        let results = device(&DeviceArgs { platforms: vec![Platform::Android], ..args() }, &runner).unwrap();
        assert_eq!(results.len(), 1, "{results:?}");
        assert!(!results[0].ok, "{results:?}");
        assert_eq!(runner.calls(), [call(&["adb", "devices"])]);

        let runner = FakeRunner::with("List of devices attached\n$(touch\tdevice\n", NO_SIMCTL);
        let results = device(&DeviceArgs { platforms: vec![Platform::Android], ..args() }, &runner).unwrap();
        assert!(!results[0].ok, "{results:?}");
        assert_eq!(runner.calls(), [call(&["adb", "devices"])]);

        for bad in ["a b", "$(x)", "-x", "", "a;b", "a/b"] {
            let runner = FakeRunner::with(NO_ADB, SIMCTL);
            let result = device(&DeviceArgs { ios_bundle_id: Some(bad.into()), ..args() }, &runner);
            assert!(result.is_err(), "{bad:?}");
            assert!(runner.calls().is_empty(), "{bad:?}");
        }

        let runner = FakeRunner::with(NO_ADB, r#"{"devices":{"r":[{"udid":"A B","name":"x","state":"Booted"}]}}"#);
        let results = device(&DeviceArgs { platforms: vec![Platform::Ios], ..args() }, &runner).unwrap();
        assert!(results[0].ok && results[0].message.is_some(), "{results:?}");
        assert!(runner.calls().iter().all(|c| !c.contains(&"spawn".to_string())), "{:?}", runner.calls());

        let runner = FakeRunner::with(ADB, SIMCTL);
        device(&args(), &runner).unwrap();
        assert!(runner.calls().iter().all(|c| c[0] == "adb" || c[0] == "xcrun"));
    }

    #[test]
    fn the_id_checks_follow_the_character_sets() {
        assert!(is_device_id("emulator-5554") && is_device_id("00008110-001A:2E.x_y"));
        assert!(!is_device_id("") && !is_device_id("-s") && !is_device_id("a b") && !is_device_id(&"a".repeat(129)));
        assert!(is_device_id(&"a".repeat(128)));
        assert!(is_bundle_id("org.example.app-1") && !is_bundle_id("a_b") && !is_bundle_id("-x") && !is_bundle_id(""));
        let long = format!("{}.b", "a".repeat(253));
        assert!(is_bundle_id(&long) && !is_bundle_id(&format!("{long}c")));
        // `NSGlobalDomain` is the defaults domain of the whole system; a name with no dot, and a name with an empty
        // label, is no bundle id.
        for bad in ["NSGlobalDomain", "nodot", "a..b", ".a.b", "a.b.", "..."] {
            assert!(!is_bundle_id(bad), "{bad}");
        }
    }

    #[test]
    fn a_bundle_id_in_package_json_that_is_no_bundle_id_is_a_failure() {
        for bad in ["NSGlobalDomain", "nodot", "a..b", "a b"] {
            let runner = FakeRunner::with(NO_ADB, SIMCTL);
            let app = package_json(&format!(r#"{{"ferrobase":{{"iosBundleId":"{bad}"}}}}"#));
            let results = device(&only_ios(app.path(), None), &runner).unwrap();
            assert!(runner.calls().is_empty(), "{bad}: {:?}", runner.calls());
            assert_eq!(results.len(), 1, "{bad}");
            assert!(!results[0].ok, "{bad}: {results:?}");
            assert!(results[0].message.as_deref().is_some_and(|m| m.contains("is not a bundle id")), "{bad}: {results:?}");
            assert_eq!(exit_code(&results), 1, "{bad}");
        }
    }

    #[test]
    fn a_device_that_is_unauthorized_or_offline_is_listed_with_a_message() {
        let runner = FakeRunner::with(ADB, NO_SIMCTL);
        let results = device(&DeviceArgs { platforms: vec![Platform::Android], ..args() }, &runner).unwrap();
        assert_eq!(results.len(), 3, "{results:?}");
        let by_id = |id: &str| results.iter().find(|r| r.id == id).unwrap_or_else(|| panic!("no result for {id}: {results:?}"));
        assert_eq!(by_id("ABCDEF").message.as_deref(), Some("unauthorized: accept the prompt on the phone"));
        assert_eq!(by_id("R58M123").message.as_deref(), Some("offline: the device does not answer; connect it again"));
        assert!(by_id("emulator-5554").message.is_none());
        // No `adb reverse` for a device that cannot take it.
        let calls = runner.calls();
        assert!(calls.iter().all(|c| !c.contains(&"ABCDEF".to_string()) && !c.contains(&"R58M123".to_string())), "{calls:?}");
    }

    #[test]
    fn the_json_output() {
        let results = vec![
            DeviceResult {
                platform: "android",
                id: "emulator-5554".into(),
                name: "emulator-5554".into(),
                action: "adb reverse tcp:8081 tcp:8081".into(),
                ok: true,
                message: None,
            },
            DeviceResult {
                platform: "ios",
                id: "AAAA-1111".into(),
                name: "iPhone 17".into(),
                action: "defaults write org.example.app RCT_jsLocation localhost:8081".into(),
                ok: false,
                message: Some("no such app".into()),
            },
        ];
        assert_eq!(
            render(&results, true),
            "{\"devices\":[{\"platform\":\"android\",\"id\":\"emulator-5554\",\"name\":\"emulator-5554\",\"action\":\"adb reverse tcp:8081 tcp:8081\",\"ok\":true},\
             {\"platform\":\"ios\",\"id\":\"AAAA-1111\",\"name\":\"iPhone 17\",\"action\":\"defaults write org.example.app RCT_jsLocation localhost:8081\",\
             \"ok\":false,\"message\":\"no such app\"}]}\n"
        );
    }

    #[test]
    fn the_plain_output_has_one_line_for_each_device() {
        let results = vec![
            DeviceResult {
                platform: "android",
                id: "emulator-5554".into(),
                name: "emulator-5554".into(),
                action: "adb reverse tcp:8081 tcp:8081".into(),
                ok: true,
                message: None,
            },
            DeviceResult {
                platform: "ios",
                id: "AAAA-1111".into(),
                name: "iPhone 17".into(),
                action: "defaults write org.example.app RCT_jsLocation localhost:8081".into(),
                ok: false,
                message: Some("no such app".into()),
            },
            DeviceResult {
                platform: "android",
                id: String::new(),
                name: String::new(),
                action: "adb devices".into(),
                ok: true,
                message: Some("adb is not installed".into()),
            },
        ];
        assert_eq!(
            render(&results, false),
            "android emulator-5554 (emulator-5554): adb reverse tcp:8081 tcp:8081: ok\n\
             ios iPhone 17 (AAAA-1111): defaults write org.example.app RCT_jsLocation localhost:8081: failed: no such app\n\
             android: adb is not installed\n"
        );
        assert_eq!(render(&[], false), "no running device\n");
        assert_eq!(render(&[], true), "{\"devices\":[]}\n");
    }

    #[test]
    fn the_parsers_read_the_tools_output() {
        assert_eq!(parse_adb_devices(ADB), ["emulator-5554"]);
        assert!(parse_adb_devices("").is_empty());
        assert_eq!(parse_simctl(SIMCTL).unwrap(), [("AAAA-1111".to_string(), "iPhone 17".to_string())]);
        assert!(parse_simctl("not json").is_err());
    }
}
