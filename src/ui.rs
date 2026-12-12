use std::io::{IsTerminal, Write};
use std::path::Path;

fn color(code: &str, text: &str) -> String {
    if std::io::stdout().is_terminal() {
        format!("\x1b[{code}m{text}\x1b[0m")
    } else {
        text.to_string()
    }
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
pub fn prompt_line(prompt: &str) -> Option<String> {
    print!("{prompt}");
    let _ = std::io::stdout().flush();
    let mut buf = String::new();
    match std::io::stdin().read_line(&mut buf) {
        Ok(0) | Err(_) => None,
        Ok(_) => Some(buf.trim().to_string()),
    }
}

/// One compact change line: "  M  src/main.rs (+18, -4)" / "  A  new.rs (+45)" / "  D  old.rs (-3)".
pub fn change_line(status: &str, rel: &Path, base: &Path, modified: &Path) -> String {
    let stats = crate::diff_engine::line_stats(base, modified, rel);
    let suffix = match (status, stats) {
        (_, None) => " (binary)".to_string(),
        ("A", Some((a, _))) => format!(" (+{a})"),
        ("D", Some((_, r))) => format!(" (-{r})"),
        (_, Some((a, r))) => format!(" (+{a}, -{r})"),
    };
    format!("  {status}  {}{suffix}", rel.display())
}

/// Print the change list shared by `run` and `ci` summaries.
pub fn print_change_list(report: &crate::diff_engine::DiffReport, base: &Path, modified: &Path) {
    if report.is_empty() {
        println!("  (no changes)");
        return;
    }
    for rel in &report.modified {
        println!("{}", change_line("M", rel, base, modified));
    }
    for rel in &report.added {
        println!("{}", change_line("A", rel, base, modified));
    }
    for rel in &report.deleted {
        println!("{}", change_line("D", rel, base, modified));
    }
    for rel in &report.added_dirs {
        println!("  A  {}/", rel.display());
    }
    for rel in &report.deleted_dirs {
        println!("  D  {}/", rel.display());
    }
}
