pub mod ci_condition;
pub mod ci_yaml;
pub mod hammer;
pub mod single;

use std::ffi::OsString;
use std::io::Read;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Every running child process. The signal handler forwards SIGINT to all
/// of them; a guard removes the pid when the child is reaped. Working on
/// the whole list (not one slot) is what lets `hammer` stop all workers.
static ACTIVE_PIDS: Mutex<Vec<i32>> = Mutex::new(Vec::new());

/// Set when `hammer --fail-fast` gives up: any child spawned from then
/// on is killed at registration too. Without this, a worker that was
/// still snapshotting when its peer failed starts its command after
/// the interrupt and runs it to completion (or forever).
static CANCELLED: AtomicBool = AtomicBool::new(false);

/// Cancel every child: kill the live ones now and refuse to let late
/// ones run (registered children are killed immediately).
pub fn cancel_children() {
    CANCELLED.store(true, Ordering::SeqCst);
    interrupt_children();
}

struct ChildRegistration(i32);

/// Lock the active-pid list; a poisoned lock is recovered, never fatal.
fn lock_active() -> std::sync::MutexGuard<'static, Vec<i32>> {
    ACTIVE_PIDS.lock().unwrap_or_else(|e| e.into_inner())
}

impl Drop for ChildRegistration {
    fn drop(&mut self) {
        lock_active().retain(|&pid| pid != self.0);
    }
}

/// Signal the child's whole process group (negative pid). The
/// child leads its own group (see `build_command`'s `pre_exec`), so
/// this reaches grandchildren a direct-pid signal would miss.
/// Falls back to the direct pid when the group does not exist
/// (yet): a just-spawned child may not have run `setpgid` yet.
#[cfg(unix)]
fn signal_group(pid: i32, sig: i32) {
    if unsafe { libc::kill(-pid, sig) } != 0 {
        unsafe { libc::kill(pid, sig) };
    }
}

#[cfg(unix)]
fn kill_pid(pid: i32) {
    signal_group(pid, libc::SIGINT);
}

/// Windows has no signal-to-process primitive in `libc`; interrupt
/// handling there degrades to the INTERRUPTED flag checks between
/// runs (a running child finishes or is reaped by wait paths).
#[cfg(not(unix))]
fn kill_pid(_pid: i32) {}

fn register_child(pid: u32) -> ChildRegistration {
    lock_active().push(pid as i32);
    // The signal (or a fail-fast cancellation) may have arrived
    // before this child was spawned (e.g. during a slow snapshot):
    // interrupt it immediately.
    if crate::INTERRUPTED.load(Ordering::SeqCst) || CANCELLED.load(Ordering::SeqCst) {
        kill_pid(pid as i32);
    }
    ChildRegistration(pid as i32)
}

/// Workspace root: the process cwd, or "." if it was deleted under us
/// (snapshot creation will then fail with a proper error downstream).
pub fn current_workspace() -> std::path::PathBuf {
    std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."))
}

/// Called from the signal handler: interrupt every live child.
/// try_lock, never lock: if the interrupted thread happens to hold the
/// list lock, waiting here could deadlock inside signal context. The
/// interrupted flag is still set, and workers re-check it between runs.
pub fn interrupt_children() {
    let _ = ACTIVE_PIDS.try_lock().map(|pids| {
        for &pid in pids.iter() {
            kill_pid(pid);
        }
    });
}

pub fn exit_code(status: ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        // A status with no exit code was terminated by a signal.
        128 + status.signal().unwrap_or(0)
    }
    #[cfg(not(unix))]
    {
        1
    }
}

/// Environment for a sandboxed command: share the real build cache.
/// With bypass on, CARGO_TARGET_DIR points at the original target/;
/// with bypass off, it points inside the sandbox unless the user set it.
pub fn command_env(source: &Path, sandbox: &Path, bypass: bool) -> Vec<(OsString, OsString)> {
    let Some(target) = crate::cache_bypass::cargo_target_dir(source) else {
        return Vec::new();
    };
    if std::env::var_os("CARGO_TARGET_DIR").is_some() {
        return Vec::new();
    }
    let value = if bypass {
        target
    } else {
        sandbox.join("target")
    };
    vec![(OsString::from("CARGO_TARGET_DIR"), value.into_os_string())]
}

/// A single argument that looks like a shell snippet ("make && make test")
/// is executed via `sh -c`; otherwise argv is executed directly.
fn resolve_command(command: &[String], cwd: &Path) -> (String, Vec<String>) {
    if command.len() == 1 {
        let only = &command[0];
        let looks_like_shell = only.contains(|c: char| {
            c == ' ' || c == '\t' || matches!(c, ';' | '|' | '&' | '>' | '<' | '`')
        });
        let is_existing_path = cwd.join(only).exists() || Path::new(only).exists();
        if looks_like_shell && !is_existing_path {
            return (
                default_shell().to_string(),
                vec!["-c".to_string(), only.clone()],
            );
        }
    }
    (command[0].clone(), command[1..].to_vec())
}

