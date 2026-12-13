use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

fn write(path: &Path, bytes: usize) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, vec![0u8; bytes]).unwrap();
}

fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    write(&dir.path().join("rs/Cargo.toml"), 1);
    write(&dir.path().join("rs/src/main.rs"), 1);
    write(&dir.path().join("rs/target/debug/app.exe"), 500);
    dir
}

fn run_json(args: &[&str]) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_susuharai"))
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("stdout is JSON")
}

#[test]
fn suggest_json_lists_build_output_with_schema() {
    let dir = fixture();
    let root = dir.path().to_str().unwrap();
    let v = run_json(&["suggest", root, "--min-size", "0", "--json"]);

    assert_eq!(v["schema"], "susuharai/suggest/v1");
    assert_eq!(v["reclaimable"]["safe"], 500);
    assert_eq!(v["suggestions"][0]["rule_id"], "rust-target-profile");
    assert_eq!(v["suggestions"][0]["safety"], "safe");
}

#[test]
fn suggest_hides_matches_below_one_mebibyte_by_default() {
    let dir = fixture();
    let v = run_json(&["suggest", dir.path().to_str().unwrap(), "--json"]);

    assert_eq!(v["suggestions"].as_array().unwrap().len(), 0);
}

#[test]
fn scan_json_reports_total_and_children() {
    let dir = fixture();
    let v = run_json(&["scan", dir.path().to_str().unwrap(), "--json"]);

    assert_eq!(v["schema"], "susuharai/scan/v1");
    assert_eq!(v["size"], 502);
    assert_eq!(v["children"][0]["size"], 502);
}

#[test]
fn clean_is_a_dry_run_unless_apply_is_given() {
    let dir = fixture();
    let root = dir.path().to_str().unwrap();
    let target = dir.path().join("rs/target/debug");

    let v = run_json(&["clean", root, "--min-size", "0", "--json"]);
    assert_eq!(v["dry_run"], true);
    assert!(target.exists());

    let v = run_json(&[
        "clean",
        root,
        "--min-size",
        "0",
        "--apply",
        "--permanent",
        "--json",
    ]);
    assert_eq!(v["dry_run"], false);
    assert_eq!(v["freed"], 500);
    assert!(!target.exists());
    assert!(dir.path().join("rs/src/main.rs").exists());
}

#[test]
fn rules_json_lists_builtin_rules() {
    let v = run_json(&["rules", "--json"]);
    let ids: Vec<_> = v["rules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].clone())
        .collect();
    assert!(ids.contains(&Value::from("node-modules")));
}
