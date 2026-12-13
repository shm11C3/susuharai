//! `susuharai mcp`: a Model Context Protocol server on stdin and stdout.
//!
//! Messages are JSON-RPC 2.0, one per line. Each tool runs the matching CLI
//! command with `--json` and returns its output, so agents get the same
//! versioned documents as scripts. The tools are read-only unless the
//! server is started with `--allow-clean`; even then `clean` deletes only
//! the items of a plan that `preview_clean` returned.

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::PathBuf;

use anyhow::{Context, Result, anyhow};
use serde_json::{Value, json};
use susuharai_core::clean::{self, Method};
use susuharai_core::rules::Safety;

use crate::output::{self, Format};
use crate::{Command, DEFAULT_MIN_SIZE, OutputArgs, RuleArgs, analyze, run};

/// Used when the client does not ask for a version.
const PROTOCOL_VERSION: &str = "2025-06-18";
const PARSE_ERROR: i64 = -32_700;
const INVALID_REQUEST: i64 = -32_600;
const METHOD_NOT_FOUND: i64 = -32_601;

/// Serves requests from `input` until it ends.
///
/// # Errors
///
/// Fails only if `input` cannot be read or `out` cannot be written;
/// problems with a request are answered as JSON-RPC errors.
pub(crate) fn serve(input: impl BufRead, out: &mut impl Write, access: Access) -> Result<()> {
    let mut server = Server::new(access);
    for line in input.lines() {
        let line = line.context("cannot read a request")?;
        if line.trim().is_empty() {
            continue;
        }
        if let Some(response) = server.handle_line(&line) {
            writeln!(out, "{response}")?;
            out.flush()?;
        }
    }
    Ok(())
}

/// Which tools the server offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Access {
    /// Only tools that read.
    ReadOnly,
    /// Also `preview_clean` and `clean`.
    AllowClean,
}

/// A cleanup plan made by `preview_clean`, waiting for `clean`.
struct PendingPlan {
    path: PathBuf,
    min_size: u64,
    max_safety: Safety,
    method: Method,
    items: Vec<PathBuf>,
}

struct Server {
    access: Access,
    plans: HashMap<String, PendingPlan>,
    next_plan: u64,
}

impl Server {
    fn new(access: Access) -> Self {
        Self {
            access,
            plans: HashMap::new(),
            next_plan: 1,
        }
    }

    fn handle_line(&mut self, line: &str) -> Option<Value> {
        match serde_json::from_str::<Value>(line) {
            Ok(request) => self.handle(&request),
            Err(e) => Some(error(&Value::Null, PARSE_ERROR, &e.to_string())),
        }
    }

    /// Answers one message; notifications (no `id`) get no answer.
    fn handle(&mut self, request: &Value) -> Option<Value> {
        let id = request.get("id")?;
        let Some(method) = request.get("method").and_then(Value::as_str) else {
            return Some(error(id, INVALID_REQUEST, "missing method"));
        };
        let params = request.get("params").cloned().unwrap_or(Value::Null);
        let result = match method {
            "initialize" => initialize(&params),
            "ping" => json!({}),
            "tools/list" => json!({ "tools": tools(self.access) }),
            "tools/call" => self.call(&params),
            _ => {
                return Some(error(
                    id,
                    METHOD_NOT_FOUND,
                    &format!("unknown method {method}"),
                ));
            }
        };
        Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
    }

    /// Runs a tool. Tool failures are results with `isError`, so the agent
    /// can read them.
    fn call(&mut self, params: &Value) -> Value {
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let args = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let output = match name {
            "preview_clean" if self.access == Access::AllowClean => self.preview_clean(&args),
            "clean" if self.access == Access::AllowClean => self.clean(&args),
            _ => command_for(name, &args).and_then(run_json),
        };
        match output {
            Ok(value) => json!({
                "content": [{ "type": "text", "text": value.to_string() }],
                "structuredContent": value,
            }),
            Err(e) => json!({
                "content": [{ "type": "text", "text": format!("{e:#}") }],
                "isError": true,
            }),
        }
    }