/// macOS network isolation via sandbox-exec: deny inbound and
/// outbound connections (loopback included) for the child only.
#[cfg(target_os = "macos")]
fn wrap_platform(program: String, args: Vec<String>) -> (String, Vec<String>) {
    let profile = "(version 1)(allow default)(deny network-outbound)(deny network-inbound)";
    let mut wrapped = vec!["-p".to_string(), profile.to_string(), program];
    wrapped.extend(args);
    ("sandbox-exec".to_string(), wrapped)
}

/// Linux network isolation via a rootless network namespace
/// (`unshare -Urn`): the child gets a private loopback that is
/// down, so no interface (not even loopback) is reachable.
#[cfg(target_os = "linux")]
fn wrap_platform(program: String, args: Vec<String>) -> (String, Vec<String>) {
    let mut wrapped = vec!["-Urn".to_string(), program];
    wrapped.extend(args);
    ("unshare".to_string(), wrapped)
}

/// No isolation primitive on this platform: --no-network is a
/// documented no-op (the flag still parses everywhere).
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn wrap_platform(program: String, args: Vec<String>) -> (String, Vec<String>) {
    (program, args)
}

fn wrap_no_network(program: String, args: Vec<String>, no_network: bool) -> (String, Vec<String>) {
    if no_network {
        wrap_platform(program, args)
    } else {
        (program, args)
    }
}

/// Shell used for shell snippets and ci's default: absolute on
/// unix, resolved via PATH on Windows (Git Bash's `sh`).
pub(crate) fn default_shell() -> &'static str {
    #[cfg(unix)]
    {
        "/bin/sh"
    }
    #[cfg(not(unix))]
    {
        "sh"
    }
}

fn build_command(
    command: &[String],
    cwd: &Path,
    env: &[(OsString, OsString)],
    no_network: bool,
) -> Command {
    let (program, args) = resolve_command(command, cwd);
    let (program, args) = wrap_no_network(program, args, no_network);
    let mut cmd = Command::new(&program);
    cmd.args(&args).current_dir(cwd).envs(env.iter().cloned());
    // Own process group: timeout/interrupt must reach the whole
    // tree (shell scripts spawn compilers, servers, watchers), not
    // just the direct child. One line on purpose: the closure body
    // runs post-fork/pre-exec where coverage counters cannot follow
    // (they die at execve), so the statement must share its line
    // with the registration the parent executes.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        #[rustfmt::skip]
        unsafe { cmd.pre_exec(|| { libc::setpgid(0, 0); Ok(()) }) };
    }
    cmd
}

/// Timeout escalation for unix children: SIGTERM to the process
/// group, a short grace for cleanup, then SIGKILL. Returns the
/// exit status when the child dies within the grace period.
#[cfg(unix)]
fn terminate_child_group(child: &mut std::process::Child) -> std::io::Result<Option<ExitStatus>> {
    signal_group(child.id() as i32, libc::SIGTERM);
    let grace = Instant::now() + Duration::from_millis(250);
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if Instant::now() >= grace {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    signal_group(child.id() as i32, libc::SIGKILL);
    Ok(None)
}

/// Wait for the child; with a timeout, poll so we can kill it.
/// Returns (status, timed_out).
fn wait_child(
    child: &mut std::process::Child,
    timeout: Option<Duration>,
) -> std::io::Result<(ExitStatus, bool)> {
    let Some(timeout) = timeout else {
        // No timeout: a real blocking wait, no polling wake-ups.
        return Ok((child.wait()?, false));
    };
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok((status, false));
        }
        if Instant::now() >= deadline {
            #[cfg(unix)]
            if let Some(status) = terminate_child_group(child)? {
                return Ok((status, true));
            }
            #[cfg(not(unix))]
            let _ = child.kill();
            return Ok((child.wait()?, true));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Run inheriting stdin/stdout/stderr (interactive commands work).
pub fn run_inherit(
    command: &[String],
    cwd: &Path,
    env: &[(OsString, OsString)],
    timeout: Option<Duration>,
    no_network: bool,
) -> std::io::Result<ExitStatus> {
    let mut child = build_command(command, cwd, env, no_network).spawn()?;
    let _registration = register_child(child.id());
    let (status, _timed_out) = wait_child(&mut child, timeout)?;
    Ok(status)
}

pub struct Captured {
    pub status: ExitStatus,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

/// Keep the tail of each stream: failure diagnostics live at the end,
/// and a noisy suite cannot exhaust memory.
pub const CAPTURE_LIMIT: usize = 64 * 1024;

struct CappedReader {
    buf: Arc<Mutex<Vec<u8>>>,
    truncated: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

fn spawn_capped_reader(mut pipe: impl Read + Send + 'static) -> CappedReader {
    let buf = Arc::new(Mutex::new(Vec::new()));
    let truncated = Arc::new(AtomicBool::new(false));
    let thread_buf = buf.clone();
    let thread_truncated = truncated.clone();
    let handle = std::thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let mut kept = thread_buf.lock().unwrap_or_else(|e| e.into_inner());
                    kept.extend_from_slice(&chunk[..n]);
                    if kept.len() > CAPTURE_LIMIT {
                        let cut = kept.len() - CAPTURE_LIMIT;
                        kept.drain(..cut);
                        thread_truncated.store(true, Ordering::SeqCst);
                    }
                }
            }
        }
    });
    CappedReader {
        buf,
        truncated,
        handle: Some(handle),
    }
}

