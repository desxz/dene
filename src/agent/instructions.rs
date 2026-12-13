//! Agent instruction blocks: the shared snippet installed into
//! CLAUDE.md / AGENTS.md / copilot-instructions / Cursor rules.
//!
//! Each agent gets its own marker (`<!-- dene:agent:<slug> -->`) so
//! agents sharing one file (Codex and OpenCode both use AGENTS.md)
//! can be uninstalled independently. Blocks written by older
//! versions used the unslugged `<!-- dene:agent -->` marker; those
//! are still recognized and removed by any agent's uninstall.

use crate::agent::Agent;

const LEGACY_START: &str = "<!-- dene:agent -->";
const LEGACY_END: &str = "<!-- /dene:agent -->";

fn agent_slug(agent: Agent) -> &'static str {
    match agent {
        Agent::Claude => "claude",
        Agent::Codex => "codex",
        Agent::Copilot => "copilot",
        Agent::Cursor => "cursor",
        Agent::OpenCode => "opencode",
    }
}

pub(crate) fn marker_start(agent: Agent) -> String {
    format!("<!-- dene:agent:{} -->", agent_slug(agent))
}

fn marker_end(agent: Agent) -> String {
    format!("<!-- /dene:agent:{} -->", agent_slug(agent))
}

const SNIPPET_TEMPLATE: &str = "<!-- dene:agent:{slug} -->\n\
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
- Every `dene run` that applies changes keeps a pre-run checkpoint; `dene undo` restores it.\n\
- Every `dene run` that applies changes keeps a pre-run checkpoint; `dene undo` restores it.\n\
- Git commands are never wrapped by dene hooks: .git is excluded\n\
  from snapshot diffs, so a wrapped commit would be lost.\n\
<!-- /dene:agent:{slug} -->\n";

pub(crate) const CURSOR_FRONTMATTER: &str = "---\ndescription: Run file-mutating commands inside a dene snapshot\nalwaysApply: true\n---\n\n";

/// Does `content` already carry this agent's block (or a legacy one)?
pub(crate) fn contains_snippet(agent: Agent, content: &str) -> bool {
    content.contains(&marker_start(agent)) || content.contains(LEGACY_START)
}

pub(crate) fn append_snippet(content: &str, agent: Agent) -> String {
    if contains_snippet(agent, content) {
        return content.to_string();
    }
    let mut out = content.to_string();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str(&SNIPPET_TEMPLATE.replace("{slug}", agent_slug(agent)));
    out
}

fn remove_block(content: &str, start_marker: &str, end_marker: &str) -> Option<String> {
    let start = content.find(start_marker)?;
    let end_rel = content[start..].find(end_marker)?;
    let end = start + end_rel + end_marker.len();
    let mut out = String::with_capacity(content.len());
    out.push_str(&content[..start]);
    out.push_str(&content[end..]);
    let trimmed = out.trim_end();
    Some(if trimmed.is_empty() {
        String::new()
    } else {
        format!("{trimmed}\n")
    })
}

pub(crate) fn remove_snippet(content: &str, agent: Agent) -> String {
    if let Some(out) = remove_block(content, &marker_start(agent), &marker_end(agent)) {
        return out;
    }
    remove_block(content, LEGACY_START, LEGACY_END).unwrap_or_else(|| content.to_string())
}

pub(crate) fn is_effectively_empty(agent: Agent, content: &str) -> bool {
    let trimmed = content.trim();
    trimmed.is_empty() || (agent == Agent::Cursor && trimmed == CURSOR_FRONTMATTER.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snippet_append_is_idempotent_and_preserves_content() {
        let empty = append_snippet("", Agent::Claude);
        assert!(empty.starts_with("<!-- dene:agent:claude -->\n"));
        assert!(empty.ends_with("<!-- /dene:agent:claude -->\n"));
        let with_text = append_snippet("# Mine\n", Agent::Claude);
        assert!(with_text.starts_with("# Mine\n\n"));
        assert_eq!(append_snippet(&with_text, Agent::Claude), with_text);
        let no_newline = append_snippet("# Mine", Agent::Claude);
        assert!(no_newline.starts_with("# Mine\n\n"));
    }

    #[test]
    fn snippet_removal_roundtrips() {
        let original = "# Mine\n\nkeep this\n";
        let installed = append_snippet(original, Agent::Claude);
        assert_eq!(remove_snippet(&installed, Agent::Claude), original);
        assert_eq!(
            remove_snippet("no markers here\n", Agent::Claude),
            "no markers here\n"
        );
        let only = append_snippet("", Agent::Claude);
        assert_eq!(remove_snippet(&only, Agent::Claude), "");
        let broken = "<!-- dene:agent:claude -->\nforever\n";
        assert_eq!(remove_snippet(broken, Agent::Claude), broken);
    }

    #[test]
    fn per_agent_markers_remove_independently_and_legacy_still_works() {
        let both = append_snippet(&append_snippet("# Mine\n", Agent::Codex), Agent::OpenCode);
        assert!(contains_snippet(Agent::Codex, &both));
        assert!(contains_snippet(Agent::OpenCode, &both));
        assert!(!contains_snippet(Agent::Copilot, &both));
        let without_codex = remove_snippet(&both, Agent::Codex);
        assert!(!contains_snippet(Agent::Codex, &without_codex));
        assert!(contains_snippet(Agent::OpenCode, &without_codex));
        // Legacy unslugged blocks are removed by any agent, once.
        let legacy = "# Mine\n\n<!-- dene:agent -->\nold\n<!-- /dene:agent -->\n";
        assert_eq!(remove_snippet(legacy, Agent::Cursor), "# Mine\n");
        assert!(contains_snippet(Agent::Claude, legacy));
    }

    #[test]
    fn effectively_empty_detects_cursor_frontmatter() {
        assert!(is_effectively_empty(Agent::Claude, ""));
        assert!(is_effectively_empty(Agent::Claude, "  \n"));
        assert!(is_effectively_empty(Agent::Cursor, CURSOR_FRONTMATTER));
        assert!(!is_effectively_empty(Agent::Cursor, "text"));
    }
}
