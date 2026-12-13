//! OpenCode integration: install/show/uninstall of the TypeScript
//! plugin that delegates to `dene hook opencode`.
//!
//! Modelled on rtk's OpenCode plugin: a thin shim registers both the
//! OpenCode 2.x (`execute.before` via `setup`) and 1.x
//! (`tool.execute.before` via `server()`) entrypoints, resolves the
//! dene binary (PATH → $DENE_BIN → standard install dirs), probes
//! capability with `hook opencode --help`, appends dene's directory
//! to the shell PATH, and fails open on any error.

use std::fs;
use std::path::{Path, PathBuf};

use crate::agent::files;
use crate::runner::report_error;
use crate::ui;

/// The plugin shipped by `dene init --opencode`. All rewrite
/// decisions stay in the binary (`dene hook opencode`); this file
/// only adapts OpenCode's plugin protocol to it.
/// Single source of truth: the dogfooded plugin in this repo is
/// also the shipped plugin, so the two can never drift apart.
const PLUGIN_TS: &str = include_str!("../../.opencode/plugins/dene.ts");

pub(crate) fn config_dir(home: Option<&Path>, xdg: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    if let Some(x) = xdg.filter(|v| !v.is_empty()) {
        let p = PathBuf::from(x);
        if p.is_absolute() {
            return Some(p.join("opencode"));
        }
    }
    home.map(|h| h.join(".config/opencode"))
}

pub(crate) fn plugin_path(
    global: bool,
    cwd: &Path,
    home: Option<&Path>,
    xdg: Option<&std::ffi::OsStr>,
) -> Result<PathBuf, String> {
    if global {
        let base = config_dir(home, xdg)
            .ok_or("HOME is not set and XDG_CONFIG_HOME is not set; cannot resolve the OpenCode config directory")?;
        Ok(base.join("plugins/dene.ts"))
    } else {
        Ok(cwd.join(".opencode/plugins/dene.ts"))
    }
}

fn parse_opencode_version(output: &str) -> Option<(u32, u32, u32)> {
    let start = output.find(|c: char| c.is_ascii_digit())?;
    let slice = &output[start..];
    let end = slice
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(slice.len());
    let mut parts = slice[..end].split('.');
    let major: u32 = parts.next()?.parse().ok()?;
    let minor: u32 = parts.next()?.parse().ok()?;
    let patch: u32 = parts.next()?.parse().ok()?;
    Some((major, minor, patch))
}

fn opencode_supported(version: (u32, u32, u32)) -> bool {
    version >= (1, 18, 29)
}

fn find_in_path(name: &str, path_var: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    let dirs = path_var?;
    std::env::split_paths(dirs)
        .map(|dir| dir.join(name))
        .find(|cand| cand.exists())
}

fn detect_opencode_version() -> Option<(u32, u32, u32)> {
    let bin = find_in_path("opencode", std::env::var_os("PATH").as_deref())?;
    version_of_binary(&bin)
}

fn version_of_binary(bin: &Path) -> Option<(u32, u32, u32)> {
    let out = std::process::Command::new(bin)
        .arg("--version")
        .output()
        .ok()?;
    parse_opencode_version(&String::from_utf8_lossy(&out.stdout))
}

pub(crate) fn plugin_hook_present(path: &Path) -> bool {
    fs::read_to_string(path)
        .map(|c| c.contains("\"hook\", \"opencode\""))
        .unwrap_or(false)
}

pub(crate) fn install(path: &Path, guard_root: Option<&Path>) -> i32 {
    if guard_root.is_some_and(|root| files::symlinked_below(path, root)) {
        return report_error(
            "init",
            false,
            1,
            format!(
                "refusing to install the plugin through a symlinked {}",
                path.display()
            ),
        );
    }
    if let Some(v) = detect_opencode_version()
        && !opencode_supported(v)
    {
        return report_error(
            "init",
            false,
            1,
            format!(
                "OpenCode {}.{}.{} is too old: the dene plugin needs >= 1.18.29",
                v.0, v.1, v.2
            ),
        );
    }
    let existing = match fs::read_to_string(path) {
        Ok(c) => Some(c),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            return report_error(
                "init",
                false,
                1,
                format!("cannot read {}: {e}", path.display()),
            );
        }
    };
    match existing {
        Some(content) if content.trim() == PLUGIN_TS.trim() => {
            println!(
                "dene: OpenCode plugin already installed at {}",
                path.display()
            );
            0
        }
        Some(_) => report_error(
            "init",
            false,
            1,
            format!(
                "refusing to overwrite modified plugin file at {}",
                path.display()
            ),
        ),
        None => match files::write_text_file(path, PLUGIN_TS) {
            Ok(()) => {
                println!(
                    "{} dene: installed OpenCode plugin in {}",
                    ui::green("✔"),
                    path.display()
                );
                0
            }
            Err(m) => report_error("init", false, 1, m),
        },
    }
}

