//! The workspace has one crypto provider, `ring`: no crate of the normal build of a binary or a library that owns an HTTPS
//! client pulls `aws-lc-rs` or `aws-lc-sys` (part 1e-8, ruling of the review of Tasks 1 and 2).
use std::process::Command;

fn normal_tree(package: &str) -> String {
    let output = Command::new(env!("CARGO"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args(["tree", "--offline", "-e", "normal", "--prefix", "none", "-p", package])
        .output()
        .expect("cargo runs");
    assert!(output.status.success(), "cargo tree -p {package} failed");
    String::from_utf8(output.stdout).expect("UTF-8")
}

#[test]
fn the_normal_build_has_no_aws_lc() {
    for package in [
        "ferrobase",
        "ferrobase-auth",
        "ferrobase-js",
        "ferrobase-log",
        "ferrobase-push",
        "ferrobase-s3",
        "ferrobase-mail",
        "ferrobase-client-tls",
    ] {
        let tree = normal_tree(package);
        let found: Vec<&str> = tree.lines().filter(|line| line.starts_with("aws-lc")).collect();
        assert!(found.is_empty(), "{package}: {found:?}");
        // The twin: the tree is the real one.
        assert!(tree.lines().any(|line| line.starts_with("ring ")), "{package}: no ring in the tree");
    }
}
