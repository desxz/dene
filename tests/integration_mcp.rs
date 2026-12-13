#![cfg(unix)]

mod common;

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use common::{Proj, combined, send_sigint, wait_timeout};

struct Mcp {
    child: Child,
    stdin: ChildStdin,
    reader: BufReader<ChildStdout>,
}

impl Mcp {
    fn spawn(p: &Proj) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_dene"))
            .arg("mcp")
            .current_dir(&p.dir)
            .env("TMPDIR", &p.tmpdir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        Mcp {
            child,
            stdin,
            reader: BufReader::new(stdout),
        }
    }

    fn send(&mut self, line: &str) {
        writeln!(self.stdin, "{line}").unwrap();
        self.stdin.flush().unwrap();
    }

    fn call(&mut self, id: u32, method: &str, params: serde_json::Value) -> serde_json::Value {
        self.send(
            &serde_json::json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
                .to_string(),
        );
        self.read_response()
    }

    fn read_response(&mut self) -> serde_json::Value {
        let mut line = String::new();
        let n = self.reader.read_line(&mut line).unwrap();
        assert!(n > 0, "mcp server closed stdout unexpectedly");
        serde_json::from_str(&line).unwrap_or_else(|e| panic!("invalid response {line:?}: {e}"))
    }

    fn initialize(&mut self) -> serde_json::Value {
        let resp = self.call(
            1,
            "initialize",
            serde_json::json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "dene-test", "version": "0"}
            }),
        );
        self.send(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
        resp
    }

    fn tool(&mut self, id: u32, name: &str, arguments: serde_json::Value) -> serde_json::Value {
        self.call(
            id,
            "tools/call",
            serde_json::json!({"name": name, "arguments": arguments}),
        )
    }

    fn finish(self) {
        drop(self.stdin);
        let _ = wait_timeout(self.child, 10);
    }
}

fn payload_of(result: &serde_json::Value) -> serde_json::Value {
    let text = result["content"][0]["text"].as_str().expect("text content");
    serde_json::from_str(text).unwrap_or_else(|_| panic!("payload not json: {text}"))
}

#[test]
fn mcp_session_happy_path() {
    let p = Proj::new("mcp-session");
    p.write("f.txt", "before\n");
    let mut mcp = Mcp::spawn(&p);

    let init = mcp.initialize();
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(init["result"]["serverInfo"]["name"], "dene");
    assert_eq!(init["result"]["capabilities"]["tools"]["listChanged"], true);

    let list = mcp.call(2, "tools/list", serde_json::json!({}));
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert_eq!(names, vec!["run_in_snapshot", "checkpoint"], "{list}");
    let run_tool = &list["result"]["tools"][0];
    assert_eq!(
        run_tool["inputSchema"]["required"],
        serde_json::json!(["command"])
    );

    // Successful run applies by default.
    let resp = mcp.tool(
        3,
        "run_in_snapshot",
        serde_json::json!({"command": "printf made > made.txt"}),
    );
    assert_eq!(resp["result"]["isError"], false, "{resp}");
    let payload = payload_of(&resp["result"]);
    assert_eq!(payload["applied"], true, "{payload}");
    assert_eq!(payload["exit_code"], 0);
    assert_eq!(p.read("made.txt").as_deref(), Some("made"));

    // Failing run discards (file never lands) and reports error.
    let resp = mcp.tool(
        4,
        "run_in_snapshot",
        serde_json::json!({"command": "printf lost > lost.txt; exit 3"}),
    );
    assert_eq!(resp["result"]["isError"], true, "{resp}");
    let payload = payload_of(&resp["result"]);
    assert_eq!(payload["exit_code"], 3);
    assert_eq!(payload["applied"], false);
    assert!(!p.exists("lost.txt"));

    // apply=false discards even on success.
    let resp = mcp.tool(
        5,
        "run_in_snapshot",
        serde_json::json!({"command": "printf dry > dry.txt", "apply": false}),
    );
    assert_eq!(resp["result"]["isError"], false, "{resp}");
    assert!(!p.exists("dry.txt"));

    // The applied run retained exactly one run- checkpoint.
    let resp = mcp.tool(6, "checkpoint", serde_json::json!({"action": "list"}));
    let payload = payload_of(&resp["result"]);
    let run_labels: Vec<&str> = payload["checkpoints"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["label"].as_str())
        .filter(|l| l.starts_with("run-"))
        .collect();
    assert_eq!(run_labels.len(), 1, "{payload}");
    assert_eq!(resp["result"]["isError"], false);

    mcp.finish();
}

