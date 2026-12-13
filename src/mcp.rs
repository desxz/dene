//! MCP server (`dene mcp`): stdio transport, JSON-RPC 2.0,
//! protocol 2025-06-18 (with 2024-11-05 / 2025-03-26 accepted on
//! negotiate). Two tools — `run_in_snapshot` and `checkpoint` —
//! over the same cores as the CLI and hooks.
//!
//! Stdout carries protocol messages only; diagnostics go to
//! stderr. Requests are processed sequentially (workspace-
//! mutating tools must never interleave). The loop exits when
//! the global INTERRUPTED flag is set (SIGINT/SIGTERM), so a
//! killed server never lingers serving instantly-doomed runs.

use std::io::{BufRead, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::runner::{command_env, current_workspace, exit_code, run_shell_capture};

/// Newline-delimited input cap, mirroring the hook stdin cap.
const LINE_CAP: usize = 1 << 20;
const SUPPORTED_VERSIONS: [&str; 3] = ["2024-11-05", "2025-03-26", "2025-06-18"];
const DEFAULT_TIMEOUT_SECS: u64 = 120;

pub struct Ctx {
    workspace: PathBuf,
}

type RpcError = (i64, String);

pub fn run() -> i32 {
    let ctx = Ctx {
        workspace: current_workspace(),
    };
    // Reader thread: a blocking read_line can never notice the
    // INTERRUPTED flag, so lines arrive over a channel and the
    // main loop re-checks the flag on every timeout tick. The
    // byte cap is per line (a fresh Take per read), never total.
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        let mut lock = stdin.lock();
        loop {
            let mut line = String::new();
            let n = lock
                .by_ref()
                .take((LINE_CAP + 1) as u64)
                .read_line(&mut line);
            match n {
                Ok(0) | Err(_) => break,
                // Receiver gone (shutdown): keep draining until
                // EOF; process exit reaps this thread regardless.
                Ok(_) => {
                    let _ = tx.send(line);
                }
            }
        }
    });
    let mut stdout = std::io::stdout().lock();
    loop {
        if crate::INTERRUPTED.load(Ordering::SeqCst) {
            eprintln!("[dene-mcp] interrupted; exiting");
            break;
        }
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(line) => {
                if line.len() > LINE_CAP {
                    continue;
                }
                if let Some(response) = handle_line(&line, &ctx) {
                    let _ = writeln!(stdout, "{response}");
                    let _ = stdout.flush();
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    0
}

fn handle_line(line: &str, ctx: &Ctx) -> Option<String> {
    let value: Value = serde_json::from_str(line).ok()?;
    let obj = value.as_object()?;
    // No id → notification: never answered.
    let id = obj.get("id")?.clone();
    let params = obj.get("params").cloned().unwrap_or(Value::Null);
    let dispatched = match obj.get("method").and_then(|m| m.as_str()) {
        Some("initialize") => Ok(initialize_result(&params)),
        Some("ping") => Ok(json!({})),
        Some("tools/list") => Ok(json!({ "tools": tools() })),
        Some("tools/call") => call_tool(&params, ctx),
        _ => Err((-32601, "method not found".to_string())),
    };
    Some(match dispatched {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string(),
        Err((code, message)) => {
            json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
                .to_string()
        }
    })
}

fn initialize_result(params: &Value) -> Value {
    let version = params
        .get("protocolVersion")
        .and_then(|v| v.as_str())
        .filter(|v| SUPPORTED_VERSIONS.contains(v))
        .unwrap_or("2025-06-18");
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": { "listChanged": true } },
        "serverInfo": {
            "name": "dene",
            "title": "dene — snapshot runner for coding agents",
            "version": env!("CARGO_PKG_VERSION")
        },
        "instructions": concat!(
            "Prefer run_in_snapshot for any command that modifies files: ",
            "it runs inside a CoW snapshot, applies on success, and ",
            "discards on failure leaving the workspace untouched. ",
            "Use checkpoint create before risky agent edits and ",
            "restore (with confirm) to roll them back."
        )
    })
}

