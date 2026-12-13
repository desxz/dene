use std::collections::HashSet;
use std::fs;
use std::path::{Component, Path, PathBuf};

/// Directory names shared between sandbox and workspace (symlinked, never
/// diffed or applied). Matched at any depth.
pub const CACHE_NAMES: &[&str] = &[
    "target",
    "node_modules",
    ".next",
    ".nuxt",
    ".venv",
    "venv",
    "__pycache__",
    ".pytest_cache",
];

/// Always excluded from diffs (cloned into the sandbox so git works
/// there, but never applied back).
pub const DIFF_ALWAYS_EXCLUDE: &str = ".git";

/// Build the exclude list for a workspace: built-in cache names plus any
/// `.deneignore` entries in the workspace root (legacy `.snapignore`
/// files are still read).
pub fn excludes_for(source: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = CACHE_NAMES.iter().map(PathBuf::from).collect();
    for name in [".deneignore", ".snapignore"] {
        if let Ok(text) = fs::read_to_string(source.join(name)) {
            for line in text.lines() {
                let line = line.trim().trim_end_matches('/');
                let line = line.strip_prefix("./").unwrap_or(line);
                if line.is_empty() || line.starts_with('#') || line == "." {
                    continue;
                }
                out.push(PathBuf::from(line));
            }
        }
    }
    out
}

/// Excludes for building a sandbox; empty with --no-cache-bypass.
pub fn snapshot_excludes(source: &Path, bypass: bool) -> Vec<PathBuf> {
    if bypass {
        excludes_for(source)
    } else {
        Vec::new()
    }
}

/// Excludes for diffs: snapshot excludes plus `.git` (cloned so git works
/// in the sandbox, never applied back).
pub fn diff_excludes(source: &Path, bypass: bool) -> Vec<PathBuf> {
    let mut out = snapshot_excludes(source, bypass);
    out.push(PathBuf::from(DIFF_ALWAYS_EXCLUDE));
    out
}

/// Simple `*` glob: split the pattern on `*` and match the pieces in order.
fn glob_match(pattern: &str, name: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == name;
    }
    let mut rest = name;
    if !rest.starts_with(parts[0]) {
        return false;
    }
    rest = &rest[parts[0].len()..];
    for part in &parts[1..parts.len() - 1] {
        match rest.find(part) {
            Some(i) => rest = &rest[i + part.len()..],
            None => return false,
        }
    }
    rest.ends_with(parts[parts.len() - 1])
}

/// Precompiled exclude patterns. A pattern with no `/` matches any
/// path component (directory or file name at any depth, `*` allowed);
/// a pattern containing `/` matches a workspace-relative path prefix;
/// a leading `/` anchors it at the root. Building this once per walk keeps
/// per-entry matching allocation-free for the common literal-name
/// patterns (built-in cache names, `.git`): one hash lookup per path
/// component instead of a lossy string conversion per pattern.
pub(crate) struct ExcludeMatcher {
    literals: HashSet<String>,
    globs: Vec<String>,
    paths: Vec<String>,
}

impl ExcludeMatcher {
    pub(crate) fn new(excludes: &[PathBuf]) -> Self {
        let mut matcher = ExcludeMatcher {
            literals: HashSet::new(),
            globs: Vec::new(),
            paths: Vec::new(),
        };
        for pat in excludes {
            let pat_str = pat.to_string_lossy();
            if pat_str.contains('/') {
                matcher
                    .paths
                    .push(pat_str.strip_prefix('/').unwrap_or(&pat_str).to_string());
            } else if pat_str.contains('*') {
                matcher.globs.push(pat_str.into_owned());
            } else {
                matcher.literals.insert(pat_str.into_owned());
            }
        }
        matcher
    }

    pub(crate) fn is_excluded(&self, rel: &Path) -> bool {
        if !self.literals.is_empty()
            && rel.components().any(|c| {
                matches!(c, Component::Normal(n) if n.to_str().is_some_and(|s| self.literals.contains(s)))
            })
        {
            return true;
        }
        if !self.globs.is_empty()
            && self.globs.iter().any(|pat| {
                rel.components().any(
                    |c| matches!(c, Component::Normal(n) if glob_match(pat, &n.to_string_lossy())),
                )
            })
        {
            return true;
        }
        if !self.paths.is_empty() {
            let rel_str = rel.to_string_lossy();
            return self.paths.iter().any(|pat_clean| {
                rel_str == *pat_clean
                    || rel_str.starts_with(&format!("{pat_clean}/"))
                    || glob_match(pat_clean, &rel_str)
            });
        }
        false
    }
}

/// For Rust projects the real build dir is shared via CARGO_TARGET_DIR.
pub fn cargo_target_dir(source: &Path) -> Option<PathBuf> {
    if source.join("Cargo.toml").exists() || source.join("target").exists() {
        Some(source.join("target"))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glob_match_middle_segment_must_exist() {
        assert!(glob_match("a*b*c", "axbyc"));
        assert!(!glob_match("a*b*c", "ac"));
        assert!(!glob_match("a*b*c", "axby"));
        assert!(!glob_match("a*b*c", "xaxbyc"));
    }

    #[test]
    fn bare_name_matches_at_any_depth() {
        let ex = excludes_for(Path::new("/nonexistent"));
        assert!(ExcludeMatcher::new(&ex).is_excluded(Path::new("target")));
        assert!(ExcludeMatcher::new(&ex).is_excluded(Path::new("crates/a/target/debug")));
        assert!(ExcludeMatcher::new(&ex).is_excluded(Path::new("a/node_modules/x/index.js")));
        assert!(!ExcludeMatcher::new(&ex).is_excluded(Path::new("src/target.rs")));
        assert!(!ExcludeMatcher::new(&ex).is_excluded(Path::new("src/main.rs")));
    }

    #[test]
    fn snapignore_supports_star_globs() {
        let dir = std::env::temp_dir().join(format!("dene-glob-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(".deneignore"), "*.log\nbuild-*\n./local\n").unwrap();
        let ex = excludes_for(&dir);
        assert!(ExcludeMatcher::new(&ex).is_excluded(Path::new("logs/app.log")));
        assert!(ExcludeMatcher::new(&ex).is_excluded(Path::new("build-debug/out.bin")));
        assert!(ExcludeMatcher::new(&ex).is_excluded(Path::new("local/x")));
        assert!(!ExcludeMatcher::new(&ex).is_excluded(Path::new("src/app.rs")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn anchored_pattern_matches_root_only() {
        let dir = std::env::temp_dir().join(format!("dene-anchor-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(".snapignore"), "/rootonly\n").unwrap();
        let ex = excludes_for(&dir);
        assert!(ExcludeMatcher::new(&ex).is_excluded(Path::new("rootonly/x")));
        assert!(!ExcludeMatcher::new(&ex).is_excluded(Path::new("sub/rootonly/x")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn snapignore_paths_match_as_prefixes() {
        let dir = std::env::temp_dir().join(format!("dene-ignore-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(".snapignore"),
            "# comment\nbuild/\nspecial/deep\n\n",
        )
        .unwrap();
        let ex = excludes_for(&dir);
        assert!(ExcludeMatcher::new(&ex).is_excluded(Path::new("build/out.bin")));
        assert!(ExcludeMatcher::new(&ex).is_excluded(Path::new("special/deep/x")));
        assert!(!ExcludeMatcher::new(&ex).is_excluded(Path::new("builder/x")));
        let _ = fs::remove_dir_all(&dir);
    }
}