impl CappedReader {
    fn render(&self) -> String {
        let kept = self.buf.lock().unwrap_or_else(|e| e.into_inner());
        let mut text = String::from_utf8_lossy(&kept).into_owned();
        if self.truncated.load(Ordering::SeqCst) {
            text.insert_str(0, "[... output truncated, showing last 64 KiB ...]\n");
        }
        text
    }

    /// Current contents without waiting for EOF (used after a timeout
    /// kill, when a grandchild may still be holding the pipe open).
    fn snapshot(&self) -> String {
        self.render()
    }

    fn finish(mut self) -> String {
        let _ = self.handle.take().map(|handle| handle.join());
        self.render()
    }
}

/// Run capturing output into bounded memory (hammer mode).
pub fn run_capture(
    command: &[String],
    cwd: &Path,
    env: &[(OsString, OsString)],
    timeout: Option<Duration>,
    no_network: bool,
) -> std::io::Result<Captured> {
    let mut cmd = build_command(command, cwd, env, no_network);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn()?;
    let _registration = register_child(child.id());
    let out = child.stdout.take().map(spawn_capped_reader);
    let err = child.stderr.take().map(spawn_capped_reader);
    let (status, timed_out) = wait_child(&mut child, timeout)?;
    let (stdout, stderr) = if timed_out {
        (
            out.map_or_else(String::new, |r| r.snapshot()),
            err.map_or_else(String::new, |r| r.snapshot()),
        )
    } else {
        (
            out.map_or_else(String::new, CappedReader::finish),
            err.map_or_else(String::new, CappedReader::finish),
        )
    };
    Ok(Captured {
        status,
        stdout,
        stderr,
        timed_out,
    })
}

/// Run a shell snippet inheriting the terminal (ci steps, dene shells).
pub fn run_shell_inherit(
    script: &str,
    program: &str,
    cwd: &Path,
    env: &[(OsString, OsString)],
    timeout: Option<Duration>,
    no_network: bool,
) -> std::io::Result<ExitStatus> {
    run_inherit(
        &[program.to_string(), "-c".to_string(), script.to_string()],
        cwd,
        env,
        timeout,
        no_network,
    )
}

/// Same, but captured: used by `ci --json` so stdout stays pure JSON.
pub fn run_shell_capture(
    script: &str,
    program: &str,
    cwd: &Path,
    env: &[(OsString, OsString)],
    timeout: Option<Duration>,
    no_network: bool,
) -> std::io::Result<Captured> {
    run_capture(
        &[program.to_string(), "-c".to_string(), script.to_string()],
        cwd,
        env,
        timeout,
        no_network,
    )
}

/// Apply a diff and report every file that could not be written.
/// Returns the failure details (path: reason) for machine output.
pub fn apply_and_report(
    modified: &Path,
    target: &Path,
    report: &crate::diff_engine::DiffReport,
) -> Vec<String> {
    let failures = crate::diff_engine::apply_diff(modified, target, report);
    for (rel, reason) in &failures {
        eprintln!(
            "{} Failed to apply {}: {reason}",
            crate::ui::red("✖"),
            rel.display()
        );
    }
    failures
        .into_iter()
        .map(|(rel, reason)| format!("{}: {reason}", rel.display()))
        .collect()
}