fn tools() -> Value {
    json!([
        {
            "name": "run_in_snapshot",
            "title": "Run in a dene snapshot",
            "description": "Run a shell command inside a Copy-on-Write snapshot of the workspace. On success the diff is applied (unless apply=false); on failure everything is discarded and the workspace is untouched. Returns exit code and bounded output.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "command": { "type": "string", "description": "Shell snippet to run, e.g. \"cargo test\" or \"npm run build\"" },
                    "apply": { "type": "boolean", "default": true, "description": "Apply changes on success (default true); false discards even on success" },
                    "timeout_seconds": { "type": "integer", "minimum": 1, "maximum": 3600, "description": "Kill after N seconds (default 120)" }
                },
                "required": ["command"]
            }
        },
        {
            "name": "checkpoint",
            "title": "Workspace checkpoints",
            "description": "Manage named whole-workspace checkpoints for rolling back agent file edits: create, list, status (what changed since), restore (requires confirm:true), drop.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": { "type": "string", "enum": ["create", "list", "status", "restore", "drop"] },
                    "label": { "type": "string", "description": "Checkpoint label (required for restore/drop; optional for create/status)" },
                    "confirm": { "type": "boolean", "description": "Must be true to restore (overwrites current workspace state)" }
                },
                "required": ["action"]
            }
        }
    ])
}

fn tool_result(payload: Value, is_error: bool) -> Value {
    json!({
        "content": [{ "type": "text", "text": payload.to_string() }],
        "isError": is_error
    })
}

fn call_tool(params: &Value, ctx: &Ctx) -> Result<Value, RpcError> {
    let name = params
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| (-32602, "params.name must be a string".to_string()))?;
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    if !args.is_object() {
        return Err((-32602, "params.arguments must be an object".to_string()));
    }
    match name {
        "run_in_snapshot" => run_in_snapshot(&args, ctx),
        "checkpoint" => call_checkpoint(&args, ctx),
        _ => Err((-32602, format!("unknown tool: {name}"))),
    }
}

fn failure_payload(started: Instant, error: String) -> Value {
    tool_result(
        json!({
            "exit_code": 1,
            "applied": false,
            "timed_out": false,
            "duration_ms": started.elapsed().as_millis(),
            "stdout": "",
            "stderr": "",
            "error": error,
        }),
        true,
    )
}

fn run_in_snapshot(args: &Value, ctx: &Ctx) -> Result<Value, RpcError> {
    let command = args
        .get("command")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            (
                -32602,
                "run_in_snapshot requires a non-empty string \"command\"".to_string(),
            )
        })?;
    let apply = match args.get("apply") {
        None => true,
        Some(v) => v
            .as_bool()
            .ok_or_else(|| (-32602, "\"apply\" must be a boolean".to_string()))?,
    };
    let timeout_secs = match args.get("timeout_seconds") {
        None => DEFAULT_TIMEOUT_SECS,
        Some(v) => v
            .as_u64()
            .ok_or_else(|| (-32602, "\"timeout_seconds\" must be an integer".to_string()))?
            .clamp(1, 3600),
    };
    let started = Instant::now();
    let workspace = &ctx.workspace;
    let outcome = run_snapshot_command(
        workspace,
        command,
        apply,
        timeout_secs,
        crate::runner::default_shell(),
    );
    let (mut payload, is_error) = match outcome {
        Ok((payload, is_error)) => (payload, is_error),
        Err(message) => return Ok(failure_payload(started, message)),
    };
    insert_duration(&mut payload, started);
    Ok(tool_result(payload, is_error))
}

fn insert_duration(payload: &mut Value, started: Instant) {
    payload["duration_ms"] = json!(started.elapsed().as_millis());
}