#[test]
fn mcp_checkpoint_tools_flow() {
    let p = Proj::new("mcp-checkpoint");
    p.write("f.txt", "v1\n");
    let mut mcp = Mcp::spawn(&p);
    mcp.initialize();

    let resp = mcp.tool(
        2,
        "checkpoint",
        serde_json::json!({"action": "create", "label": "mcp1"}),
    );
    assert_eq!(resp["result"]["isError"], false, "{resp}");
    assert_eq!(payload_of(&resp["result"])["label"], "mcp1");

    p.write("f.txt", "v2\n");
    let resp = mcp.tool(
        3,
        "checkpoint",
        serde_json::json!({"action": "status", "label": "mcp1"}),
    );
    let payload = payload_of(&resp["result"]);
    assert_eq!(
        payload["modified"],
        serde_json::json!(["f.txt"]),
        "{payload}"
    );

    // Restore without confirm is a semantic error, nothing changes.
    let resp = mcp.tool(
        4,
        "checkpoint",
        serde_json::json!({"action": "restore", "label": "mcp1"}),
    );
    assert_eq!(resp["result"]["isError"], true, "{resp}");
    assert_eq!(p.read("f.txt").as_deref(), Some("v2\n"));

    let resp = mcp.tool(
        5,
        "checkpoint",
        serde_json::json!({"action": "restore", "label": "mcp1", "confirm": true}),
    );
    assert_eq!(resp["result"]["isError"], false, "{resp}");
    assert_eq!(p.read("f.txt").as_deref(), Some("v1\n"));

    let resp = mcp.tool(6, "checkpoint", serde_json::json!({"action": "list"}));
    let payload = payload_of(&resp["result"]);
    assert_eq!(payload["checkpoints"][0]["label"], "mcp1", "{payload}");

    let resp = mcp.tool(
        7,
        "checkpoint",
        serde_json::json!({"action": "drop", "label": "mcp1"}),
    );
    assert_eq!(payload_of(&resp["result"])["dropped"], true);
    mcp.finish();
}

#[test]
fn mcp_snapshot_failure_after_workspace_deleted() {
    let p = Proj::new("mcp-ws-gone");
    let mut mcp = Mcp::spawn(&p);
    mcp.initialize();
    fs::remove_dir_all(&p.dir).unwrap();
    let resp = mcp.tool(2, "run_in_snapshot", serde_json::json!({"command": "true"}));
    assert_eq!(resp["result"]["isError"], true, "{resp}");
    let payload = payload_of(&resp["result"]);
    assert_eq!(payload["applied"], false);
    assert!(
        payload["error"]
            .as_str()
            .unwrap()
            .contains("snapshot failed"),
        "{payload}"
    );
    mcp.finish();
}

#[cfg(unix)]
#[test]
fn mcp_sandbox_deleted_mid_run_reports_integrity_failure() {
    let p = Proj::new("mcp-self-delete");
    p.write("f.txt", "x\n");
    let mut mcp = Mcp::spawn(&p);
    mcp.initialize();
    let resp = mcp.tool(
        2,
        "run_in_snapshot",
        serde_json::json!({"command": "cd .. && rm -rf dene-*"}),
    );
    assert_eq!(resp["result"]["isError"], true, "{resp}");
    let payload = payload_of(&resp["result"]);
    assert_eq!(payload["exit_code"], 1, "{payload}");
    let failures = payload["failures"].as_array().unwrap();
    assert!(
        failures
            .iter()
            .any(|f| f.as_str().unwrap().contains("integrity")),
        "{payload}"
    );
    mcp.finish();
}