/// The shared JSON envelope core (`schema_version: 1`) every
/// command's `--json` output starts from; callers insert their
/// command-specific fields. One site owns the version literal.
pub(crate) fn envelope_map(
    command: &str,
    success: bool,
    exit_code: i32,
) -> serde_json::Map<String, serde_json::Value> {
    let mut map = serde_json::Map::new();
    map.insert("command".to_string(), command.into());
    map.insert("schema_version".to_string(), 1.into());
    map.insert("success".to_string(), success.into());
    map.insert("exit_code".to_string(), exit_code.into());
    map
}

/// Merge a diff report's fields into an envelope object.
pub(crate) fn merge_report(
    envelope: &mut serde_json::Value,
    report: &crate::diff_engine::DiffReport,
) {
    let obj = envelope.as_object_mut().unwrap();
    for (k, v) in report.to_json().as_object().unwrap() {
        obj.insert(k.clone(), v.clone());
    }
}

/// Early-exit error that still honours the --json contract: agents get
/// the same envelope, humans get the usual red line on stderr.
pub fn report_error(command: &str, json: bool, code: i32, message: impl std::fmt::Display) -> i32 {
    if json {
        let mut value = serde_json::Value::Object(envelope_map(command, false, code));
        value
            .as_object_mut()
            .unwrap()
            .insert("error".to_string(), message.to_string().into());
        println!("{value}");
    } else {
        eprintln!("{} dene: {message}", crate::ui::red("✖"));
    }
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn no_network_wraps_the_launcher() {
        let cmd = build_command(&["echo".to_string()], Path::new("."), &[], true);
        let program = cmd.get_program().to_string_lossy().into_owned();
        #[cfg(target_os = "macos")]
        assert_eq!(program, "sandbox-exec");
        #[cfg(target_os = "linux")]
        assert_eq!(program, "unshare");
        let plain = build_command(&["echo".to_string()], Path::new("."), &[], false);
        assert_eq!(plain.get_program().to_string_lossy(), "echo");
    }

    #[cfg(unix)]
    #[test]
    fn register_child_kills_when_already_interrupted() {
        crate::INTERRUPTED.store(true, Ordering::SeqCst);
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let _registration = register_child(child.id());
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut exited = false;
        while Instant::now() < deadline && !exited {
            std::thread::sleep(Duration::from_millis(10));
            exited = child.try_wait().unwrap().is_some();
        }
        crate::INTERRUPTED.store(false, Ordering::SeqCst);
        let _ = child.wait();
        assert!(
            exited,
            "pre-interrupted child must be killed at registration"
        );
    }

    #[cfg(unix)]
    #[test]
    fn cancel_children_kills_late_registered_child() {
        cancel_children();
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let _registration = register_child(child.id());
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut exited = false;
        while Instant::now() < deadline && !exited {
            std::thread::sleep(Duration::from_millis(10));
            exited = child.try_wait().unwrap().is_some();
        }
        let _ = child.wait();
        assert!(
            exited,
            "child registered after cancel_children must be killed"
        );
    }

    #[test]
    fn command_env_matrix() {
        let root = std::env::temp_dir().join(format!("dene-cmdenv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("plain")).unwrap();
        std::fs::create_dir_all(root.join("rustproj")).unwrap();
        std::fs::write(root.join("rustproj/Cargo.toml"), "[package]\n").unwrap();
        let sandbox = root.join("sandbox");

        unsafe { std::env::remove_var("CARGO_TARGET_DIR") };
        assert!(command_env(&root.join("plain"), &sandbox, true).is_empty());
        let bypassed = command_env(&root.join("rustproj"), &sandbox, true);
        assert_eq!(
            bypassed[0].1,
            root.join("rustproj").join("target").into_os_string()
        );
        let isolated = command_env(&root.join("rustproj"), &sandbox, false);
        assert_eq!(isolated[0].1, sandbox.join("target").into_os_string());

        unsafe { std::env::set_var("CARGO_TARGET_DIR", "/already/set") };
        assert!(command_env(&root.join("rustproj"), &sandbox, true).is_empty());
        unsafe { std::env::remove_var("CARGO_TARGET_DIR") };
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn small_output_is_kept_whole() {
        let text = spawn_capped_reader(std::io::Cursor::new(b"hello\n".to_vec())).finish();
        assert_eq!(text, "hello\n");
    }

    #[test]
    fn huge_output_keeps_the_tail_and_warns() {
        let mut input = vec![b'x'; CAPTURE_LIMIT];
        input.extend_from_slice(b"THE-END");
        let text = spawn_capped_reader(std::io::Cursor::new(input)).finish();
        assert!(text.starts_with("[... output truncated"), "{text:.60}");
        assert!(text.ends_with("THE-END"), "{text:?}");
        assert_eq!(
            text.len(),
            "[... output truncated, showing last 64 KiB ...]\n".len() + CAPTURE_LIMIT
        );
    }
}