/// Execute inside one snapshot; Err is a snapshot/spawn failure
/// (no command ran). Ok carries the result payload + isError.
fn run_snapshot_command(
    workspace: &std::path::Path,
    command: &str,
    apply: bool,
    timeout_secs: u64,
    program: &str,
) -> Result<(Value, bool), String> {
    let excludes = crate::cache_bypass::snapshot_excludes(workspace, true);
    let handle = crate::backend::create_snapshot(
        workspace,
        &crate::backend::unique_sandbox_path(),
        &excludes,
    )
    .map_err(|e| format!("snapshot failed: {e}"))?;
    let env = command_env(workspace, handle.path(), true);
    let captured = run_shell_capture(
        command,
        program,
        handle.path(),
        &env,
        Some(Duration::from_secs(timeout_secs)),
        false,
    )
    .map_err(|e| format!("spawn failed: {e}"))?;
    let mut applied = false;
    let mut failures: Vec<String> = Vec::new();
    let mut checkpoint_label: Option<String> = None;
    if captured.status.success() && apply {
        if handle.verify_intact().is_ok() {
            let diff_excludes = crate::cache_bypass::diff_excludes(workspace, true);
            let report = crate::diff_engine::compute_diff(workspace, handle.path(), &diff_excludes);
            // Retain pre-images of exactly the changed paths
            // before applying (delta checkpoint, pruned to the
            // retention policy) so this run stays undoable.
            checkpoint_label =
                crate::checkpoint::try_retain_delta(workspace, &report, false, false);
            let fails = crate::diff_engine::apply_diff(handle.path(), workspace, &report);
            applied = fails.is_empty();
            failures = fails
                .into_iter()
                .map(|(rel, msg)| format!("{}: {msg}", rel.display()))
                .collect();
        } else {
            failures.push("sandbox integrity check failed".to_string());
        }
    }
    let status_ok = captured.status.success();
    let has_failures = !failures.is_empty();
    // Partial apply after a successful command reports exit 1.
    let command_exit = exit_code(captured.status);
    let mut payload = json!({
        "exit_code": if status_ok && has_failures { 1 } else { command_exit },
        "applied": applied,
        "timed_out": captured.timed_out,
        "stdout": captured.stdout,
        "stderr": captured.stderr,
    });
    if has_failures {
        payload["failures"] = json!(failures);
    }
    payload["checkpoint"] = checkpoint_label
        .map(|label| json!({ "label": label, "kind": "run" }))
        .unwrap_or(serde_json::Value::Null);
    Ok((payload, !status_ok || has_failures))
}

/// Optional string label argument: None when absent, error when
/// present but not a string. Empty string counts as absent.
fn opt_label(args: &Value) -> Result<Option<String>, RpcError> {
    match args.get("label") {
        None => Ok(None),
        Some(v) => match v.as_str() {
            Some("") => Ok(None),
            Some(s) => Ok(Some(s.to_string())),
            None => Err((-32602, "\"label\" must be a string".to_string())),
        },
    }
}

fn opt_confirm(args: &Value) -> Result<bool, RpcError> {
    match args.get("confirm") {
        None => Ok(false),
        Some(v) => v
            .as_bool()
            .ok_or_else(|| (-32602, "\"confirm\" must be a boolean".to_string())),
    }
}

fn store_err(message: String) -> Value {
    tool_result(json!({ "error": message }), true)
}