    fn preview_clean(&mut self, args: &Value) -> Result<Value> {
        let path = absolute_arg(args)?;
        let min_size = u64_arg(args, "min_size", DEFAULT_MIN_SIZE)?;
        let max_safety = if bool_arg(args, "include_review")? {
            Safety::Review
        } else {
            Safety::Safe
        };
        let method = if bool_arg(args, "trash")? {
            Method::Trash
        } else {
            Method::Permanent
        };
        let (_, suggestions) = analyze(&path, &no_extra_rules(), min_size)?;
        let selected = clean::select(&suggestions, max_safety);
        let mut buf = Vec::new();
        output::print_clean(&mut buf, &selected, None, method, Format::Json)?;
        let mut report: Value = serde_json::from_slice(&buf)?;

        let plan_id = format!("plan-{}", self.next_plan);
        self.next_plan += 1;
        report["plan_id"] = json!(plan_id);
        self.plans.insert(
            plan_id,
            PendingPlan {
                path,
                min_size,
                max_safety,
                method,
                items: selected.iter().map(|s| s.path.clone()).collect(),
            },
        );
        Ok(report)
    }

    /// Deletes the items of a previewed plan that are still suggested now.
    fn clean(&mut self, args: &Value) -> Result<Value> {
        let plan_id = str_arg(args, "plan_id")?;
        let plan = self
            .plans
            .remove(&plan_id)
            .ok_or_else(|| anyhow!("no plan {plan_id}; call preview_clean first"))?;
        let (_, suggestions) = analyze(&plan.path, &no_extra_rules(), plan.min_size)?;
        let selected: Vec<_> = clean::select(&suggestions, plan.max_safety)
            .into_iter()
            .filter(|s| plan.items.contains(&s.path))
            .collect();
        let outcomes = clean::apply(&selected, plan.method);
        let mut buf = Vec::new();
        output::print_clean(
            &mut buf,
            &selected,
            Some(&outcomes),
            plan.method,
            Format::Json,
        )?;
        Ok(serde_json::from_slice(&buf)?)
    }
}

fn initialize(params: &Value) -> Value {
    let version = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or(PROTOCOL_VERSION);
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": { "listChanged": false } },
        "serverInfo": { "name": "susuharai", "version": env!("CARGO_PKG_VERSION") },
        "instructions": "Start with agent_context for an overview of a folder. \
            Suggestions explain why each item is safe to delete and how. \
            Ask the user before cleaning anything.",
    })
}

fn error(id: &Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn tool(name: &str, description: &str, properties: &Value, required: &[&str]) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": { "type": "object", "properties": properties, "required": required },
    })
}

fn tools(access: Access) -> Vec<Value> {
    let path = json!({ "type": "string", "description": "Folder to look at" });
    let top = json!({ "type": "integer", "minimum": 1, "description": "How many entries to list" });
    let min_size = json!({ "type": "integer", "minimum": 0, "description": "Skip suggestions smaller than this many bytes (default 1 MiB)" });
    let since = json!({ "type": "integer", "minimum": 0, "description": "Compare with the snapshot this many days older than the newest (default 7)" });
    let rules = json!({ "type": "array", "items": { "type": "string" }, "description": "Extra TOML rule files, used before the built-in rules" });
    let mut list = vec![
        tool(
            "agent_context",
            "Overview of a folder: drive space, largest folders, cleanup suggestions and recent growth.",
            &json!({ "path": path, "top": top, "min_size": min_size, "since": since, "rules": rules }),
            &["path"],
        ),
        tool(
            "scan",
            "Largest entries directly under a folder.",
            &json!({ "path": path, "top": top }),
            &["path"],
        ),
        tool(
            "suggest",
            "What can be deleted under a folder, with safety levels, reasons and how to clean.",
            &json!({ "path": path, "min_size": min_size, "rules": rules }),
            &["path"],
        ),
        tool(
            "history",
            "Snapshots saved for a folder (taken with `susuharai snapshot` or `watch`).",
            &json!({ "path": path }),
            &["path"],
        ),
        tool(
            "diff",
            "What grew or shrank between two snapshots of a folder.",
            &json!({ "path": path, "since": since, "top": top }),
            &["path"],
        ),
        tool(
            "rules",
            "The cleanup rules in use.",
            &json!({ "rules": rules }),
            &[],
        ),
    ];
    if access == Access::AllowClean {
        list.push(tool(
            "preview_clean",
            "Lists what clean would delete and returns a plan_id. Deletes nothing.",
            &json!({
                "path": path,
                "min_size": min_size,
                "include_review": { "type": "boolean", "description": "Also select items marked review" },
                "trash": { "type": "boolean", "description": "Move to the trash instead of deleting permanently" },
            }),
            &["path"],
        ));
        list.push(tool(
            "clean",
            "Deletes the items of a plan from preview_clean that are still suggested. Ask the user first.",
            &json!({ "plan_id": { "type": "string" } }),
            &["plan_id"],
        ));
    }
    list
}

