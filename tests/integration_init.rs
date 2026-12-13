mod common;

use std::fs;

use common::{Proj, combined, dene_env, running_as_root};

#[test]
fn init_claude_project_installs_and_is_idempotent() {
    let p = Proj::new("init-claude");
    let out = p.dene(&["init", "--claude"], "");
    assert!(out.status.success(), "{}", combined(&out));
    let first = fs::read_to_string(p.dir.join("CLAUDE.md")).unwrap();
    assert!(first.contains("<!-- dene:agent -->"), "{first}");

    let out = p.dene(&["init", "--claude"], "");
    assert!(out.status.success(), "{}", combined(&out));
    let second = fs::read_to_string(p.dir.join("CLAUDE.md")).unwrap();
    assert_eq!(first, second, "reinstall must not duplicate the block");
    assert!(combined(&out).contains("already installed"));
}

#[test]
fn init_global_uses_home() {
    let p = Proj::new("init-global");
    let home = p.tmpdir.join("home");
    fs::create_dir_all(&home).unwrap();
    let home_s = home.to_str().unwrap().to_string();
    let out = dene_env(
        &p,
        &["init", "--claude", "--global"],
        &[("HOME", &home_s)],
        "",
    );
    assert!(out.status.success(), "{}", combined(&out));
    assert!(home.join(".claude/CLAUDE.md").exists());
    assert!(!p.dir.join("CLAUDE.md").exists());
}

#[test]
fn init_usage_errors_exit_2() {
    let p = Proj::new("init-usage");
    let out = p.dene(&["init"], "");
    assert_eq!(out.status.code(), Some(2), "{}", combined(&out));
    let out = p.dene(&["init", "--codex", "--hook"], "");
    assert_eq!(out.status.code(), Some(2), "{}", combined(&out));
    assert!(combined(&out).contains("--hook is only supported with --claude"));
    let out = p.dene(&["init", "--copilot", "--global"], "");
    assert_eq!(out.status.code(), Some(2), "{}", combined(&out));
}

