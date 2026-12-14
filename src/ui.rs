use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

fn styled(code: &str, text: &str, enabled: bool) -> String {
    if enabled {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_string()
    }
}

fn color(code: &str, text: &str) -> String {
    styled(code, text, std::io::stdout().is_terminal())
}

pub fn green(text: &str) -> String {
    color("32", text)
}
pub fn red(text: &str) -> String {
    color("31", text)
}
pub fn yellow(text: &str) -> String {
    color("33", text)
}

/// Print a prompt to stdout, flush, and read one line.
/// Returns None on EOF (closed stdin) so callers can abort/discard.
///
/// Reads byte-by-byte from fd 0 on Unix: `Stdin::read_line` buffers up
/// to 8 KiB, which would swallow pipe input later meant for child
/// processes (e.g. a shell opened from the ci recovery menu).
#[cfg(unix)]
pub fn prompt_line(prompt: &str) -> Option<String> {
    eprint!("{prompt}");
    let _ = std::io::stderr().flush();
    let mut buf: Vec<u8> = Vec::new();
    loop {
        let mut byte = [0u8; 1];
        let n = unsafe { libc::read(0, byte.as_mut_ptr().cast::<libc::c_void>(), 1) };
        if n <= 0 {
            if buf.is_empty() {
                return None;
            }
            break;
        }
        if byte[0] == b'\n' {
            break;
        }
        buf.push(byte[0]);
    }
    Some(String::from_utf8_lossy(&buf).trim().to_string())
}

#[cfg(not(unix))]
pub fn prompt_line(prompt: &str) -> Option<String> {
    eprint!("{prompt}");
    let _ = std::io::stderr().flush();
    let mut buf = String::new();
    match std::io::stdin().read_line(&mut buf) {
        Ok(0) | Err(_) => None,
        Ok(_) => Some(buf.trim().to_string()),
    }
}

/// One compact change line: "  M  src/main.rs (+18, -4)" / "  A  new.rs (+45)" / "  D  old.rs (-3)".
#[cfg(test)]
pub fn change_line(status: &str, rel: &Path, base: &Path, modified: &Path) -> String {
    change_line_with(status, rel, &|r| base.join(r), &|r| modified.join(r))
}

pub(crate) fn change_line_with(
    status: &str,
    rel: &Path,
    base_of: &(dyn Fn(&Path) -> std::path::PathBuf + Sync),
    mod_of: &(dyn Fn(&Path) -> std::path::PathBuf + Sync),
) -> String {
    let stats = crate::diff_engine::line_stats_paths(&base_of(rel), &mod_of(rel));
    let suffix = match (status, stats) {
        (_, None) => " (binary)".to_string(),
        ("A", Some((a, _))) => format!(" (+{a})"),
        ("D", Some((_, r))) => format!(" (-{r})"),
        (_, Some((a, r))) => format!(" (+{a}, -{r})"),
    };
    format!("  {status}  {}{suffix}", rel.display())
}

/// Change lines for one status block, computed in parallel chunks
/// for large blocks; output order matches the report's order.
fn change_lines(
    status: &str,
    rels: &[PathBuf],
    base_of: &(dyn Fn(&Path) -> std::path::PathBuf + Sync),
    mod_of: &(dyn Fn(&Path) -> std::path::PathBuf + Sync),
) -> Vec<String> {
    if rels.len() <= 1 {
        return rels
            .iter()
            .map(|rel| change_line_with(status, rel, base_of, mod_of))
            .collect();
    }
    let workers = rels.len().div_ceil(256).clamp(1, 8);
    let chunk = rels.len().div_ceil(workers).max(1);
    let parts: Vec<Vec<String>> = std::thread::scope(|scope| {
        let handles: Vec<_> = rels
            .chunks(chunk)
            .map(|part| {
                scope.spawn(move || {
                    part.iter()
                        .map(|rel| change_line_with(status, rel, base_of, mod_of))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("change line worker panicked"))
            .collect()
    });
    parts.into_iter().flatten().collect()
}

/// Print the change list shared by `run` and `ci` summaries.
pub fn print_change_list(report: &crate::diff_engine::DiffReport, base: &Path, modified: &Path) {
    print_change_list_with(report, &|r| base.join(r), &|r| modified.join(r));
}

/// As `print_change_list`, but each side resolves a relative path to
/// its file (blob-store paths for manifest checkpoints).
pub(crate) fn print_change_list_with(
    report: &crate::diff_engine::DiffReport,
    base_of: &(dyn Fn(&Path) -> PathBuf + Sync),
    mod_of: &(dyn Fn(&Path) -> PathBuf + Sync),
) {
    if report.is_empty() {
        println!("  (no changes)");
        return;
    }
    for (status, rels) in [
        ("M", &report.modified),
        ("A", &report.added),
        ("D", &report.deleted),
    ] {
        for line in change_lines(status, rels, base_of, mod_of) {
            println!("{line}");
        }
    }
    for rel in &report.added_dirs {
        println!("  A  {}/", rel.display());
    }
    for rel in &report.deleted_dirs {
        println!("  D  {}/", rel.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn change_list_covers_binary_and_empty() {
        let root = std::env::temp_dir().join(format!("dene-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let base = root.join("base");
        let modified = root.join("mod");
        std::fs::create_dir_all(&base).unwrap();
        std::fs::create_dir_all(&modified).unwrap();
        std::fs::write(base.join("bin.dat"), [0xff, 0xfe]).unwrap();
        std::fs::write(modified.join("bin.dat"), [0xff, 0xfd]).unwrap();
        let report = crate::diff_engine::DiffReport {
            modified: vec![std::path::PathBuf::from("bin.dat")],
            ..Default::default()
        };
        // Binary files get the "(binary)" suffix; empty reports the
        // "(no changes)" placeholder. Output goes to stdout (visible
        // in test logs); the assertions are on the pure helpers.
        print_change_list(&report, &base, &modified);
        print_change_list(&crate::diff_engine::DiffReport::default(), &base, &modified);
        assert!(
            change_line("M", std::path::Path::new("bin.dat"), &base, &modified)
                .contains("(binary)")
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn styled_wraps_only_when_enabled() {
        assert_eq!(styled("32", "ok", true), "\x1b[32mok\x1b[0m");
        assert_eq!(styled("32", "ok", false), "ok");
    }
}