/// The CLI command a read-only tool runs.
fn command_for(name: &str, args: &Value) -> Result<Command> {
    let output = OutputArgs { json: true };
    let path = || absolute_arg(args);
    Ok(match name {
        "scan" => Command::Scan {
            path: path()?,
            top: usize_arg(args, "top", 20)?,
            output,
        },
        "suggest" => Command::Suggest {
            path: path()?,
            rules: rules_arg(args)?,
            min_size: u64_arg(args, "min_size", DEFAULT_MIN_SIZE)?,
            output,
        },
        "history" => Command::History {
            path: path()?,
            output,
        },
        "diff" => Command::Diff {
            path: path()?,
            since: u64_arg(args, "since", 7)?,
            top: usize_arg(args, "top", 20)?,
            output,
        },
        "rules" => Command::Rules {
            rules: rules_arg(args)?,
            output,
        },
        "agent_context" => Command::AgentContext(crate::AgentContextArgs {
            path: path()?,
            rules: rules_arg(args)?,
            min_size: u64_arg(args, "min_size", DEFAULT_MIN_SIZE)?,
            top: usize_arg(args, "top", 10)?,
            since: u64_arg(args, "since", 7)?,
            output,
        }),
        _ => return Err(anyhow!("unknown tool {name}")),
    })
}

fn run_json(command: Command) -> Result<Value> {
    let mut buf = Vec::new();
    run(command, &mut buf)?;
    Ok(serde_json::from_slice(&buf)?)
}

const fn no_extra_rules() -> RuleArgs {
    RuleArgs { files: Vec::new() }
}

fn str_arg(args: &Value, key: &str) -> Result<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| anyhow!("missing string argument `{key}`"))
}

fn absolute_arg(args: &Value) -> Result<PathBuf> {
    let path = PathBuf::from(str_arg(args, "path")?);
    std::path::absolute(&path).with_context(|| format!("cannot resolve {}", path.display()))
}

fn u64_arg(args: &Value, key: &str, default: u64) -> Result<u64> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v
            .as_u64()
            .ok_or_else(|| anyhow!("`{key}` must be a non-negative integer")),
    }
}

fn usize_arg(args: &Value, key: &str, default: usize) -> Result<usize> {
    let default = u64::try_from(default).unwrap_or(u64::MAX);
    usize::try_from(u64_arg(args, key, default)?).context("number too large")
}

fn bool_arg(args: &Value, key: &str) -> Result<bool> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(v) => v
            .as_bool()
            .ok_or_else(|| anyhow!("`{key}` must be true or false")),
    }
}

