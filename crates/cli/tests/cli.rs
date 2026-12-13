//! End-to-end tests of the `susuharai` binary and its JSON output.

use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

fn write(path: &Path, bytes: usize) {
    let parent = path.parent().expect("fixture paths have a parent");
    fs::create_dir_all(parent).expect("create fixture directory");
    fs::write(path, vec![0u8; bytes]).expect("write fixture file");
}

fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("create temp dir");
    write(&dir.path().join("rs/Cargo.toml"), 1);
    write(&dir.path().join("rs/src/main.rs"), 1);
    write(&dir.path().join("rs/target/debug/app.exe"), 500);
    dir
}

fn run_json(args: &[&str]) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_susuharai"))
        .args(args)
        .output()
        .expect("run susuharai");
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
    assert!(target.exists(), "a dry run must not delete anything");

    let v = run_json(&["clean", root, "--min-size", "0", "--apply", "--json"]);
    assert_eq!(v["dry_run"], false);
    assert_eq!(v["method"], "permanent", "deleting is the default");
    assert_eq!(v["freed"], 500);
    assert!(!target.exists(), "--apply should delete the build output");
    assert!(
        dir.path().join("rs/src/main.rs").exists(),
        "source files must survive"
    );
}

#[test]
fn help_explains_the_json_output() {
    let out = Command::new(env!("CARGO_BIN_EXE_susuharai"))
        .arg("--help")
        .output()
        .expect("run susuharai --help");
    let help = String::from_utf8_lossy(&out.stdout);

    assert!(help.contains("Every command accepts --json"), "{help}");
}

#[test]
fn rules_json_lists_builtin_rules() {
    let v = run_json(&["rules", "--json"]);
    let rules = v["rules"].as_array().unwrap();
    assert!(rules.iter().any(|r| r["id"] == "node-modules"), "{rules:?}");
}

#[test]
fn clean_dry_run_names_the_method() {
    let dir = fixture();
    let root = dir.path().to_str().unwrap();
    let text = |extra: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_susuharai"))
            .args(["clean", root, "--min-size", "0"])
            .args(extra)
            .output()
            .expect("run susuharai clean");
        String::from_utf8_lossy(&out.stdout).into_owned()
    };

    let trash = text(&["--trash"]);
    assert!(trash.contains("would trash"), "{trash}");
    assert!(
        trash.contains("Add --apply to move them to the trash."),
        "{trash}"
    );

    let permanent = text(&[]);
    assert!(permanent.contains("would delete"), "{permanent}");
    assert!(
        permanent.contains("Add --apply to delete them permanently."),
        "{permanent}"
    );
}

#[test]
fn rule_files_are_listed_before_the_builtin_rules() {
    let dir = tempfile::tempdir().expect("create temp dir");
    let file = dir.path().join("mine.toml");
    fs::write(
        &file,
        r#"
        [[rule]]
        id = "mine"
        name = "Mine"
        category = "other"
        safety = "review"
        regenerable = false
        reason = "x"
        [rule.match]
        suffix = ["mine"]
        "#,
    )
    .expect("write rule file");

    let v = run_json(&["rules", "--rules", file.to_str().unwrap(), "--json"]);
    assert_eq!(v["rules"][0]["id"], "mine");
}

fn run_json_with_data(data: &Path, args: &[&str]) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_susuharai"))
        .args(args)
        .env("SUSUHARAI_DATA_DIR", data)
        .output()
        .expect("run susuharai");
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("stdout is JSON")
}

/// Moves a saved snapshot `days` into the past, so a second snapshot taken
/// in the same second does not replace it.
fn age_snapshot(file: &Path, days: u64) {
    let mut snap: Value =
        serde_json::from_slice(&fs::read(file).expect("read snapshot")).expect("snapshot is JSON");
    let taken = snap["taken_at"].as_u64().expect("taken_at") - days * 86_400;
    snap["taken_at"] = taken.into();
    let older = file.with_file_name(format!("{taken}.json"));
    fs::write(older, serde_json::to_vec(&snap).expect("encode")).expect("write snapshot");
    fs::remove_file(file).expect("remove original");
}

#[test]
fn snapshots_show_what_grew() {
    let dir = fixture();
    let data = tempfile::tempdir().expect("create data dir");
    let root = dir.path().to_str().unwrap();
    write(&dir.path().join("big/a.bin"), 2 * 1024 * 1024);

    let saved = run_json_with_data(data.path(), &["snapshot", root, "--json"]);
    assert_eq!(saved["schema"], "susuharai/snapshot-saved/v1");
    age_snapshot(Path::new(saved["file"].as_str().unwrap()), 8);

    write(&dir.path().join("big/b.bin"), 3 * 1024 * 1024);
    run_json_with_data(data.path(), &["snapshot", root, "--json"]);

    let history = run_json_with_data(data.path(), &["history", root, "--json"]);
    assert_eq!(history["schema"], "susuharai/history/v1");
    assert_eq!(history["snapshots"].as_array().unwrap().len(), 2);

    let diff = run_json_with_data(data.path(), &["diff", root, "--since", "7", "--json"]);
    assert_eq!(diff["schema"], "susuharai/diff/v1");
    let first = &diff["changes"][0];
    assert!(first["path"].as_str().unwrap().ends_with("big"), "{diff}");
    assert_eq!(first["delta"], 3 * 1024 * 1024);
}