#[test]
fn init_hook_install_and_uninstall() {
    let p = Proj::new("init-hook");
    fs::create_dir_all(p.dir.join(".claude")).unwrap();
    fs::write(
        p.dir.join(".claude/settings.json"),
        "{\"model\": \"opus\"}\n",
    )
    .unwrap();

    let out = p.dene(&["init", "--claude", "--hook"], "");
    assert!(out.status.success(), "{}", combined(&out));
    let settings: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(p.dir.join(".claude/settings.json")).unwrap())
            .unwrap();
    assert_eq!(settings["model"], "opus", "existing settings preserved");
    let pre = settings["hooks"]["PreToolUse"].as_array().unwrap();
    assert_eq!(pre.len(), 1);
    assert_eq!(pre[0]["matcher"], "Bash");
    assert_eq!(
        pre[0]["hooks"][0]["args"],
        serde_json::json!(["hook", "claude"])
    );
    assert!(
        pre[0]["hooks"][0]["command"]
            .as_str()
            .unwrap()
            .contains("dene")
    );
    // Backup of the previous settings exists.
    assert_eq!(
        fs::read_to_string(p.dir.join(".claude/settings.json.bak")).unwrap(),
        "{\"model\": \"opus\"}\n"
    );

    // Idempotent second install.
    let before = fs::read_to_string(p.dir.join(".claude/settings.json")).unwrap();
    let out = p.dene(&["init", "--claude", "--hook"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert_eq!(
        fs::read_to_string(p.dir.join(".claude/settings.json")).unwrap(),
        before
    );

    // Show reports both layers.
    let out = p.dene(&["init", "--show", "--claude"], "");
    assert!(out.status.success(), "{}", combined(&out));
    let text = combined(&out);
    assert!(text.contains("Claude Code: installed"), "{text}");
    assert!(text.contains("hook: installed"), "{text}");

    // Uninstall removes snippet file (it only contained our block) and hook.
    let out = p.dene(&["init", "--claude", "--hook", "--uninstall"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(!p.dir.join("CLAUDE.md").exists());
    let settings: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(p.dir.join(".claude/settings.json")).unwrap())
            .unwrap();
    assert_eq!(settings["model"], "opus");
    assert!(
        settings.get("hooks").is_none(),
        "hooks key pruned: {settings}"
    );
}

#[test]
fn init_uninstall_when_absent_is_noop() {
    let p = Proj::new("init-uninstall-absent");
    let out = p.dene(&["init", "--claude", "--hook", "--uninstall"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(combined(&out).contains("no Claude Code instructions found"));
}

#[test]
fn init_invalid_settings_is_error() {
    let p = Proj::new("init-badsettings");
    fs::create_dir_all(p.dir.join(".claude")).unwrap();
    fs::write(p.dir.join(".claude/settings.json"), "not json").unwrap();
    let out = p.dene(&["init", "--claude", "--hook"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        combined(&out).contains("not valid JSON"),
        "{}",
        combined(&out)
    );
}

#[test]
fn init_claude_md_directory_is_error() {
    let p = Proj::new("init-claudedir");
    fs::create_dir_all(p.dir.join("CLAUDE.md")).unwrap();
    let out = p.dene(&["init", "--claude"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(combined(&out).contains("cannot read"), "{}", combined(&out));
}

#[test]
fn init_cursor_blocked_parent_is_error() {
    let p = Proj::new("init-cursor-block");
    fs::write(p.dir.join(".cursor"), "i am a file").unwrap();
    let out = p.dene(&["init", "--cursor"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(combined(&out).contains("cannot read"), "{}", combined(&out));
}

#[cfg(unix)]
#[test]
fn init_cursor_readonly_parent_is_error() {
    if running_as_root() {
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let p = Proj::new("init-cursor-ro");
    fs::create_dir_all(p.dir.join(".cursor")).unwrap();
    fs::set_permissions(p.dir.join(".cursor"), fs::Permissions::from_mode(0o555)).unwrap();
    let out = p.dene(&["init", "--cursor"], "");
    fs::set_permissions(p.dir.join(".cursor"), fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        combined(&out).contains("cannot create"),
        "{}",
        combined(&out)
    );
}

#[test]
fn init_all_agent_targets() {
    let p = Proj::new("init-all");
    let out = p.dene(&["init", "--codex", "--copilot", "--cursor"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(
        fs::read_to_string(p.dir.join("AGENTS.md"))
            .unwrap()
            .contains("<!-- dene:agent -->")
    );
    assert!(
        fs::read_to_string(p.dir.join(".github/muse-instructions.md"))
            .unwrap()
            .contains("dene run --apply")
    );
    let cursor = fs::read_to_string(p.dir.join(".cursor/rules/dene.mdc")).unwrap();
    assert!(cursor.starts_with("---\ndescription:"));
    assert!(cursor.contains("<!-- dene:agent -->"));

    // Uninstall cursor: file had only our block + frontmatter -> deleted.
    let out = p.dene(&["init", "--cursor", "--uninstall"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(!p.dir.join(".cursor/rules/dene.mdc").exists());
}

#[test]
fn init_show_global_copilot_unavailable() {
    let p = Proj::new("init-show-unavail");
    let out = p.dene(&["init", "--show", "--global", "--copilot"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(combined(&out).contains("unavailable"), "{}", combined(&out));
}

#[test]
fn hook_claude_wraps_mutating_command() {
    let p = Proj::new("hook-wrap");
    let input = r#"{"tool_name": "Bash", "tool_input": {"command": "cargo test", "description": "run tests"}}"#;
    let out = p.dene(&["hook", "claude"], input);
    assert!(out.status.success(), "{}", combined(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let updated = &v["hookSpecificOutput"]["updatedInput"];
    assert_eq!(updated["description"], "run tests");
    let cmd = updated["command"].as_str().unwrap();
    assert!(cmd.contains("run --apply -- sh -c 'cargo test'"), "{cmd}");
    assert!(cmd.contains("DENE_QUIET=1"), "{cmd}");
}

#[test]
fn hook_claude_passthrough_cases() {
    let p = Proj::new("hook-pass");
    for input in [
        r#"{"tool_name": "Bash", "tool_input": {"command": "git status"}}"#,
        r#"{"tool_name": "Bash", "tool_input": {"command": "ls -la"}}"#,
        r#"{"tool_name": "Read", "tool_input": {"file_path": "x"}}"#,
        "not json",
        "",
    ] {
        let out = p.dene(&["hook", "claude"], input);
        assert!(out.status.success(), "input={input}: {}", combined(&out));
        assert!(
            out.stdout.is_empty(),
            "input={input} stdout={:?}",
            String::from_utf8_lossy(&out.stdout)
        );
    }
}

#[test]
fn quiet_mode_suppresses_summary_but_applies() {
    let p = Proj::new("quiet-ok");
    p.write("src.txt", "hello\n");
    let out = dene_env(
        &p,
        &[
            "run",
            "--apply",
            "--",
            "sh",
            "-c",
            "echo child-output; printf 'changed\\n' > src.txt",
        ],
        &[("DENE_QUIET", "1")],
        "",
    );
    assert!(out.status.success(), "{}", combined(&out));
    let text = combined(&out);
    assert!(text.contains("child-output"), "{text}");
    assert!(!text.contains("Command succeeded"), "{text}");
    assert!(!text.contains("Applied to workspace"), "{text}");
    assert_eq!(p.read("src.txt").as_deref(), Some("changed\n"));

    // Quiet without --apply: discard silently, report nothing extra.
    let out = dene_env(
        &p,
        &["run", "--", "sh", "-c", "printf 'nope\\n' > src.txt"],
        &[("DENE_QUIET", "1")],
        "",
    );
    assert!(out.status.success(), "{}", combined(&out));
    assert_eq!(p.read("src.txt").as_deref(), Some("changed\n"));
}

#[test]
fn quiet_mode_failure_line_on_stderr() {
    let p = Proj::new("quiet-fail");
    p.write("src.txt", "hello\n");
    let out = dene_env(
        &p,
        &["run", "--", "sh", "-c", "printf 'bad\\n' > src.txt; exit 3"],
        &[("DENE_QUIET", "1")],
        "",
    );
    assert_eq!(out.status.code(), Some(3), "{}", combined(&out));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("dene: command failed (exit code 3)"),
        "{}",
        combined(&out)
    );
    assert_eq!(p.read("src.txt").as_deref(), Some("hello\n"));
}

#[cfg(unix)]
#[test]
fn init_global_without_home_errors() {
    if running_as_root() {
        // root's HOME handling identical; keep the branch exercised on
        // the normal non-root CI/local setups only.
    }
    let p = Proj::new("init-nohome");
    let out = dene_env(&p, &["init", "--claude", "--global"], &[("HOME", "")], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        combined(&out).contains("HOME is not set"),
        "{}",
        combined(&out)
    );
}

#[test]
fn init_show_all_on_fresh_project() {
    let p = Proj::new("init-show-all");
    let out = p.dene(&["init", "--show"], "");
    assert!(out.status.success(), "{}", combined(&out));
    let text = combined(&out);
    for agent in ["Claude Code", "Codex", "Copilot", "Cursor"] {
        assert!(text.contains(&format!("{agent}: not installed")), "{text}");
    }
    assert!(text.contains("hook: not installed"), "{text}");
}

#[test]
fn init_uninstall_preserves_user_content() {
    let p = Proj::new("init-uninstall-keep");
    p.write("CLAUDE.md", "# Mine\n\nkeep this\n");
    let out = p.dene(&["init", "--claude"], "");
    assert!(out.status.success(), "{}", combined(&out));
    let out = p.dene(&["init", "--claude", "--uninstall"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert_eq!(
        fs::read_to_string(p.dir.join("CLAUDE.md")).unwrap(),
        "# Mine\n\nkeep this\n"
    );
}

#[cfg(unix)]
#[test]
fn init_hook_settings_is_directory_errors() {
    let p = Proj::new("init-settingsdir");
    fs::create_dir_all(p.dir.join(".claude/settings.json")).unwrap();
    let out = p.dene(&["init", "--claude", "--hook"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(combined(&out).contains("cannot read"), "{}", combined(&out));
}

#[cfg(unix)]
#[test]
fn init_hook_write_failure_errors() {
    if running_as_root() {
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let p = Proj::new("init-hook-ro");
    fs::create_dir_all(p.dir.join(".claude")).unwrap();
    fs::write(p.dir.join(".claude/settings.json"), "{}").unwrap();
    fs::set_permissions(
        p.dir.join(".claude/settings.json"),
        fs::Permissions::from_mode(0o444),
    )
    .unwrap();
    let out = p.dene(&["init", "--claude", "--hook"], "");
    fs::set_permissions(
        p.dir.join(".claude/settings.json"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        combined(&out).contains("cannot write"),
        "{}",
        combined(&out)
    );
}

#[cfg(unix)]
#[test]
fn init_uninstall_skips_broken_settings() {
    let p = Proj::new("init-uninstall-broken");
    fs::create_dir_all(p.dir.join(".claude/settings.json")).unwrap();
    let out = p.dene(&["init", "--claude", "--uninstall"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(p.dir.join(".claude/settings.json").exists());

    let p = Proj::new("init-uninstall-badjson");
    fs::create_dir_all(p.dir.join(".claude")).unwrap();
    fs::write(p.dir.join(".claude/settings.json"), "not json").unwrap();
    let out = p.dene(&["init", "--claude", "--uninstall"], "");
    assert!(out.status.success(), "{}", combined(&out));
}

#[test]
fn init_global_hook_without_home_errors_at_settings() {
    let p = Proj::new("init-nohome-hook");
    let out = dene_env(
        &p,
        &["init", "--claude", "--global", "--hook"],
        &[("HOME", "")],
        "",
    );
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        combined(&out).contains("HOME is not set"),
        "{}",
        combined(&out)
    );
}

#[cfg(unix)]
#[test]
fn init_uninstall_readonly_snippet_file_errors() {
    use std::os::unix::fs::PermissionsExt;
    let p = Proj::new("init-uninstall-ro");
    let out = p.dene(&["init", "--claude"], "");
    assert!(out.status.success(), "{}", combined(&out));
    // Leave user content so uninstall must rewrite (not delete) the file.
    let mut content = fs::read_to_string(p.dir.join("CLAUDE.md")).unwrap();
    content.push_str("\nuser tail\n");
    fs::write(p.dir.join("CLAUDE.md"), &content).unwrap();
    fs::set_permissions(p.dir.join("CLAUDE.md"), fs::Permissions::from_mode(0o444)).unwrap();
    let out = p.dene(&["init", "--claude", "--uninstall"], "");
    fs::set_permissions(p.dir.join("CLAUDE.md"), fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        combined(&out).contains("cannot write"),
        "{}",
        combined(&out)
    );
}

#[test]
fn init_global_hook_uses_absolute_binary_path() {
    let p = Proj::new("init-global-hook");
    let home = p.tmpdir.join("home");
    fs::create_dir_all(&home).unwrap();
    let home_s = home.to_str().unwrap().to_string();
    let out = dene_env(
        &p,
        &["init", "--claude", "--global", "--hook"],
        &[("HOME", &home_s)],
        "",
    );
    assert!(out.status.success(), "{}", combined(&out));
    let settings: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(home.join(".claude/settings.json")).unwrap())
            .unwrap();
    let cmd = settings["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
        .as_str()
        .unwrap();
    assert!(
        cmd.starts_with('/'),
        "global scope uses absolute path: {cmd}"
    );
    assert!(cmd.ends_with("dene"), "{cmd}");
}
