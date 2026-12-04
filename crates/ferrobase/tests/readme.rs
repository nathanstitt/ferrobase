//! The quick start of README.md must work: its `serve` command line runs, with this test's port and
//! data directory, its `--dev-user` ids are the fixed users of the example, and a `hello` as the first
//! of them gets `ready`.
use std::{
    io::{BufRead, BufReader},
    path::Path,
    process::{Child, Command, Stdio},
};

use ferrobase_sync::test_support::Client;
use serde_json::json;

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

/// The marker on the line before the fenced code block of the quick start.
const MARKER: &str = "<!-- test: quick-start-serve -->";

/// The server process; dropping it stops it.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The arguments after `serve` on the `serve` line of the marked code block of README.md.
fn quick_start_serve_args() -> Vec<String> {
    let readme = std::fs::read_to_string(Path::new(ROOT).join("README.md")).unwrap();
    let (_, after) = readme.split_once(MARKER).unwrap_or_else(|| panic!("README.md has no {MARKER}"));
    let block = after.trim_start().strip_prefix("```bash\n").expect("a ```bash block follows the marker");
    let (block, _) = block.split_once("```").expect("the block ends");
    let line = block.lines().find(|l| l.split_whitespace().any(|w| w == "serve")).expect("the block has a serve line");
    line.split_whitespace().skip_while(|w| *w != "serve").skip(1).map(str::to_string).collect()
}

/// The arguments with `--data` and `--port` set to the test's own values.
fn with_test_data_and_port(args: &[String], data: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut words = args.iter();
    while let Some(word) = words.next() {
        out.push(word.clone());
        match word.as_str() {
            "--data" => {
                words.next().expect("--data has a value");
                out.push(data.to_str().unwrap().to_string());
            }
            "--port" => {
                words.next().expect("--port has a value");
                out.push("0".to_string());
            }
            _ => {}
        }
    }
    out
}

/// The ids of the fixed users of the example, in the order of `example/lib/users.ts`.
fn example_user_ids() -> Vec<String> {
    let users = std::fs::read_to_string(Path::new(ROOT).join("example/lib/users.ts")).unwrap();
    users.split("id: '").skip(1).map(|rest| rest.split('\'').next().unwrap().to_string()).collect()
}

#[tokio::test]
async fn the_quick_start_serve_line_of_the_readme_lets_its_first_dev_user_connect() {
    let args = quick_start_serve_args();
    assert!(args.iter().any(|a| a == "--data") && args.iter().any(|a| a == "--port"), "{args:?}");
    let data = tempfile::tempdir().unwrap();
    let args = with_test_data_and_port(&args, data.path());
    let mut server = Running(
        Command::new(env!("CARGO_BIN_EXE_ferrobase")).arg("serve").args(&args).current_dir(ROOT).stdout(Stdio::piped()).spawn().unwrap(),
    );
    let mut line = String::new();
    BufReader::new(server.0.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let ready: serde_json::Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("no ready line for {args:?}: {line:?}"));
    let port: u16 = ready["url"].as_str().unwrap().rsplit(':').next().unwrap().parse().unwrap();
    // The users of the `--dev-user` arguments of the quick start, without their roles.
    let users: Vec<String> =
        args.windows(2).filter(|pair| pair[0] == "--dev-user").map(|pair| pair[1].split(':').next().unwrap().to_string()).collect();
    assert_eq!(users, example_user_ids(), "the quick start creates the fixed users of the example");
    let mut client = Client::connect_raw(port).await;
    client.send(json!({"t": "hello", "protocol": 3, "userId": users[0]})).await;
    let answer = client.next().await;
    assert_eq!(answer["t"], "ready", "{answer}");
}