fn call_checkpoint(args: &Value, ctx: &Ctx) -> Result<Value, RpcError> {
    let workspace = &ctx.workspace;
    // Schema validation first (RPC errors), store second:
    // malformed calls must fail the same way whether or not
    // the store happens to be reachable right now.
    let action_str = args
        .get("action")
        .and_then(|v| v.as_str())
        .ok_or_else(|| (-32602, "checkpoint requires string \"action\"".to_string()))?;
    let label_arg = opt_label(args)?;
    let confirm = opt_confirm(args)?;
    enum Action {
        Create,
        List,
        Status,
        Restore,
        Drop,
    }
    let action = match action_str {
        "create" => Action::Create,
        "list" => Action::List,
        "status" => Action::Status,
        "restore" => Action::Restore,
        "drop" => Action::Drop,
        other => {
            return Err((-32602, format!("unknown checkpoint action: {other}")));
        }
    };
    if matches!(action, Action::Restore | Action::Drop) && label_arg.is_none() {
        return Err((
            -32602,
            format!("checkpoint {action_str} requires a non-empty \"label\""),
        ));
    }
    let root = match crate::checkpoint::ensure_store() {
        Ok(root) => root,
        Err(m) => return Ok(store_err(m)),
    };
    match action {
        Action::Create => {
            let meta = crate::checkpoint::create_default(workspace, label_arg.as_deref());
            Ok(match meta {
                Ok(meta) => tool_result(json!({ "created": true, "label": meta.label }), false),
                Err(m) => store_err(m),
            })
        }
        Action::List => {
            let checkpoints: Vec<Value> = crate::checkpoint::list_for(&root, workspace)
                .iter()
                .map(|m| json!({ "label": m.label, "created": m.created }))
                .collect();
            Ok(tool_result(json!({ "checkpoints": checkpoints }), false))
        }
        Action::Status => {
            let label = crate::checkpoint::resolve_label(&root, workspace, label_arg.as_deref());
            Ok(match label {
                Ok(label) => match crate::checkpoint::status_at(&root, workspace, &label) {
                    Ok(report) => tool_result(report.to_json(), false),
                    Err(m) => store_err(m),
                },
                Err(m) => store_err(m),
            })
        }
        Action::Restore => {
            let label = label_arg.clone().unwrap_or_default();
            if !confirm {
                return Ok(store_err("restore requires confirm: true".to_string()));
            }
            Ok(
                match crate::checkpoint::restore_core(&root, workspace, &label, true) {
                    Ok(_) => tool_result(json!({ "restored": true, "label": label }), false),
                    Err(m) => store_err(m),
                },
            )
        }
        Action::Drop => {
            let label = label_arg.clone().unwrap_or_default();
            Ok(match crate::checkpoint::drop_at(&root, workspace, &label) {
                Ok(()) => tool_result(json!({ "dropped": true, "label": label }), false),
                Err(m) => store_err(m),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn ctx() -> Ctx {
        Ctx {
            workspace: PathBuf::from("/tmp/dene-mcp-unit-ws"),
        }
    }

    #[test]
    fn initialize_negotiates_versions() {
        let known = handle_line(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#,
            &ctx(),
        )
        .unwrap();
        let v: Value = serde_json::from_str(&known).unwrap();
        assert_eq!(v["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(v["result"]["serverInfo"]["name"], "dene");
        let unknown = handle_line(
            r#"{"jsonrpc":"2.0","id":"abc","method":"initialize","params":{"protocolVersion":"1999-01-01"}}"#,
            &ctx(),
        )
        .unwrap();
        let v: Value = serde_json::from_str(&unknown).unwrap();
        assert_eq!(v["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(v["id"], "abc");
        let missing =
            handle_line(r#"{"jsonrpc":"2.0","id":2,"method":"initialize"}"#, &ctx()).unwrap();
        let v: Value = serde_json::from_str(&missing).unwrap();
        assert_eq!(v["result"]["protocolVersion"], "2025-06-18");
    }

    #[test]
    fn dispatch_edges() {
        // Notifications and malformed lines are dropped.
        assert!(handle_line(r#"{"jsonrpc":"2.0","method":"ping"}"#, &ctx()).is_none());
        assert!(handle_line("not json", &ctx()).is_none());
        assert!(handle_line("[1,2]", &ctx()).is_none());
        // Ping.
        let v: Value = serde_json::from_str(
            &handle_line(r#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#, &ctx()).unwrap(),
        )
        .unwrap();
        assert_eq!(v["result"], json!({}));
        // Unknown method.
        let v: Value = serde_json::from_str(
            &handle_line(r#"{"jsonrpc":"2.0","id":8,"method":"nope"}"#, &ctx()).unwrap(),
        )
        .unwrap();
        assert_eq!(v["error"]["code"], -32601);
        // Missing method field.
        let v: Value =
            serde_json::from_str(&handle_line(r#"{"jsonrpc":"2.0","id":9}"#, &ctx()).unwrap())
                .unwrap();
        assert_eq!(v["error"]["code"], -32601);
        // tools/list shape.
        let v: Value = serde_json::from_str(
            &handle_line(r#"{"jsonrpc":"2.0","id":10,"method":"tools/list"}"#, &ctx()).unwrap(),
        )
        .unwrap();
        let names: Vec<&str> = v["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert_eq!(names, vec!["run_in_snapshot", "checkpoint"]);
    }

    #[test]
    fn call_validation_errors() {
        let call = |args: Value| {
            let line = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"run_in_snapshot","arguments":args}}).to_string();
            let v: Value = serde_json::from_str(&handle_line(&line, &ctx()).unwrap()).unwrap();
            v
        };
        assert_eq!(call(json!({}))["error"]["code"], -32602, "missing command");
        assert_eq!(
            call(json!({"command": 42}))["error"]["code"],
            -32602,
            "typed command"
        );
        assert_eq!(
            call(json!({"command": "  "}))["error"]["code"],
            -32602,
            "blank command"
        );
        assert_eq!(
            call(json!({"command": "true", "apply": "yes"}))["error"]["code"],
            -32602,
            "typed apply"
        );
        assert_eq!(
            call(json!({"command": "true", "timeout_seconds": 1.5}))["error"]["code"],
            -32602,
            "float timeout"
        );
        assert_eq!(
            call(json!({"command": "true", "timeout_seconds": -5}))["error"]["code"],
            -32602,
            "negative timeout"
        );
        // Valid timeout takes the clamp path and executes (the
        // fake workspace does not exist, so this surfaces as a
        // tool result, not an RPC error).
        let v = call(json!({"command": "true", "timeout_seconds": 5}));
        assert_eq!(v["result"]["isError"], true, "{v}");
        // Missing arguments object defaults to {} then fails validation.
        let v: Value = serde_json::from_str(
            &handle_line(
                r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"run_in_snapshot"}}"#,
                &ctx(),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(v["error"]["code"], -32602, "{v}");
        // Unknown tool and malformed params envelope.
        let v: Value = serde_json::from_str(&handle_line(r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"bogus","arguments":{}}}"#, &ctx()).unwrap()).unwrap();
        assert_eq!(v["error"]["code"], -32602);
        let v: Value = serde_json::from_str(
            &handle_line(
                r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"arguments":{}}}"#,
                &ctx(),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(v["error"]["code"], -32602);
        let v: Value = serde_json::from_str(&handle_line(r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"run_in_snapshot","arguments":[]}}"#, &ctx()).unwrap()).unwrap();
        assert_eq!(v["error"]["code"], -32602);
        let v: Value = serde_json::from_str(
            &handle_line(r#"{"jsonrpc":"2.0","id":6,"method":"tools/call"}"#, &ctx()).unwrap(),
        )
        .unwrap();
        assert_eq!(v["error"]["code"], -32602);
    }

    #[test]
    fn checkpoint_validation_and_confirm_gate() {
        let call = |args: Value| {
            let line = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"checkpoint","arguments":args}}).to_string();
            let v: Value = serde_json::from_str(&handle_line(&line, &ctx()).unwrap()).unwrap();
            v
        };
        // Schema-level problems are JSON-RPC -32602 errors.
        let v = call(json!({"action": "explode"}));
        assert_eq!(v["error"]["code"], -32602, "{v}");
        let v = call(json!({}));
        assert_eq!(v["error"]["code"], -32602, "{v}");
        let v = call(json!({"action": "restore", "label": 42, "confirm": true}));
        assert_eq!(v["error"]["code"], -32602, "{v}");
        let v = call(json!({"action": "restore", "label": "x", "confirm": "yes"}));
        assert_eq!(v["error"]["code"], -32602, "{v}");
        let v = call(json!({"action": "restore", "confirm": true}));
        assert_eq!(v["error"]["code"], -32602, "{v}");
        // Restore without confirm never touches the store.
        let v = call(json!({"action": "restore", "label": "x"}));
        assert_eq!(v["result"]["isError"], true, "{v}");
        assert!(
            v["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("confirm"),
            "{v}"
        );
    }

    #[test]
    fn spawn_failure_surfaces_as_error() {
        let root = std::env::temp_dir().join(format!("dene-mcp-spawn-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("f.txt"), "x").unwrap();
        let err =
            run_snapshot_command(&root, "true", true, 5, "/nonexistent-shell-xyz").unwrap_err();
        assert!(err.contains("spawn failed"), "{err}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn arg_helpers() {
        assert_eq!(opt_label(&json!({})).unwrap(), None);
        assert_eq!(opt_label(&json!({"label": ""})).unwrap(), None);
        assert_eq!(
            opt_label(&json!({"label": "x"})).unwrap(),
            Some("x".to_string())
        );
        assert!(opt_label(&json!({"label": 1})).is_err());
        assert!(!opt_confirm(&json!({})).unwrap());
        assert!(opt_confirm(&json!({"confirm": true})).unwrap());
        assert!(opt_confirm(&json!({"confirm": 1})).is_err());
    }
}
