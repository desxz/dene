//! Agent instruction blocks: the shared snippet installed into
//! CLAUDE.md / AGENTS.md / muse-instructions / Cursor rules,
//! plus the small file helpers the installers share.

use std::fs;
use std::path::Path;

use crate::agent::Agent;

pub(crate) const MARKER_START: &str = "<!-- dene:agent -->";
pub(crate) const MARKER_END: &str = "<!-- /dene:agent -->";

const SNIPPET: &str = "<!-- dene:agent -->\n\
## dene: run mutating commands in a snapshot\n\n\
Wrap commands that modify files (codegen, migrations, formatters,\n\
builds that write into the tree) so failures never touch the real\n\
workspace:\n\n\
  dene run --apply -- <command>\n\n\
- Success applies the diff atomically; failure leaves the tree\n\
  untouched and preserves the command's exit code.\n\
- Flaky tests: `dene hammer -n 30 -j 8 -- <test command>` runs\n\
  pristine parallel snapshots; exit 1 + FLAKY DETECTED means flaky.\n\
- Local CI: `dene ci <workflow.yml>` checkpoints every step and\n\
  offers rollback/retry on failure.\n\
- Machine-readable reports: add `--json` (single-line JSON,\n\
  schema_version 1) instead of parsing human output.\n\
- Git commands are never wrapped by dene hooks: .git is excluded\n\
  from snapshot diffs, so a wrapped commit would be lost.\n\
<!-- /dene:agent -->\n";

pub(crate) const CURSOR_FRONTMATTER: &str = "---\ndescription: Run file-mutating commands inside a dene snapshot\nalwaysApply: true\n---\n\n";

pub(crate) fn append_snippet(content: &str) -> String {
    if content.contains(MARKER_START) {
        return content.to_string();
    }
    let mut out = content.to_string();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str(SNIPPET);
    out
}

pub(crate) fn remove_snippet(content: &str) -> String {
    let Some(start) = content.find(MARKER_START) else {
        return content.to_string();
    };
    let Some(end_rel) = content[start..].find(MARKER_END) else {
        return content.to_string();
    };
    let end = start + end_rel + MARKER_END.len();
    let mut out = String::with_capacity(content.len());
    out.push_str(&content[..start]);
    out.push_str(&content[end..]);
    let trimmed = out.trim_end();
    if trimmed.is_empty() {
        String::new()
    } else {
        format!("{trimmed}\n")
    }
}

pub(crate) fn is_effectively_empty(agent: Agent, content: &str) -> bool {
    let trimmed = content.trim();
    trimmed.is_empty() || (agent == Agent::Cursor && trimmed == CURSOR_FRONTMATTER.trim())
}

pub(crate) fn read_existing(path: &Path) -> Result<(String, bool), String> {
    match fs::read_to_string(path) {
        Ok(content) => Ok((content, true)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok((String::new(), false)),
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

pub(crate) fn write_instructions(path: &Path, content: &str) -> Result<(), String> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    fs::write(path, content).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snippet_append_is_idempotent_and_preserves_content() {
        assert_eq!(append_snippet(""), SNIPPET);
        let with_text = append_snippet("# Mine\n");
        assert!(with_text.starts_with("# Mine\n\n"));
        assert_eq!(append_snippet(&with_text), with_text);
        let no_newline = append_snippet("# Mine");
        assert!(no_newline.starts_with("# Mine\n\n"));
    }

    #[test]
    fn snippet_removal_roundtrips() {
        let original = "# Mine\n\nkeep this\n";
        let installed = append_snippet(original);
        assert_eq!(remove_snippet(&installed), original);
        assert_eq!(remove_snippet("no markers here\n"), "no markers here\n");
        let only = append_snippet("");
        assert_eq!(remove_snippet(&only), "");
        let broken = "<!-- dene:agent -->\nforever\n";
        assert_eq!(remove_snippet(broken), broken);
    }

    #[test]
    fn effectively_empty_detects_cursor_frontmatter() {
        assert!(is_effectively_empty(Agent::Claude, ""));
        assert!(is_effectively_empty(Agent::Claude, "  \n"));
        assert!(is_effectively_empty(Agent::Cursor, CURSOR_FRONTMATTER));
        assert!(!is_effectively_empty(Agent::Cursor, "text"));
    }
}