pub(crate) fn uninstall(path: &Path) -> i32 {
    match fs::read_to_string(path) {
        Ok(content) if content.trim() == PLUGIN_TS.trim() => {
            match fs::remove_file(path)
                .map_err(|e| format!("cannot remove {}: {e}", path.display()))
            {
                Ok(()) => {
                    println!(
                        "{} dene: removed OpenCode plugin from {}",
                        ui::green("✔"),
                        path.display()
                    );
                    0
                }
                Err(m) => report_error("init", false, 1, m),
            }
        }
        Ok(_) => {
            println!(
                "dene: OpenCode plugin file was modified; leaving it in place at {}",
                path.display()
            );
            0
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            println!("dene: no OpenCode plugin found at {}", path.display());
            0
        }
        Err(e) => report_error(
            "init",
            false,
            1,
            format!("cannot read {}: {e}", path.display()),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opencode_paths_and_version_helpers() {
        let home = Path::new("/home/u");
        assert_eq!(
            config_dir(Some(home), Some(std::ffi::OsStr::new("/xdg"))).unwrap(),
            Path::new("/xdg/opencode")
        );
        assert_eq!(
            config_dir(Some(home), Some(std::ffi::OsStr::new("relative"))).unwrap(),
            Path::new("/home/u/.config/opencode")
        );
        assert_eq!(
            config_dir(Some(home), Some(std::ffi::OsStr::new(""))).unwrap(),
            Path::new("/home/u/.config/opencode")
        );
        assert_eq!(
            config_dir(Some(home), None).unwrap(),
            Path::new("/home/u/.config/opencode")
        );
        assert_eq!(config_dir(None, None), None);
        let cwd = Path::new("/work/proj");
        assert_eq!(
            plugin_path(false, cwd, Some(home), None).unwrap(),
            Path::new("/work/proj/.opencode/plugins/dene.ts")
        );
        assert_eq!(
            plugin_path(true, cwd, Some(home), None).unwrap(),
            Path::new("/home/u/.config/opencode/plugins/dene.ts")
        );
        assert!(plugin_path(true, cwd, None, None).is_err());

        assert_eq!(parse_opencode_version("opencode v2.5.1"), Some((2, 5, 1)));
        assert_eq!(parse_opencode_version("1.18.29"), Some((1, 18, 29)));
        assert_eq!(parse_opencode_version("garbage"), None);
        assert_eq!(parse_opencode_version("1.2"), None);
        assert!(!opencode_supported((1, 18, 28)));
        assert!(opencode_supported((1, 18, 29)));
        assert!(opencode_supported((2, 0, 0)));
    }

    #[cfg(unix)]
    #[test]
    fn version_of_binary_runs_and_parses() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("dene-ocver-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let script = root.join("opencode");
        fs::write(&script, "#!/bin/sh\necho 'opencode v1.19.2'\n").unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(version_of_binary(&script), Some((1, 19, 2)));
        assert_eq!(version_of_binary(&root.join("missing")), None);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn find_in_path_searches_in_order() {
        let root = std::env::temp_dir().join(format!("dene-findpath-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("a")).unwrap();
        fs::create_dir_all(root.join("b")).unwrap();
        fs::write(root.join("b/opencode"), "#!/bin/sh\n").unwrap();
        let path = std::env::join_paths([root.join("a"), root.join("b")]).unwrap();
        assert_eq!(
            find_in_path("opencode", Some(path.as_os_str())),
            Some(root.join("b/opencode"))
        );
        assert_eq!(find_in_path("opencode", None), None);
        assert_eq!(find_in_path("missing-tool", Some(path.as_os_str())), None);
        let _ = fs::remove_dir_all(&root);
    }
}