#[test]
fn diff_needs_two_snapshots() {
    let dir = fixture();
    let data = tempfile::tempdir().expect("create data dir");
    let out = Command::new(env!("CARGO_BIN_EXE_susuharai"))
        .args(["diff", dir.path().to_str().unwrap()])
        .env("SUSUHARAI_DATA_DIR", data.path())
        .output()
        .expect("run susuharai diff");
    assert!(!out.status.success(), "diff without history must fail");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("susuharai snapshot"), "{err}");
}

#[test]
fn watch_saves_a_snapshot_and_reports_low_space() {
    let dir = fixture();
    let data = tempfile::tempdir().expect("create data dir");
    let root = dir.path().to_str().unwrap();

    let v = run_json_with_data(
        data.path(),
        &[
            "watch",
            root,
            "--min-free-percent",
            "100",
            "--no-notify",
            "--json",
        ],
    );

    assert_eq!(v["schema"], "susuharai/watch/v1");
    assert_eq!(v["alerts"][0]["kind"], "low-space", "{v}");
    assert!(v["alerts"][0]["message"].as_str().unwrap().contains("free"));
    let history = run_json_with_data(data.path(), &["history", root, "--json"]);
    assert_eq!(history["snapshots"].as_array().unwrap().len(), 1);
}

#[test]
fn agent_context_summarizes_in_json_and_compact_text() {
    let dir = fixture();
    let data = tempfile::tempdir().expect("create data dir");
    let root = dir.path().to_str().unwrap();

    let v = run_json_with_data(
        data.path(),
        &["agent-context", root, "--min-size", "0", "--json"],
    );
    assert_eq!(v["schema"], "susuharai/agent-context/v1");
    assert_eq!(v["total"], 502);
    assert_eq!(v["reclaimable"]["safe"], 500);
    assert_eq!(v["suggestions"][0]["rule_id"], "rust-target-profile");
    assert!(
        v["largest"][0]["path"].as_str().unwrap().ends_with("rs"),
        "{v}"
    );
    assert!(v["drive"]["total"].as_u64().unwrap() > 0, "{v}");

    let out = Command::new(env!("CARGO_BIN_EXE_susuharai"))
        .args(["agent-context", root, "--min-size", "0"])
        .env("SUSUHARAI_DATA_DIR", data.path())
        .output()
        .expect("run agent-context");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("rust-target-profile"), "{text}");
    assert!(text.lines().count() < 40, "compact: {text}");
}

#[test]
fn mcp_answers_one_json_line_per_request() {
    use std::io::Write as _;

    let mut child = Command::new(env!("CARGO_BIN_EXE_susuharai"))
        .arg("mcp")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("start susuharai mcp");
    let mut stdin = child.stdin.take().expect("stdin");
    writeln!(
        stdin,
        r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2025-06-18"}}}}"#
    )
    .expect("send initialize");
    writeln!(
        stdin,
        r#"{{"jsonrpc":"2.0","method":"notifications/initialized"}}"#
    )
    .expect("send notification");
    writeln!(stdin, r#"{{"jsonrpc":"2.0","id":2,"method":"tools/list"}}"#).expect("send list");
    drop(stdin);

    let out = child.wait_with_output().expect("wait for mcp");
    let lines: Vec<Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).expect("each line is JSON"))
        .collect();
    assert_eq!(lines.len(), 2, "the notification gets no answer: {lines:?}");
    assert_eq!(lines[0]["id"], 1);
    assert_eq!(lines[1]["result"]["tools"][0]["name"], "agent_context");
}

#[test]
fn watch_still_alerts_when_the_snapshot_cannot_be_saved() {
    let dir = fixture();
    let blocked = tempfile::tempdir().expect("create temp dir");
    let data = blocked.path().join("not-a-folder");
    fs::write(&data, "").expect("block the data folder with a file");

    let out = Command::new(env!("CARGO_BIN_EXE_susuharai"))
        .args(["watch", dir.path().to_str().unwrap()])
        .args(["--min-free-percent", "100", "--no-notify", "--json"])
        .env("SUSUHARAI_DATA_DIR", &data)
        .output()
        .expect("run susuharai watch");

    let v: Value = serde_json::from_slice(&out.stdout).expect("alerts are still printed");
    assert_eq!(v["alerts"][0]["kind"], "low-space", "{v}");
    assert!(!out.status.success(), "the failed save is still an error");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("snapshot could not be saved"), "{err}");
}
