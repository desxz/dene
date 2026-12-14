#![allow(dead_code)] // shared by several test binaries, not all use every helper

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

pub struct Proj {
    pub dir: PathBuf,
    pub tmpdir: PathBuf,
}

impl Proj {
    pub fn new(name: &str) -> Proj {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let base = std::env::temp_dir().join(format!("denetest-{}-{name}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let dir = base.join("proj");
        let tmpdir = base.join("tmp");
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(&tmpdir).unwrap();
        Proj { dir, tmpdir }
    }
    pub fn write(&self, rel: &str, contents: &str) -> &Self {
        let p = self.dir.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, contents).unwrap();
        self
    }
    pub fn read(&self, rel: &str) -> Option<String> {
        fs::read_to_string(self.dir.join(rel)).ok()
    }
    pub fn exists(&self, rel: &str) -> bool {
        self.dir.join(rel).exists()
    }
    pub fn dene(&self, args: &[&str], stdin: &str) -> Output {
        let mut cmd = dene_command();
        cmd.args(args)
            .current_dir(&self.dir)
            .env("TMPDIR", &self.tmpdir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().unwrap();
        // dene may exit before reading stdin (usage errors, opt-out
        // hooks): a broken pipe here is expected, not a failure.
        let _ = child.stdin.as_mut().unwrap().write_all(stdin.as_bytes());
        drop(child.stdin.take());
        wait_timeout(child, 30)
    }
}

pub fn dene_env(p: &Proj, args: &[&str], envs: &[(&str, &str)], stdin: &str) -> Output {
    let mut cmd = dene_command();
    cmd.args(args)
        .current_dir(&p.dir)
        .env("TMPDIR", &p.tmpdir)
        .envs(envs.iter().map(|(k, v)| (*k, *v)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    // dene may exit before reading stdin (usage errors, opt-out
    // hooks): a broken pipe here is expected, not a failure.
    let _ = child.stdin.as_mut().unwrap().write_all(stdin.as_bytes());
    drop(child.stdin.take());
    wait_timeout(child, 30)
}

pub fn combined(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

pub fn wait_timeout(mut child: std::process::Child, secs: u64) -> Output {
    let start = std::time::Instant::now();
    loop {
        if child.try_wait().unwrap().is_some() {
            return child.wait_with_output().unwrap();
        }
        if start.elapsed().as_secs() > secs {
            let _ = child.kill();
            panic!("dene did not exit within {secs}s");
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

pub fn workspace_entries(tmpdir: &std::path::Path) -> Vec<PathBuf> {
    let root = tmpdir.join("dene_workspaces");
    fs::read_dir(root)
        .map(|rd| rd.filter_map(|e| e.ok()).map(|e| e.path()).collect())
        .unwrap_or_default()
}

pub fn wait_for_workspaces(tmpdir: &std::path::Path, min: usize, secs: u64) {
    let start = std::time::Instant::now();
    while start.elapsed().as_secs() < secs {
        if workspace_entries(tmpdir).len() >= min {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("expected at least {min} sandbox(es) within {secs}s");
}

pub fn send_sigint(pid: u32) {
    let status = Command::new("kill")
        .args(["-INT", &pid.to_string()])
        .status()
        .unwrap();
    assert!(status.success(), "kill -INT {pid} failed");
}

/// Command for the dene binary under test with ambient DENE_* knobs
/// stripped. Agent hooks export DENE_QUIET=1 (and friends) into
/// wrapped shells, so a `cargo test` launched from one would inherit
/// hook mode: run retention off, output silenced, assertions broken.
pub fn dene_command() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_dene"));
    for (key, _) in std::env::vars() {
        if key.starts_with("DENE_") || key == "SNAP_NO_OVERLAY" {
            cmd.env_remove(key);
        }
    }
    cmd
}

pub fn spawn_dene(p: &Proj, args: &[&str]) -> std::process::Child {
    dene_command()
        .args(args)
        .current_dir(&p.dir)
        .env("TMPDIR", &p.tmpdir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap()
}

pub fn running_as_root() -> bool {
    Command::new("id")
        .arg("-u")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "0")
        .unwrap_or(false)
}

#[cfg(unix)]
pub fn lock_dir(p: &Proj, rel: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(p.dir.join(rel), fs::Permissions::from_mode(0o000)).unwrap();
}

#[cfg(unix)]
pub fn unlock_dir(p: &Proj, rel: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(p.dir.join(rel), fs::Permissions::from_mode(0o755)).unwrap();
}