fn rules_arg(args: &Value) -> Result<RuleArgs> {
    let files = match args.get("rules") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|v| v.as_str().map(PathBuf::from))
            .collect::<Option<_>>()
            .ok_or_else(|| anyhow!("`rules` must be a list of file paths"))?,
        Some(_) => return Err(anyhow!("`rules` must be a list of file paths")),
    };
    Ok(RuleArgs { files })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use super::*;

    fn request(server: &mut Server, method: &str, params: &Value) -> Value {
        let line = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        server.handle_line(&line.to_string()).unwrap()
    }

    fn call(server: &mut Server, name: &str, arguments: &Value) -> Value {
        request(
            server,
            "tools/call",
            &json!({ "name": name, "arguments": arguments }),
        )["result"]
            .clone()
    }

    fn project() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let write = |p: &str, bytes: usize| {
            let path = dir.path().join(p);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, vec![0u8; bytes]).unwrap();
        };
        write("rs/Cargo.toml", 1);
        write("rs/src/main.rs", 1);
        write("rs/target/debug/app.exe", 500);
        dir
    }

    fn tool_names(server: &mut Server) -> Vec<String> {
        request(server, "tools/list", &json!({}))["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn initialize_announces_tools_and_echoes_the_version() {
        let mut server = Server::new(Access::ReadOnly);
        let r = request(
            &mut server,
            "initialize",
            &json!({ "protocolVersion": "2025-03-26" }),
        );
        assert_eq!(r["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(r["result"]["serverInfo"]["name"], "susuharai");
        assert!(r["result"]["capabilities"]["tools"].is_object(), "{r}");
    }

    #[test]
    fn clean_tools_exist_only_when_allowed() {
        let read_only = tool_names(&mut Server::new(Access::ReadOnly));
        assert!(
            read_only.contains(&"agent_context".to_owned()),
            "{read_only:?}"
        );
        assert!(
            !read_only.iter().any(|t| t.contains("clean")),
            "{read_only:?}"
        );

        let mut server = Server::new(Access::ReadOnly);
        let r = call(&mut server, "clean", &json!({ "plan_id": "plan-1" }));
        assert_eq!(r["isError"], true, "a hidden tool cannot be called");

        let allowed = tool_names(&mut Server::new(Access::AllowClean));
        assert!(allowed.contains(&"clean".to_owned()), "{allowed:?}");
    }

    #[test]
    fn suggest_returns_the_cli_json() {
        let dir = project();
        let mut server = Server::new(Access::ReadOnly);
        let r = call(
            &mut server,
            "suggest",
            &json!({ "path": dir.path(), "min_size": 0 }),
        );
        let doc = &r["structuredContent"];
        assert_eq!(doc["schema"], "susuharai/suggest/v1");
        assert_eq!(doc["suggestions"][0]["rule_id"], "rust-target-profile");
        assert_eq!(r["content"][0]["type"], "text");
    }

    #[test]
    fn bad_input_is_reported_not_fatal() {
        let mut server = Server::new(Access::ReadOnly);
        let r = server.handle_line("{not json").unwrap();
        assert_eq!(r["error"]["code"], PARSE_ERROR);

        let r = request(&mut server, "resources/list", &json!({}));
        assert_eq!(r["error"]["code"], METHOD_NOT_FOUND);

        let r = call(&mut server, "scan", &json!({}));
        assert_eq!(r["isError"], true);
        assert!(
            r["content"][0]["text"].as_str().unwrap().contains("path"),
            "{r}"
        );

        let note = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        assert!(
            server.handle(&note).is_none(),
            "notifications get no answer"
        );
    }

    #[test]
    fn clean_deletes_only_a_previewed_plan_once() {
        let dir = project();
        let target = dir.path().join("rs/target/debug");
        let mut server = Server::new(Access::AllowClean);

        let preview = call(
            &mut server,
            "preview_clean",
            &json!({ "path": dir.path(), "min_size": 0 }),
        );
        let plan = preview["structuredContent"]["plan_id"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(target.exists(), "preview deletes nothing");

        let done = call(&mut server, "clean", &json!({ "plan_id": plan }));
        assert_eq!(done["structuredContent"]["freed"], 500, "{done}");
        assert!(!target.exists(), "the plan's item is gone");
        assert!(
            Path::new(&dir.path().join("rs/src/main.rs")).exists(),
            "sources stay"
        );

        let again = call(&mut server, "clean", &json!({ "plan_id": plan }));
        assert_eq!(again["isError"], true, "a plan runs once");
    }
}