#[test]
fn mcp_sigint_exits_server() {
    let p = Proj::new("mcp-sigint");
    let mut mcp = Mcp::spawn(&p);
    mcp.initialize();
    send_sigint(mcp.child.id());
    let out = wait_timeout(mcp.child, 10);
    assert!(
        out.status.success() || out.status.code() == Some(0),
        "{}",
        combined(&out)
    );
}

#[test]
fn mcp_oversized_line_skipped_then_ping_answers() {
    let p = Proj::new("mcp-oversized");
    let mut mcp = Mcp::spawn(&p);
    // The server drains concurrently, so a plain blocking write
    // of the oversized line completes; it must be skipped whole
    // and the following ping answered normally.
    let big = "x".repeat(1_100_000);
    mcp.send(&big);
    let resp = mcp.call(9, "ping", serde_json::json!({}));
    assert_eq!(resp["id"], 9, "{resp}");
    mcp.finish();
}

#[cfg(unix)]
#[test]
fn mcp_partial_apply_failure_reports_failures() {
    use std::os::unix::fs::PermissionsExt;
    if common::running_as_root() {
        return;
    }
    let p = Proj::new("mcp-partial-apply");
    p.write("sub/f.txt", "v1\n");
    let mut mcp = Mcp::spawn(&p);
    mcp.initialize();
    // Real subdir becomes read-only: the sandbox copy stays
    // writable, but applying the change back must fail per-file.
    fs::set_permissions(p.dir.join("sub"), fs::Permissions::from_mode(0o500)).unwrap();
    let resp = mcp.tool(
        2,
        "run_in_snapshot",
        serde_json::json!({"command": "printf v2 > sub/f.txt"}),
    );
    fs::set_permissions(p.dir.join("sub"), fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(resp["result"]["isError"], true, "{resp}");
    let payload = payload_of(&resp["result"]);
    assert_eq!(payload["exit_code"], 1, "{payload}");
    assert_eq!(payload["applied"], false, "{payload}");
    let failures = payload["failures"].as_array().unwrap();
    assert!(
        failures
            .iter()
            .any(|f| f.as_str().unwrap().contains("f.txt")),
        "{payload}"
    );
    mcp.finish();
}

#[test]
fn mcp_checkpoint_error_paths() {
    let p = Proj::new("mcp-ckpt-errors");
    p.write("f.txt", "x\n");
    let mut mcp = Mcp::spawn(&p);
    mcp.initialize();
    // Status without a label resolves the latest; none exists yet.
    let resp = mcp.tool(1, "checkpoint", serde_json::json!({"action": "status"}));
    assert_eq!(resp["result"]["isError"], true, "{resp}");
    assert!(
        resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("no checkpoints"),
        "{resp}"
    );
    let create = |mcp: &mut Mcp, id: u32| {
        mcp.tool(
            id,
            "checkpoint",
            serde_json::json!({"action": "create", "label": "dup"}),
        )
    };
    assert_eq!(create(&mut mcp, 2)["result"]["isError"], false);
    let resp = create(&mut mcp, 3);
    assert_eq!(resp["result"]["isError"], true, "{resp}");
    assert!(
        resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("already exists"),
        "{resp}"
    );
    for (id, args) in [
        (4, serde_json::json!({"action": "status", "label": "nope"})),
        (
            5,
            serde_json::json!({"action": "restore", "label": "nope", "confirm": true}),
        ),
        (6, serde_json::json!({"action": "drop", "label": "nope"})),
    ] {
        let resp = mcp.tool(id, "checkpoint", args);
        assert_eq!(resp["result"]["isError"], true, "{resp}");
        assert!(
            resp["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("no checkpoint named"),
            "{resp}"
        );
    }
    mcp.finish();
}

#[test]
fn mcp_checkpoint_store_broken() {
    let p = Proj::new("mcp-store-broken");
    fs::write(p.tmpdir.join("dene_workspaces"), "not a dir").unwrap();
    let mut mcp = Mcp::spawn(&p);
    mcp.initialize();
    let resp = mcp.tool(2, "checkpoint", serde_json::json!({"action": "list"}));
    assert_eq!(resp["result"]["isError"], true, "{resp}");
    assert!(
        resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("checkpoint store"),
        "{resp}"
    );
    mcp.finish();
}
