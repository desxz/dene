#![cfg(unix)]
mod common;

use std::fs;

use common::{Proj, combined, dene_env, running_as_root};

#[test]
fn init_claude_project_installs_and_is_idempotent() {
    let p = Proj::new("init-claude");
    let out = p.dene(&["init", "--claude"], "");
    assert!(out.status.success(), "{}", combined(&out));
    let first = fs::read_to_string(p.dir.join("CLAUDE.md")).unwrap();
    assert!(first.contains("<!-- dene:agent:claude -->"), "{first}");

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
    let out = p.dene(&["init", "--hook"], "");
    assert_eq!(out.status.code(), Some(2), "{}", combined(&out));
    assert!(combined(&out).contains("specify at least one agent"));
    // Cursor instructions are project-scoped: global without --hook
    // cannot install anything.
    let out = p.dene(&["init", "--cursor", "--global"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        combined(&out).contains("project-scoped"),
        "{}",
        combined(&out)
    );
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
            .contains("<!-- dene:agent:codex -->")
    );
    assert!(
        fs::read_to_string(p.dir.join(".github/copilot-instructions.md"))
            .unwrap()
            .contains("dene run --apply")
    );
    let cursor = fs::read_to_string(p.dir.join(".cursor/rules/dene.mdc")).unwrap();
    assert!(cursor.starts_with("---\ndescription:"));
    assert!(cursor.contains("<!-- dene:agent:cursor -->"));

    // Uninstall cursor: file had only our block + frontmatter -> deleted.
    let out = p.dene(&["init", "--cursor", "--uninstall"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(!p.dir.join(".cursor/rules/dene.mdc").exists());
}

#[test]
fn init_show_global_copilot_unavailable() {
    // Copilot global is supported now: with no HOME/XDG-style base it
    // reports its resolved user path instead of "unavailable", and
    // with HOME unset entirely it reports unavailable.
    let p = Proj::new("init-show-copilot-global");
    let home = p.tmpdir.join("home");
    fs::create_dir_all(&home).unwrap();
    let home_s = home.to_str().unwrap().to_string();
    let out = dene_env(
        &p,
        &["init", "--show", "--global", "--copilot"],
        &[("HOME", &home_s), ("COPILOT_HOME", "")],
        "",
    );
    assert!(out.status.success(), "{}", combined(&out));
    let text = combined(&out);
    assert!(text.contains("Copilot: not installed"), "{text}");
    assert!(text.contains(".copilot/copilot-instructions.md"), "{text}");
    let out = dene_env(
        &p,
        &["init", "--show", "--global", "--copilot"],
        &[("HOME", ""), ("COPILOT_HOME", "")],
        "",
    );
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

#[cfg(unix)]
fn fake_opencode(dir: &std::path::Path, version: &str) -> String {
    use std::os::unix::fs::PermissionsExt;
    fs::create_dir_all(dir).unwrap();
    let script = dir.join("opencode");
    fs::write(&script, format!("#!/bin/sh\necho 'opencode v{version}'\n")).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    dir.to_str().unwrap().to_string()
}

#[test]
fn init_opencode_project_installs_plugin() {
    let p = Proj::new("init-opencode");
    let out = p.dene(&["init", "--opencode", "--hook"], "");
    assert!(out.status.success(), "{}", combined(&out));
    let plugin = fs::read_to_string(p.dir.join(".opencode/plugins/dene.ts")).unwrap();
    assert!(plugin.contains("\"tool.execute.before\""), "{plugin}");
    assert!(plugin.contains("\"execute.before\""), "{plugin}");
    assert!(plugin.contains("hook\", \"opencode\""), "{plugin}");
    // Re-run is a no-op.
    let out = p.dene(&["init", "--opencode", "--hook"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(
        combined(&out).contains("already installed"),
        "{}",
        combined(&out)
    );
}

#[test]
fn init_opencode_global_uses_xdg() {
    let p = Proj::new("init-opencode-xdg");
    let xdg = p.tmpdir.join("xdg");
    let out = dene_env(
        &p,
        &["init", "--opencode", "--global", "--hook"],
        &[
            ("XDG_CONFIG_HOME", xdg.to_str().unwrap()),
            ("HOME", p.tmpdir.join("home").to_str().unwrap()),
        ],
        "",
    );
    assert!(out.status.success(), "{}", combined(&out));
    assert!(xdg.join("opencode/plugins/dene.ts").exists());
}

#[test]
fn init_opencode_global_without_xdg_uses_home_config() {
    let p = Proj::new("init-opencode-home");
    let home = p.tmpdir.join("home");
    fs::create_dir_all(&home).unwrap();
    let out = dene_env(
        &p,
        &["init", "--opencode", "--global", "--hook"],
        &[("HOME", home.to_str().unwrap()), ("XDG_CONFIG_HOME", "")],
        "",
    );
    assert!(out.status.success(), "{}", combined(&out));
    assert!(home.join(".config/opencode/plugins/dene.ts").exists());
}

#[cfg(unix)]
#[test]
fn init_opencode_rejects_too_old_version() {
    let p = Proj::new("init-opencode-old");
    let fakebin = fake_opencode(&p.tmpdir.join("bin"), "1.17.0");
    let out = dene_env(
        &p,
        &["init", "--opencode", "--hook"],
        &[("PATH", &fakebin)],
        "",
    );
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(combined(&out).contains("1.18.29"), "{}", combined(&out));
    assert!(!p.dir.join(".opencode/plugins/dene.ts").exists());
    // Hook failure happens before instructions are written.
    assert!(!p.dir.join("AGENTS.md").exists());
}

#[cfg(unix)]
#[test]
fn init_opencode_accepts_new_version() {
    let p = Proj::new("init-opencode-new");
    let fakebin = fake_opencode(&p.tmpdir.join("bin"), "2.5.1");
    let out = dene_env(
        &p,
        &["init", "--opencode", "--hook"],
        &[("PATH", &fakebin)],
        "",
    );
    assert!(out.status.success(), "{}", combined(&out));
    assert!(p.dir.join(".opencode/plugins/dene.ts").exists());
}

#[test]
fn init_opencode_refuses_overwrite_and_uninstalls_clean() {
    let p = Proj::new("init-opencode-guard");
    fs::create_dir_all(p.dir.join(".opencode/plugins")).unwrap();
    fs::write(p.dir.join(".opencode/plugins/dene.ts"), "// mine\n").unwrap();
    let out = p.dene(&["init", "--opencode", "--hook"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        combined(&out).contains("refusing to overwrite"),
        "{}",
        combined(&out)
    );
    assert_eq!(
        fs::read_to_string(p.dir.join(".opencode/plugins/dene.ts")).unwrap(),
        "// mine\n"
    );

    // Uninstall of a modified file leaves it in place.
    let out = p.dene(&["init", "--opencode", "--uninstall"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(p.dir.join(".opencode/plugins/dene.ts").exists());

    // Fresh install then uninstall removes the shipped file.
    let p2 = Proj::new("init-opencode-uninstall");
    assert!(
        p2.dene(&["init", "--opencode", "--hook"], "")
            .status
            .success()
    );
    let out = p2.dene(&["init", "--opencode", "--uninstall"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(!p2.dir.join(".opencode/plugins/dene.ts").exists());

    // Uninstall when absent is a no-op success.
    let out = p2.dene(&["init", "--opencode", "--uninstall"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(
        combined(&out).contains("no OpenCode plugin found"),
        "{}",
        combined(&out)
    );
}

#[cfg(unix)]
#[test]
fn init_opencode_blocked_paths_error() {
    let p = Proj::new("init-opencode-blocked");
    fs::write(p.dir.join(".opencode"), "i am a file").unwrap();
    let out = p.dene(&["init", "--opencode", "--hook"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(combined(&out).contains("cannot read"), "{}", combined(&out));
    let out = p.dene(&["init", "--opencode", "--uninstall"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
}

#[cfg(unix)]
#[test]
fn init_opencode_readonly_parent_errors() {
    if running_as_root() {
        return;
    }
    use std::os::unix::fs::PermissionsExt;
    let p = Proj::new("init-opencode-ro");
    fs::create_dir_all(p.dir.join(".opencode")).unwrap();
    fs::set_permissions(p.dir.join(".opencode"), fs::Permissions::from_mode(0o555)).unwrap();
    let out = p.dene(&["init", "--opencode", "--hook"], "");
    fs::set_permissions(p.dir.join(".opencode"), fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        combined(&out).contains("cannot create"),
        "{}",
        combined(&out)
    );
}

#[test]
fn init_show_reports_opencode() {
    let p = Proj::new("init-show-opencode");
    let out = p.dene(&["init", "--show", "--opencode"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(
        combined(&out).contains("OpenCode: not installed"),
        "{}",
        combined(&out)
    );
    assert!(
        p.dene(&["init", "--opencode", "--hook"], "")
            .status
            .success()
    );
    let out = p.dene(&["init", "--show", "--opencode"], "");
    assert!(
        combined(&out).contains("OpenCode: installed"),
        "{}",
        combined(&out)
    );
}

#[test]
fn init_show_opencode_unavailable_without_home() {
    let p = Proj::new("init-show-oc-unavail");
    let out = dene_env(
        &p,
        &["init", "--show", "--opencode", "--global"],
        &[("HOME", ""), ("XDG_CONFIG_HOME", "")],
        "",
    );
    assert!(out.status.success(), "{}", combined(&out));
    assert!(
        combined(&out).contains("OpenCode: unavailable"),
        "{}",
        combined(&out)
    );
}

#[test]
fn hook_opencode_argv_mode() {
    let p = Proj::new("hook-opencode");
    // Mutating command -> rewritten answer.
    let out = p.dene(&["hook", "opencode", "cargo test"], "");
    assert!(out.status.success(), "{}", combined(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        v["command"]
            .as_str()
            .unwrap()
            .contains("run --apply -- sh -c 'cargo test'"),
        "{v}"
    );
    // Read-only -> {} passthrough.
    let out = p.dene(&["hook", "opencode", "ls -la"], "");
    assert_eq!(out.stdout, b"{}\n");
    // Capability probe used by the plugin: --help must exit 0.
    let out = p.dene(&["hook", "opencode", "--help"], "");
    assert!(out.status.success(), "{}", combined(&out));
}

#[test]
fn init_opencode_global_without_home_or_xdg_errors() {
    let p = Proj::new("init-opencode-nohome");
    let out = dene_env(
        &p,
        &["init", "--opencode", "--global", "--hook"],
        &[("HOME", ""), ("XDG_CONFIG_HOME", "")],
        "",
    );
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        combined(&out).contains("HOME is not set"),
        "{}",
        combined(&out)
    );
    let out = dene_env(
        &p,
        &["init", "--opencode", "--global", "--uninstall"],
        &[("HOME", ""), ("XDG_CONFIG_HOME", "")],
        "",
    );
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
}

#[cfg(unix)]
#[test]
fn init_opencode_readonly_plugins_dir_errors() {
    use std::os::unix::fs::PermissionsExt;
    let p = Proj::new("init-opencode-rodir");
    fs::create_dir_all(p.dir.join(".opencode/plugins")).unwrap();
    fs::set_permissions(
        p.dir.join(".opencode/plugins"),
        fs::Permissions::from_mode(0o555),
    )
    .unwrap();
    let out = p.dene(&["init", "--opencode", "--hook"], "");
    fs::set_permissions(
        p.dir.join(".opencode/plugins"),
        fs::Permissions::from_mode(0o755),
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
fn init_opencode_uninstall_remove_failure_errors() {
    use std::os::unix::fs::PermissionsExt;
    let p = Proj::new("init-opencode-uninstall-ro");
    assert!(
        p.dene(&["init", "--opencode", "--hook"], "")
            .status
            .success()
    );
    fs::set_permissions(
        p.dir.join(".opencode/plugins"),
        fs::Permissions::from_mode(0o555),
    )
    .unwrap();
    let out = p.dene(&["init", "--opencode", "--uninstall"], "");
    fs::set_permissions(
        p.dir.join(".opencode/plugins"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        combined(&out).contains("cannot remove"),
        "{}",
        combined(&out)
    );
    assert!(p.dir.join(".opencode/plugins/dene.ts").exists());
}

#[cfg(unix)]
#[test]
fn init_opencode_uninstall_blocked_path_errors() {
    let p = Proj::new("init-opencode-uninstall-blocked");
    fs::write(p.dir.join(".opencode"), "i am a file").unwrap();
    let out = p.dene(&["init", "--opencode", "--uninstall"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(combined(&out).contains("cannot read"), "{}", combined(&out));
}

#[test]
fn init_codex_hook_install_show_uninstall() {
    let p = Proj::new("init-codex-hook");
    let out = p.dene(&["init", "--codex", "--hook"], "");
    assert!(out.status.success(), "{}", combined(&out));
    let hooks: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(p.dir.join(".codex/hooks.json")).unwrap())
            .unwrap();
    let entry = &hooks["hooks"]["PreToolUse"][0];
    assert_eq!(entry["matcher"], "Bash");
    assert_eq!(hooks["hooks"]["SessionStart"].as_array().unwrap().len(), 1);
    assert_eq!(
        hooks["hooks"]["UserPromptSubmit"].as_array().unwrap().len(),
        1
    );
    assert!(
        entry["hooks"][0]["command"]
            .as_str()
            .unwrap()
            .ends_with(" hook codex")
    );
    // Project scope installs the bare `dene` command (portable).
    assert!(
        entry["hooks"][0]["command"]
            .as_str()
            .unwrap()
            .starts_with("dene ")
    );

    let out = p.dene(&["init", "--show", "--codex"], "");
    let text = combined(&out);
    assert!(text.contains("Codex: installed"), "{text}");
    assert!(text.contains("hook: installed"), "{text}");

    let out = p.dene(&["init", "--codex", "--uninstall"], "");
    assert!(out.status.success(), "{}", combined(&out));
    let hooks: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(p.dir.join(".codex/hooks.json")).unwrap())
            .unwrap();
    assert!(hooks.get("hooks").is_none(), "hooks pruned: {hooks}");
    assert!(!p.dir.join("AGENTS.md").exists());
}

#[cfg(unix)]
#[test]
fn init_codex_refuses_symlinked_hooks_file() {
    let p = Proj::new("init-codex-symlink");
    let victim = p.tmpdir.join("victim-hooks.json");
    fs::write(&victim, "{}\n").unwrap();
    fs::create_dir_all(p.dir.join(".codex")).unwrap();
    std::os::unix::fs::symlink(&victim, p.dir.join(".codex/hooks.json")).unwrap();
    let out = p.dene(&["init", "--codex", "--hook"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(combined(&out).contains("symlinked"), "{}", combined(&out));
    assert_eq!(fs::read_to_string(&victim).unwrap(), "{}\n");
    assert!(!p.dir.join("AGENTS.md").exists());
}

#[test]
fn init_copilot_hook_project_and_global() {
    let p = Proj::new("init-copilot-hook");
    let out = p.dene(&["init", "--copilot", "--hook"], "");
    assert!(out.status.success(), "{}", combined(&out));
    let hooks: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(p.dir.join(".github/hooks/dene.json")).unwrap())
            .unwrap();
    assert_eq!(hooks["version"], 1);
    let entry = &hooks["hooks"]["preToolUse"][0];
    // Fail-open shell wrapper: if dene is missing the hook exits 0
    // instead of failing closed and denying every Bash call.
    let cmd = entry["command"].as_str().unwrap();
    assert!(cmd.contains("exec dene hook copilot"), "{cmd}");
    assert!(cmd.contains("|| exit 0"), "{cmd}");
    assert_eq!(entry["matcher"], "bash|run_in_terminal");
    assert!(entry.get("exec").is_none());

    let out = p.dene(&["init", "--copilot", "--uninstall"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(!p.dir.join(".github/hooks/dene.json").exists());

    // Global scope lands under $HOME/.copilot with an absolute exec path.
    let home = p.tmpdir.join("home");
    fs::create_dir_all(&home).unwrap();
    let home_s = home.to_str().unwrap().to_string();
    let out = dene_env(
        &p,
        &["init", "--copilot", "--global", "--hook"],
        &[("HOME", &home_s), ("COPILOT_HOME", "")],
        "",
    );
    assert!(out.status.success(), "{}", combined(&out));
    let hooks: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(home.join(".copilot/hooks/dene.json")).unwrap())
            .unwrap();
    let cmd = hooks["hooks"]["preToolUse"][0]["command"].as_str().unwrap();
    assert!(cmd.contains("exec /"), "global command is absolute: {cmd}");
    assert!(cmd.contains(" hook copilot"), "{cmd}");
}

#[test]
fn init_copilot_refuses_overwrite_modified_hook_file() {
    let p = Proj::new("init-copilot-guard");
    fs::create_dir_all(p.dir.join(".github/hooks")).unwrap();
    fs::write(p.dir.join(".github/hooks/dene.json"), "// mine\n").unwrap();
    let out = p.dene(&["init", "--copilot", "--hook"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        combined(&out).contains("refusing to overwrite"),
        "{}",
        combined(&out)
    );
    // Uninstall also leaves a modified file in place.
    let out = p.dene(&["init", "--copilot", "--uninstall"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert_eq!(
        fs::read_to_string(p.dir.join(".github/hooks/dene.json")).unwrap(),
        "// mine\n"
    );
}

#[test]
fn init_cursor_hook_merges_and_uninstalls() {
    let p = Proj::new("init-cursor-hook");
    fs::create_dir_all(p.dir.join(".cursor")).unwrap();
    fs::write(
        p.dir.join(".cursor/hooks.json"),
        "{\"hooks\": {\"preToolUse\": [{\"command\": \"other\", \"matcher\": \"Shell\"}]}}\n",
    )
    .unwrap();
    let out = p.dene(&["init", "--cursor", "--hook"], "");
    assert!(out.status.success(), "{}", combined(&out));
    let hooks: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(p.dir.join(".cursor/hooks.json")).unwrap())
            .unwrap();
    assert_eq!(hooks["version"], 1);
    let arr = hooks["hooks"]["preToolUse"].as_array().unwrap();
    assert_eq!(arr.len(), 2, "existing entry preserved: {hooks}");
    assert!(arr.iter().any(|e| {
        e["command"]
            .as_str()
            .is_some_and(|c| c.ends_with(" hook cursor"))
    }));

    let out = p.dene(&["init", "--cursor", "--uninstall"], "");
    assert!(out.status.success(), "{}", combined(&out));
    let hooks: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(p.dir.join(".cursor/hooks.json")).unwrap())
            .unwrap();
    let arr = hooks["hooks"]["preToolUse"].as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["command"], "other");
}

#[test]
fn init_cursor_global_hook_only() {
    let p = Proj::new("init-cursor-global");
    let home = p.tmpdir.join("home");
    fs::create_dir_all(&home).unwrap();
    let home_s = home.to_str().unwrap().to_string();
    let out = dene_env(
        &p,
        &["init", "--cursor", "--global", "--hook"],
        &[("HOME", &home_s)],
        "",
    );
    assert!(out.status.success(), "{}", combined(&out));
    assert_eq!(
        combined(&out).matches("project-scoped").count(),
        1,
        "{}",
        combined(&out)
    );
    let hooks: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(home.join(".cursor/hooks.json")).unwrap())
            .unwrap();
    assert_eq!(hooks["version"], 1);
    assert!(
        hooks["hooks"]["preToolUse"][0]["command"]
            .as_str()
            .unwrap()
            .contains("hook cursor")
    );
    // No instructions file is written at global scope for Cursor.
    assert!(!home.join(".cursor/rules/dene.mdc").exists());
    // --show still reports the global hook state.
    let out = dene_env(
        &p,
        &["init", "--show", "--global", "--cursor"],
        &[("HOME", &home_s)],
        "",
    );
    assert!(out.status.success(), "{}", combined(&out));
    assert!(
        combined(&out).contains("hook: installed"),
        "{}",
        combined(&out)
    );
    // Global uninstall removes the hook (no instructions involved).
    let out = dene_env(
        &p,
        &["init", "--cursor", "--global", "--uninstall"],
        &[("HOME", &home_s)],
        "",
    );
    assert!(out.status.success(), "{}", combined(&out));
}

#[test]
fn hook_codex_copilot_cursor_protocols() {
    let p = Proj::new("hook-protocols");
    // Codex: Claude shape in, allow + updatedInput out.
    let out = p.dene(
        &["hook", "codex"],
        r#"{"tool_name": "Bash", "tool_input": {"command": "cargo test"}}"#,
    );
    assert!(out.status.success(), "{}", combined(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["hookSpecificOutput"]["permissionDecision"], "allow");
    assert!(
        v["hookSpecificOutput"]["updatedInput"]["command"]
            .as_str()
            .unwrap()
            .contains("run --apply")
    );

    // Copilot camelCase: modifiedArgs out, other fields preserved.
    let out = p.dene(
        &["hook", "copilot"],
        r#"{"toolName": "bash", "toolArgs": {"command": "cargo test", "description": "d"}}"#,
    );
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(v.get("permissionDecision").is_none(), "{v}");
    assert_eq!(v["modifiedArgs"]["description"], "d");
    assert!(
        v["modifiedArgs"]["command"]
            .as_str()
            .unwrap()
            .contains("run --apply")
    );

    // Copilot PascalCase: hookSpecificOutput.updatedInput out.
    let out = p.dene(
        &["hook", "copilot"],
        r#"{"tool_name": "Bash", "tool_input": {"command": "cargo test"}}"#,
    );
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        v["hookSpecificOutput"]["updatedInput"]["command"]
            .as_str()
            .unwrap()
            .contains("run --apply")
    );

    // Cursor: flat permission + updated_input, other fields preserved.
    let out = p.dene(
        &["hook", "cursor"],
        r#"{"tool_name": "Shell", "tool_input": {"command": "cargo test", "working_directory": "/w"}}"#,
    );
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["permission"], "allow");
    assert_eq!(v["updated_input"]["working_directory"], "/w");
    assert!(
        v["updated_input"]["command"]
            .as_str()
            .unwrap()
            .contains("run --apply")
    );
}

#[test]
fn init_codex_reinstall_and_error_paths() {
    let p = Proj::new("init-codex-errors");
    assert!(p.dene(&["init", "--codex", "--hook"], "").status.success());
    let out = p.dene(&["init", "--codex", "--hook"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(
        combined(&out).contains("already registered"),
        "{}",
        combined(&out)
    );
    // Second uninstall: nothing left to remove, still success.
    assert!(
        p.dene(&["init", "--codex", "--uninstall"], "")
            .status
            .success()
    );
    let out = p.dene(&["init", "--codex", "--uninstall"], "");
    assert!(out.status.success(), "{}", combined(&out));
}

#[cfg(unix)]
#[test]
fn init_codex_hook_error_paths() {
    // hooks.json is a directory: install read fails.
    let p = Proj::new("init-codex-hookdir");
    fs::create_dir_all(p.dir.join(".codex/hooks.json")).unwrap();
    let out = p.dene(&["init", "--codex", "--hook"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(combined(&out).contains("cannot read"), "{}", combined(&out));
    // Uninstall with unreadable settings silently skips hook removal.
    let out = p.dene(&["init", "--codex", "--uninstall"], "");
    assert!(out.status.success(), "{}", combined(&out));

    // Invalid JSON: install merge fails; uninstall leaves file alone.
    let p = Proj::new("init-codex-badjson");
    fs::create_dir_all(p.dir.join(".codex")).unwrap();
    fs::write(p.dir.join(".codex/hooks.json"), "not json").unwrap();
    let out = p.dene(&["init", "--codex", "--hook"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    let out = p.dene(&["init", "--codex", "--uninstall"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert_eq!(
        fs::read_to_string(p.dir.join(".codex/hooks.json")).unwrap(),
        "not json"
    );

    // Readonly hooks.json: write fails.
    let p = Proj::new("init-codex-ro");
    fs::create_dir_all(p.dir.join(".codex")).unwrap();
    fs::write(p.dir.join(".codex/hooks.json"), "{}\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(
        p.dir.join(".codex/hooks.json"),
        fs::Permissions::from_mode(0o444),
    )
    .unwrap();
    let out = p.dene(&["init", "--codex", "--hook"], "");
    fs::set_permissions(
        p.dir.join(".codex/hooks.json"),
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
fn init_codex_uninstall_leaves_symlinked_hooks() {
    let p = Proj::new("init-codex-symlink-uninstall");
    let victim = p.tmpdir.join("victim-hooks.json");
    fs::write(&victim, "{}\n").unwrap();
    fs::create_dir_all(p.dir.join(".codex")).unwrap();
    std::os::unix::fs::symlink(&victim, p.dir.join(".codex/hooks.json")).unwrap();
    let out = p.dene(&["init", "--codex", "--uninstall"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(combined(&out).contains("leaving"), "{}", combined(&out));
    assert_eq!(fs::read_to_string(&victim).unwrap(), "{}\n");
}

#[test]
fn init_copilot_reinstall_and_error_paths() {
    let p = Proj::new("init-copilot-errors");
    assert!(
        p.dene(&["init", "--copilot", "--hook"], "")
            .status
            .success()
    );
    let out = p.dene(&["init", "--copilot", "--hook"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(
        combined(&out).contains("already installed"),
        "{}",
        combined(&out)
    );
    // Second uninstall: absent is a no-op success.
    assert!(
        p.dene(&["init", "--copilot", "--uninstall"], "")
            .status
            .success()
    );
    let out = p.dene(&["init", "--copilot", "--uninstall"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(
        combined(&out).contains("no Copilot hook found"),
        "{}",
        combined(&out)
    );
}

#[cfg(unix)]
#[test]
fn init_copilot_hook_error_paths() {
    // dene.json is a directory: install read fails; uninstall read fails.
    let p = Proj::new("init-copilot-dir");
    fs::create_dir_all(p.dir.join(".github/hooks/dene.json")).unwrap();
    let out = p.dene(&["init", "--copilot", "--hook"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    let out = p.dene(&["init", "--copilot", "--uninstall"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));

    // Valid JSON but not ours: install refuses, uninstall leaves it.
    let p = Proj::new("init-copilot-notours");
    fs::create_dir_all(p.dir.join(".github/hooks")).unwrap();
    fs::write(
        p.dir.join(".github/hooks/dene.json"),
        "{\"version\": 1, \"hooks\": {\"preToolUse\": [{\"type\": \"command\", \"exec\": \"echo\"}]}}\n",
    )
    .unwrap();
    let out = p.dene(&["init", "--copilot", "--hook"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    let out = p.dene(&["init", "--copilot", "--uninstall"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(p.dir.join(".github/hooks/dene.json").exists());

    // Readonly hooks dir: write fails on install.
    if !running_as_root() {
        use std::os::unix::fs::PermissionsExt;
        let p = Proj::new("init-copilot-ro");
        fs::create_dir_all(p.dir.join(".github/hooks")).unwrap();
        fs::set_permissions(
            p.dir.join(".github/hooks"),
            fs::Permissions::from_mode(0o555),
        )
        .unwrap();
        let out = p.dene(&["init", "--copilot", "--hook"], "");
        fs::set_permissions(
            p.dir.join(".github/hooks"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
        assert!(
            combined(&out).contains("cannot write"),
            "{}",
            combined(&out)
        );
    }
}

#[cfg(unix)]
#[test]
fn init_copilot_uninstall_remove_failure_errors() {
    use std::os::unix::fs::PermissionsExt;
    let p = Proj::new("init-copilot-rmfail");
    assert!(
        p.dene(&["init", "--copilot", "--hook"], "")
            .status
            .success()
    );
    fs::set_permissions(
        p.dir.join(".github/hooks"),
        fs::Permissions::from_mode(0o555),
    )
    .unwrap();
    let out = p.dene(&["init", "--copilot", "--uninstall"], "");
    fs::set_permissions(
        p.dir.join(".github/hooks"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        combined(&out).contains("cannot remove"),
        "{}",
        combined(&out)
    );
    assert!(p.dir.join(".github/hooks/dene.json").exists());
}

#[test]
fn init_cursor_reinstall_and_error_paths() {
    let p = Proj::new("init-cursor-errors");
    assert!(p.dene(&["init", "--cursor", "--hook"], "").status.success());
    let out = p.dene(&["init", "--cursor", "--hook"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(
        combined(&out).contains("already registered"),
        "{}",
        combined(&out)
    );
    // Show reports the hook too.
    let out = p.dene(&["init", "--show", "--cursor"], "");
    assert!(
        combined(&out).contains("hook: installed"),
        "{}",
        combined(&out)
    );
    // Second uninstall is a quiet no-op.
    assert!(
        p.dene(&["init", "--cursor", "--uninstall"], "")
            .status
            .success()
    );
    let out = p.dene(&["init", "--cursor", "--uninstall"], "");
    assert!(out.status.success(), "{}", combined(&out));
}

#[cfg(unix)]
#[test]
fn init_cursor_hook_error_paths() {
    // hooks.json is a directory: install read fails, uninstall skips silently.
    let p = Proj::new("init-cursor-dir");
    fs::create_dir_all(p.dir.join(".cursor/hooks.json")).unwrap();
    let out = p.dene(&["init", "--cursor", "--hook"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    let out = p.dene(&["init", "--cursor", "--uninstall"], "");
    assert!(out.status.success(), "{}", combined(&out));

    // Invalid JSON: install merge fails; uninstall leaves it alone.
    let p = Proj::new("init-cursor-badjson");
    fs::create_dir_all(p.dir.join(".cursor")).unwrap();
    fs::write(p.dir.join(".cursor/hooks.json"), "not json").unwrap();
    let out = p.dene(&["init", "--cursor", "--hook"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    let out = p.dene(&["init", "--cursor", "--uninstall"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert_eq!(
        fs::read_to_string(p.dir.join(".cursor/hooks.json")).unwrap(),
        "not json"
    );

    // Readonly hooks.json: write fails.
    if !running_as_root() {
        use std::os::unix::fs::PermissionsExt;
        let p = Proj::new("init-cursor-ro");
        fs::create_dir_all(p.dir.join(".cursor")).unwrap();
        fs::write(p.dir.join(".cursor/hooks.json"), "{}\n").unwrap();
        fs::set_permissions(
            p.dir.join(".cursor/hooks.json"),
            fs::Permissions::from_mode(0o444),
        )
        .unwrap();
        let out = p.dene(&["init", "--cursor", "--hook"], "");
        fs::set_permissions(
            p.dir.join(".cursor/hooks.json"),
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
}

#[test]
fn init_codex_uninstall_absent_file_is_noop() {
    let p = Proj::new("init-codex-uninstall-absent");
    let out = p.dene(&["init", "--codex", "--uninstall"], "");
    assert!(out.status.success(), "{}", combined(&out));
}

#[test]
fn init_copilot_show_and_nonarray_uninstall() {
    let p = Proj::new("init-copilot-show");
    assert!(
        p.dene(&["init", "--copilot", "--hook"], "")
            .status
            .success()
    );
    let out = p.dene(&["init", "--show", "--copilot"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(
        combined(&out).contains("hook: installed"),
        "{}",
        combined(&out)
    );

    let p = Proj::new("init-copilot-nonarray");
    fs::create_dir_all(p.dir.join(".github/hooks")).unwrap();
    fs::write(
        p.dir.join(".github/hooks/dene.json"),
        "{\"hooks\": {\"preToolUse\": 42}}\n",
    )
    .unwrap();
    let out = p.dene(&["init", "--copilot", "--uninstall"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(p.dir.join(".github/hooks/dene.json").exists());
    let out = p.dene(&["init", "--copilot", "--hook"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
}

#[test]
fn hook_env_switches_and_unknown_agent() {
    let p = Proj::new("hook-env");
    let bash = r#"{"tool_name": "Bash", "tool_input": {"command": "cargo test"}}"#;
    // Session-wide opt-out: env DENE_NO_HOOK=1 disables every agent.
    let out = dene_env(&p, &["hook", "claude"], &[("DENE_NO_HOOK", "1")], bash);
    assert!(out.status.success(), "{}", combined(&out));
    assert!(out.stdout.is_empty(), "{}", combined(&out));
    let out = dene_env(
        &p,
        &["hook", "opencode", "cargo test"],
        &[("DENE_NO_HOOK", "1")],
        "",
    );
    assert_eq!(out.stdout, b"{}\n", "{}", combined(&out));
    // Headless Claude (-p) escape hatch: explicit allow instead of ask.
    let out = dene_env(&p, &["hook", "claude"], &[("DENE_HOOK_ALLOW", "1")], bash);
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["hookSpecificOutput"]["permissionDecision"], "allow");
    // Unknown agent is a usage error, never a silent Claude fallback.
    let out = p.dene(&["hook", "bogus"], bash);
    assert_eq!(out.status.code(), Some(2), "{}", combined(&out));
    assert!(out.stdout.is_empty(), "{}", combined(&out));
}

#[test]
fn hook_oversized_stdin_passes_through() {
    let p = Proj::new("hook-bigstdin");
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_dene"));
    cmd.args(["hook", "claude"])
        .current_dir(&p.dir)
        .env("TMPDIR", &p.tmpdir)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let payload = format!(
        r#"{{"tool_name": "Bash", "tool_input": {{"command": "cargo test", "pad": "{}"}}}}"#,
        "x".repeat(1_100_000)
    );
    let writer = std::thread::spawn(move || {
        use std::io::Write;
        let _ = stdin.write_all(payload.as_bytes());
    });
    let out = child.wait_with_output().unwrap();
    let _ = writer.join();
    assert!(out.status.success(), "{}", combined(&out));
    assert!(out.stdout.is_empty(), "{}", combined(&out));
}

#[test]
fn init_copilot_cleans_legacy_instructions_path() {
    let p = Proj::new("init-copilot-legacy");
    // Pre-fix installs wrote the (unread-by-Copilot-CLI) legacy path.
    p.write(
        ".github/muse-instructions.md",
        "# Mine\n\n<!-- dene:agent -->\nlegacy block\n<!-- /dene:agent -->\n",
    );
    let out = p.dene(&["init", "--copilot", "--uninstall"], "");
    assert!(out.status.success(), "{}", combined(&out));
    let legacy = fs::read_to_string(p.dir.join(".github/muse-instructions.md")).unwrap();
    assert!(!legacy.contains("dene:agent"), "{legacy}");
    assert!(legacy.contains("# Mine"), "{legacy}");

    // Only our legacy block left: the file is deleted outright.
    p.write(
        ".github/muse-instructions.md",
        "<!-- dene:agent -->\nlegacy block\n<!-- /dene:agent -->\n",
    );
    let out = p.dene(&["init", "--copilot", "--uninstall"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(!p.dir.join(".github/muse-instructions.md").exists());

    // Absent legacy file, and one without our block: both no-ops.
    let out = p.dene(&["init", "--copilot", "--uninstall"], "");
    assert!(out.status.success(), "{}", combined(&out));
    p.write(".github/muse-instructions.md", "# Only mine\n");
    let out = p.dene(&["init", "--copilot", "--uninstall"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert_eq!(
        fs::read_to_string(p.dir.join(".github/muse-instructions.md")).unwrap(),
        "# Only mine\n"
    );
}

#[test]
fn init_cursor_empty_existing_file_gets_frontmatter() {
    let p = Proj::new("init-cursor-empty");
    fs::create_dir_all(p.dir.join(".cursor/rules")).unwrap();
    fs::write(p.dir.join(".cursor/rules/dene.mdc"), "").unwrap();
    let out = p.dene(&["init", "--cursor"], "");
    assert!(out.status.success(), "{}", combined(&out));
    let rule = fs::read_to_string(p.dir.join(".cursor/rules/dene.mdc")).unwrap();
    assert!(rule.starts_with("---\ndescription:"), "{rule}");
}

#[test]
fn init_shared_agents_md_uninstalls_independently() {
    let p = Proj::new("init-shared-agents");
    let out = p.dene(&["init", "--codex", "--opencode"], "");
    assert!(out.status.success(), "{}", combined(&out));
    let agents = fs::read_to_string(p.dir.join("AGENTS.md")).unwrap();
    assert!(agents.contains("<!-- dene:agent:codex -->"), "{agents}");
    assert!(agents.contains("<!-- dene:agent:opencode -->"), "{agents}");

    let out = p.dene(&["init", "--codex", "--uninstall"], "");
    assert!(out.status.success(), "{}", combined(&out));
    let agents = fs::read_to_string(p.dir.join("AGENTS.md")).unwrap();
    assert!(!agents.contains("dene:agent:codex"), "{agents}");
    assert!(agents.contains("<!-- dene:agent:opencode -->"), "{agents}");

    let out = p.dene(&["init", "--opencode", "--uninstall"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(!p.dir.join("AGENTS.md").exists());
}

#[test]
fn init_codex_replaces_stale_hook_path() {
    let p = Proj::new("init-codex-stale");
    fs::create_dir_all(p.dir.join(".codex")).unwrap();
    fs::write(
        p.dir.join(".codex/hooks.json"),
        "{\"hooks\": {\"PreToolUse\": [{\"matcher\": \"Bash\", \"hooks\": [{\"type\": \"command\", \"command\": \"/old/dene hook codex\"}]}]}}\n",
    )
    .unwrap();
    let out = p.dene(&["init", "--codex", "--hook"], "");
    assert!(out.status.success(), "{}", combined(&out));
    let hooks: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(p.dir.join(".codex/hooks.json")).unwrap())
            .unwrap();
    let arr = hooks["hooks"]["PreToolUse"].as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["hooks"][0]["command"], "dene hook codex");
    assert!(combined(&out).contains("/hooks"), "{}", combined(&out));
}

#[test]
fn init_copilot_updates_stale_hook_file() {
    let p = Proj::new("init-copilot-stale");
    fs::create_dir_all(p.dir.join(".github/hooks")).unwrap();
    // Old shipped format (exec form) pointing at a previous binary.
    fs::write(
        p.dir.join(".github/hooks/dene.json"),
        "{\"version\": 1, \"hooks\": {\"preToolUse\": [{\"type\": \"command\", \"exec\": \"/old/dene\", \"args\": [\"hook\", \"copilot\"]}]}}\n",
    )
    .unwrap();
    let out = p.dene(&["init", "--copilot", "--hook"], "");
    assert!(out.status.success(), "{}", combined(&out));
    let hooks: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(p.dir.join(".github/hooks/dene.json")).unwrap())
            .unwrap();
    let cmd = hooks["hooks"]["preToolUse"][0]["command"].as_str().unwrap();
    assert!(cmd.contains("exec dene hook copilot"), "{cmd}");
}

#[test]
fn init_copilot_uninstall_preserves_user_entries() {
    let p = Proj::new("init-copilot-preserve");
    assert!(
        p.dene(&["init", "--copilot", "--hook"], "")
            .status
            .success()
    );
    let path = p.dir.join(".github/hooks/dene.json");
    let mut hooks: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    hooks["hooks"]["preToolUse"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({"type": "command", "exec": "echo", "args": ["mine"]}));
    fs::write(&path, serde_json::to_string_pretty(&hooks).unwrap()).unwrap();
    let out = p.dene(&["init", "--copilot", "--uninstall"], "");
    assert!(out.status.success(), "{}", combined(&out));
    let hooks: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    let arr = hooks["hooks"]["preToolUse"].as_array().unwrap();
    assert_eq!(arr.len(), 1, "{hooks}");
    assert_eq!(arr[0]["exec"], "echo");
}

#[cfg(unix)]
#[test]
fn init_copilot_uninstall_rewrite_failure_errors() {
    use std::os::unix::fs::PermissionsExt;
    let p = Proj::new("init-copilot-rewrite-ro");
    assert!(
        p.dene(&["init", "--copilot", "--hook"], "")
            .status
            .success()
    );
    let path = p.dir.join(".github/hooks/dene.json");
    let mut hooks: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    hooks["hooks"]["preToolUse"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({"type": "command", "exec": "echo", "args": ["mine"]}));
    fs::write(&path, serde_json::to_string_pretty(&hooks).unwrap()).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();
    let out = p.dene(&["init", "--copilot", "--uninstall"], "");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        combined(&out).contains("cannot write"),
        "{}",
        combined(&out)
    );
}

#[cfg(unix)]
#[test]
fn init_project_hook_symlinks_refused() {
    // Cursor: symlinked hooks.json must not be written through.
    let p = Proj::new("init-cursor-symlink");
    let victim = p.tmpdir.join("victim-cursor.json");
    fs::write(&victim, "{\"version\": 1, \"hooks\": {}}\n").unwrap();
    fs::create_dir_all(p.dir.join(".cursor")).unwrap();
    std::os::unix::fs::symlink(&victim, p.dir.join(".cursor/hooks.json")).unwrap();
    let out = p.dene(&["init", "--cursor", "--hook"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(combined(&out).contains("symlinked"), "{}", combined(&out));
    assert_eq!(
        fs::read_to_string(&victim).unwrap(),
        "{\"version\": 1, \"hooks\": {}}\n"
    );
    assert!(!p.dir.join(".cursor/rules/dene.mdc").exists());

    // Copilot: same guard on the managed hook file.
    let p = Proj::new("init-copilot-symlink");
    let victim = p.tmpdir.join("victim-copilot.json");
    fs::write(&victim, "{}\n").unwrap();
    fs::create_dir_all(p.dir.join(".github/hooks")).unwrap();
    std::os::unix::fs::symlink(&victim, p.dir.join(".github/hooks/dene.json")).unwrap();
    let out = p.dene(&["init", "--copilot", "--hook"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(combined(&out).contains("symlinked"), "{}", combined(&out));
    assert_eq!(fs::read_to_string(&victim).unwrap(), "{}\n");
    assert!(!p.dir.join(".github/copilot-instructions.md").exists());
}

#[cfg(unix)]
#[test]
fn init_uninstall_readonly_hook_file_errors() {
    use std::os::unix::fs::PermissionsExt;
    // Claude settings.
    let p = Proj::new("init-uninstall-ro-claude");
    assert!(p.dene(&["init", "--claude", "--hook"], "").status.success());
    let settings = p.dir.join(".claude/settings.json");
    fs::set_permissions(&settings, fs::Permissions::from_mode(0o444)).unwrap();
    let out = p.dene(&["init", "--claude", "--uninstall"], "");
    fs::set_permissions(&settings, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        combined(&out).contains("cannot write"),
        "{}",
        combined(&out)
    );

    // Codex hooks.json.
    let p = Proj::new("init-uninstall-ro-codex");
    assert!(p.dene(&["init", "--codex", "--hook"], "").status.success());
    let hooks = p.dir.join(".codex/hooks.json");
    fs::set_permissions(&hooks, fs::Permissions::from_mode(0o444)).unwrap();
    let out = p.dene(&["init", "--codex", "--uninstall"], "");
    fs::set_permissions(&hooks, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    let v: serde_json::Value = serde_json::from_str(&fs::read_to_string(&hooks).unwrap()).unwrap();
    assert!(
        v["hooks"]["PreToolUse"].as_array().is_some(),
        "hook still there: {v}"
    );

    // Cursor hooks.json.
    let p = Proj::new("init-uninstall-ro-cursor");
    assert!(p.dene(&["init", "--cursor", "--hook"], "").status.success());
    let hooks = p.dir.join(".cursor/hooks.json");
    fs::set_permissions(&hooks, fs::Permissions::from_mode(0o444)).unwrap();
    let out = p.dene(&["init", "--cursor", "--uninstall"], "");
    fs::set_permissions(&hooks, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        combined(&out).contains("cannot write"),
        "{}",
        combined(&out)
    );
}

#[cfg(unix)]
#[test]
fn init_uninstall_symlinked_instructions_left_alone() {
    let p = Proj::new("init-symlink-instructions");
    let victim = p.tmpdir.join("victim-agents.md");
    fs::write(
        &victim,
        "# Mine\n\n<!-- dene:agent:codex -->\nblock\n<!-- /dene:agent:codex -->\n",
    )
    .unwrap();
    fs::create_dir_all(p.dir.join("sub")).unwrap();
    std::os::unix::fs::symlink(&victim, p.dir.join("AGENTS.md")).unwrap();
    // With --hook the instructions symlink is refused before the
    // hook step runs (no .codex/hooks.json is written either).
    let out = p.dene(&["init", "--codex", "--hook"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(!p.dir.join(".codex/hooks.json").exists());
    let out = p.dene(&["init", "--codex", "--uninstall"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(combined(&out).contains("symlink"), "{}", combined(&out));
    assert!(
        fs::read_to_string(&victim)
            .unwrap()
            .contains("dene:agent:codex")
    );
    // Install through the symlink is refused outright.
    let out = p.dene(&["init", "--codex"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(combined(&out).contains("symlinked"), "{}", combined(&out));
}

#[test]
fn init_claude_uninstall_without_hook_entry_is_noop() {
    let p = Proj::new("init-claude-uninstall-nohook");
    fs::create_dir_all(p.dir.join(".claude")).unwrap();
    fs::write(
        p.dir.join(".claude/settings.json"),
        "{\"model\": \"opus\"}\n",
    )
    .unwrap();
    let out = p.dene(&["init", "--claude", "--uninstall"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert_eq!(
        fs::read_to_string(p.dir.join(".claude/settings.json")).unwrap(),
        "{\"model\": \"opus\"}\n"
    );
}

#[cfg(unix)]
#[test]
fn init_copilot_stale_update_readonly_errors() {
    use std::os::unix::fs::PermissionsExt;
    let p = Proj::new("init-copilot-stale-ro");
    fs::create_dir_all(p.dir.join(".github/hooks")).unwrap();
    let path = p.dir.join(".github/hooks/dene.json");
    fs::write(
        &path,
        "{\"version\": 1, \"hooks\": {\"preToolUse\": [{\"type\": \"command\", \"exec\": \"/old/dene\", \"args\": [\"hook\", \"copilot\"]}]}}\n",
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();
    let out = p.dene(&["init", "--copilot", "--hook"], "");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        combined(&out).contains("cannot write"),
        "{}",
        combined(&out)
    );
}

#[cfg(unix)]
#[test]
fn init_copilot_uninstall_symlinked_rewrite_left_alone() {
    let p = Proj::new("init-copilot-symlink-rewrite");
    assert!(
        p.dene(&["init", "--copilot", "--hook"], "")
            .status
            .success()
    );
    let path = p.dir.join(".github/hooks/dene.json");
    let mut hooks: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    hooks["hooks"]["preToolUse"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({"type": "command", "exec": "echo", "args": ["mine"]}));
    let victim = p.tmpdir.join("victim-copilot-rewrite.json");
    fs::write(&victim, serde_json::to_string_pretty(&hooks).unwrap()).unwrap();
    fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(&victim, &path).unwrap();
    let before = fs::read_to_string(&victim).unwrap();
    let out = p.dene(&["init", "--copilot", "--uninstall"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(combined(&out).contains("symlink"), "{}", combined(&out));
    assert_eq!(fs::read_to_string(&victim).unwrap(), before);
}

#[cfg(unix)]
#[test]
fn init_cursor_uninstall_symlinked_hooks_left_alone() {
    let p = Proj::new("init-cursor-symlink-uninstall");
    let victim = p.tmpdir.join("victim-cursor-uninstall.json");
    fs::write(&victim, "{\"version\": 1, \"hooks\": {}}\n").unwrap();
    fs::create_dir_all(p.dir.join(".cursor")).unwrap();
    std::os::unix::fs::symlink(&victim, p.dir.join(".cursor/hooks.json")).unwrap();
    let out = p.dene(&["init", "--cursor", "--uninstall"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(combined(&out).contains("symlink"), "{}", combined(&out));
    assert_eq!(
        fs::read_to_string(&victim).unwrap(),
        "{\"version\": 1, \"hooks\": {}}\n"
    );
}

#[cfg(unix)]
#[test]
fn init_opencode_symlinked_plugin_refused() {
    let p = Proj::new("init-opencode-symlink");
    let victim = p.tmpdir.join("victim-plugin.ts");
    fs::write(&victim, "// victim\n").unwrap();
    fs::create_dir_all(p.dir.join(".opencode/plugins")).unwrap();
    std::os::unix::fs::symlink(&victim, p.dir.join(".opencode/plugins/dene.ts")).unwrap();
    let out = p.dene(&["init", "--opencode", "--hook"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(combined(&out).contains("symlinked"), "{}", combined(&out));
    assert_eq!(fs::read_to_string(&victim).unwrap(), "// victim\n");
    assert!(!p.dir.join("AGENTS.md").exists());
}

#[cfg(unix)]
#[test]
fn init_copilot_uninstall_legacy_symlink_left_alone() {
    let p = Proj::new("init-copilot-legacy-symlink");
    let victim = p.tmpdir.join("victim-legacy.md");
    fs::write(
        &victim,
        "# Mine\n\n<!-- dene:agent -->\nblock\n<!-- /dene:agent -->\n",
    )
    .unwrap();
    fs::create_dir_all(p.dir.join(".github")).unwrap();
    std::os::unix::fs::symlink(&victim, p.dir.join(".github/muse-instructions.md")).unwrap();
    let before = fs::read_to_string(&victim).unwrap();
    let out = p.dene(&["init", "--copilot", "--uninstall"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert_eq!(fs::read_to_string(&victim).unwrap(), before);
}

#[test]
fn init_copilot_uninstall_legacy_is_directory_is_noop() {
    let p = Proj::new("init-copilot-legacy-dir");
    fs::create_dir_all(p.dir.join(".github/muse-instructions.md")).unwrap();
    let out = p.dene(&["init", "--copilot", "--uninstall"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(p.dir.join(".github/muse-instructions.md").is_dir());
}

#[test]
fn init_codex_bad_sessionstart_shape_errors() {
    let p = Proj::new("init-codex-bad-sessionstart");
    fs::create_dir_all(p.dir.join(".codex")).unwrap();
    fs::write(
        p.dir.join(".codex/hooks.json"),
        "{\"hooks\": {\"SessionStart\": 42}}\n",
    )
    .unwrap();
    let out = p.dene(&["init", "--codex", "--hook"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        combined(&out).contains("SessionStart"),
        "{}",
        combined(&out)
    );
    // Nothing was written: merge happens before any file write.
    assert_eq!(
        fs::read_to_string(p.dir.join(".codex/hooks.json")).unwrap(),
        "{\"hooks\": {\"SessionStart\": 42}}\n"
    );
    assert!(!p.dir.join("AGENTS.md").exists());
}

#[test]
fn init_codex_show_sessionstart_only_hook() {
    let p = Proj::new("init-codex-show-session");
    fs::create_dir_all(p.dir.join(".codex")).unwrap();
    fs::write(
        p.dir.join(".codex/hooks.json"),
        "{\"hooks\": {\"SessionStart\": [{\"hooks\": [{\"type\": \"command\", \"command\": \"dene hook codex\"}]}]}}\n",
    )
    .unwrap();
    let out = p.dene(&["init", "--show", "--codex"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(
        combined(&out).contains("hook: installed"),
        "{}",
        combined(&out)
    );
}

#[test]
fn init_codex_bad_userprompt_shape_errors() {
    let p = Proj::new("init-codex-bad-userprompt");
    fs::create_dir_all(p.dir.join(".codex")).unwrap();
    fs::write(
        p.dir.join(".codex/hooks.json"),
        "{\"hooks\": {\"UserPromptSubmit\": 42}}\n",
    )
    .unwrap();
    let out = p.dene(&["init", "--codex", "--hook"], "");
    assert_eq!(out.status.code(), Some(1), "{}", combined(&out));
    assert!(
        combined(&out).contains("UserPromptSubmit"),
        "{}",
        combined(&out)
    );
    assert_eq!(
        fs::read_to_string(p.dir.join(".codex/hooks.json")).unwrap(),
        "{\"hooks\": {\"UserPromptSubmit\": 42}}\n"
    );
    assert!(!p.dir.join("AGENTS.md").exists());
}

#[test]
fn init_codex_show_userprompt_only_hook() {
    let p = Proj::new("init-codex-show-userprompt");
    fs::create_dir_all(p.dir.join(".codex")).unwrap();
    fs::write(
        p.dir.join(".codex/hooks.json"),
        "{\"hooks\": {\"UserPromptSubmit\": [{\"hooks\": [{\"type\": \"command\", \"command\": \"dene hook codex\"}]}]}}\n",
    )
    .unwrap();
    let out = p.dene(&["init", "--show", "--codex"], "");
    assert!(out.status.success(), "{}", combined(&out));
    assert!(
        combined(&out).contains("hook: installed"),
        "{}",
        combined(&out)
    );
}
