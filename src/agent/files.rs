//! Shared file helpers for agent installs: reading existing files,
//! writing managed files (with settings backup), and merging hook
//! entries into the shared `hooks.<event>` array shape that Claude
//! Code, Codex and Cursor settings files all use.

use std::fs;
use std::path::Path;

use serde_json::Value;

pub(crate) fn read_existing(path: &Path) -> Result<(String, bool), String> {
    match fs::read_to_string(path) {
        Ok(content) => Ok((content, true)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok((String::new(), false)),
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

pub(crate) fn write_text_file(path: &Path, content: &str) -> Result<(), String> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    fs::write(path, content).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// Write a settings-style JSON file, backing up the previous content
/// to `<file>.bak` first (best-effort).
pub(crate) fn write_json_file(path: &Path, old: &str, new: &str) -> Result<(), String> {
    let backup = path.with_file_name(format!(
        "{}.bak",
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    ));
    let _ = path.exists().then(|| fs::write(&backup, old));
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    fs::write(path, new).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

pub(crate) fn parse_root(content: &str, label: &str) -> Result<Value, String> {
    if content.trim().is_empty() {
        return Ok(serde_json::json!({}));
    }
    let value: Value =
        serde_json::from_str(content).map_err(|e| format!("{label} is not valid JSON: {e}"))?;
    if value.as_object().is_none() {
        return Err(format!("{label} is not a JSON object"));
    }
    Ok(value)
}

/// Does any entry of `hooks.<event>` satisfy `matches`?
pub(crate) fn group_has(root: &Value, event: &str, matches: &dyn Fn(&Value) -> bool) -> bool {
    root.get("hooks")
        .and_then(|h| h.get(event))
        .and_then(|a| a.as_array())
        .is_some_and(|arr| arr.iter().any(matches))
}

/// Insert `entry` into `hooks.<event>`, first removing any existing
/// entries that `matches` (stale registrations from other binary
/// paths). Returns the rewritten file content.
pub(crate) fn merge_group_entry(
    content: &str,
    event: &str,
    entry: Value,
    matches: &dyn Fn(&Value) -> bool,
    label: &str,
) -> Result<String, String> {
    let mut root = parse_root(content, label)?;
    let obj = root.as_object_mut().expect("checked by parse_root");
    let hooks = obj.entry("hooks").or_insert_with(|| serde_json::json!({}));
    let hooks_obj = hooks
        .as_object_mut()
        .ok_or_else(|| format!("{label} hooks is not an object"))?;
    let pre = hooks_obj
        .entry(event)
        .or_insert_with(|| serde_json::json!([]));
    let arr = pre
        .as_array_mut()
        .ok_or_else(|| format!("{label} hooks.{event} is not an array"))?;
    arr.retain(|existing| !matches(existing));
    arr.push(entry);
    Ok(serde_json::to_string_pretty(&root).unwrap() + "\n")
}

/// Remove every entry of `hooks.<event>` that `matches`, pruning
/// empty arrays/objects. Unchanged content is returned as-is.
pub(crate) fn remove_group_entry(
    content: &str,
    event: &str,
    matches: &dyn Fn(&Value) -> bool,
    label: &str,
) -> Result<String, String> {
    let mut root = parse_root(content, label)?;
    if !group_has(&root, event, matches) {
        return Ok(content.to_string());
    }
    let mut hooks = root
        .get("hooks")
        .and_then(|h| h.as_object())
        .cloned()
        .unwrap_or_default();
    let pre_empty = hooks
        .get_mut(event)
        .and_then(|a| a.as_array_mut())
        .map(|arr| {
            arr.retain(|entry| !matches(entry));
            arr.is_empty()
        })
        .unwrap_or(false);
    if pre_empty {
        hooks.remove(event);
    }
    let obj = root.as_object_mut().expect("checked by parse_root");
    if hooks.is_empty() {
        obj.remove("hooks");
    } else {
        obj.insert("hooks".to_string(), Value::Object(hooks));
    }
    Ok(serde_json::to_string_pretty(&root).unwrap() + "\n")
}

/// Quote a path for a shell command line when it contains characters
/// that need it; return it bare otherwise.
pub(crate) fn shell_word(s: &str) -> String {
    let safe = !s.is_empty()
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'_' | b'-' | b'.' | b'/' | b':' | b'@' | b'%' | b'+' | b'='
                )
        });
    if safe {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_word_quotes_when_needed() {
        assert_eq!(shell_word("/usr/local/bin/dene"), "/usr/local/bin/dene");
        assert_eq!(shell_word("dene"), "dene");
        assert_eq!(shell_word("/my dir/dene"), "'/my dir/dene'");
        assert_eq!(shell_word(""), "''");
        assert_eq!(shell_word("/it's/dene"), "'/it'\\''s/dene'");
    }

    #[test]
    fn read_existing_distinguishes_missing() {
        let root = std::env::temp_dir().join(format!("dene-files-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        assert_eq!(
            read_existing(&root.join("missing")).unwrap(),
            (String::new(), false)
        );
        fs::write(root.join("f.txt"), "x").unwrap();
        assert!(read_existing(&root.join("f.txt")).unwrap().1);
        assert!(read_existing(&root.join("f.txt/sub")).is_err());
        let _ = fs::remove_dir_all(&root);
    }
}
