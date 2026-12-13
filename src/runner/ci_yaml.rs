use crate::backend::{create_snapshot, unique_sandbox_path};
use crate::cache_bypass::{diff_excludes, snapshot_excludes};
use crate::cli::CiArgs;
use crate::diff_engine::{DiffReport, compute_diff, sync_dir};
use crate::runner::{
    apply_and_report, command_env, current_workspace, exit_code, report_error, run_inherit,
    run_shell_capture, run_shell_inherit,
};
use crate::ui;

// ---------- YAML parsing (serde_yaml) ----------
// Full YAML (anchors/aliases included) comes from serde_yaml; we
// specialise the GitHub Actions shape: jobs -> steps, env blocks at
// workflow/job/step level, defaults.run, strategy.matrix expansion,
// and ${{ matrix.* }} / ${{ env.* }} substitution.

use serde_yaml::{Mapping, Value};
use std::path::{Path, PathBuf};

#[derive(Debug, Default, Clone)]
pub struct Step {
    pub name: Option<String>,
    pub run: Option<String>,
    pub uses: Option<String>,
    pub env: Vec<(String, String)>,
    pub working_directory: Option<String>,
    pub shell: Option<String>,
    pub condition: Option<String>,
}

#[derive(Debug, Default, Clone)]
pub struct Job {
    /// Original job key in the workflow (what --job matches).
    pub id: String,
    /// Display name; for matrix jobs: "build (os=ubuntu, node=20)".
    pub name: String,
    pub env: Vec<(String, String)>,
    pub steps: Vec<Step>,
    pub working_directory: Option<String>,
    pub shell: Option<String>,
    /// Matrix variables for this job instance (empty without a matrix).
    pub matrix: Vec<(String, String)>,
}

#[derive(Debug, Default)]
pub struct Workflow {
    pub env: Vec<(String, String)>,
    pub jobs: Vec<Job>,
    pub working_directory: Option<String>,
    pub shell: Option<String>,
    pub parse_error: Option<String>,
}

fn as_map(value: &Value) -> Option<&Mapping> {
    value.as_mapping()
}

fn scalar(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn str_at(map: &Mapping, key: &str) -> Option<String> {
    map.get(key).and_then(scalar)
}

fn env_of(value: Option<&Value>) -> Vec<(String, String)> {
    let Some(map) = value.and_then(as_map) else {
        return Vec::new();
    };
    map.iter()
        .filter_map(|(k, v)| {
            let key = scalar(k)?;
            Some((key, scalar(v).unwrap_or_default()))
        })
        .collect()
}

/// (working_directory, shell) from a `defaults: { run: { ... } }` block.
fn defaults_of(map: &Mapping) -> (Option<String>, Option<String>) {
    let Some(run) = map
        .get("defaults")
        .and_then(as_map)
        .and_then(|d| d.get("run"))
        .and_then(as_map)
    else {
        return (None, None);
    };
    (str_at(run, "working-directory"), str_at(run, "shell"))
}

fn parse_steps(value: Option<&Value>) -> Vec<Step> {
    let Some(seq) = value.and_then(Value::as_sequence) else {
        return Vec::new();
    };
    seq.iter()
        .filter_map(as_map)
        .map(|m| Step {
            name: str_at(m, "name"),
            // Block scalars keep a trailing newline; trim it so the
            // script is what a shell would read from the step.
            run: str_at(m, "run").map(|r| r.trim_end_matches('\n').to_string()),
            uses: str_at(m, "uses"),
            env: env_of(m.get("env")),
            working_directory: str_at(m, "working-directory"),
            shell: str_at(m, "shell"),
            condition: str_at(m, "if"),
        })
        .collect()
}

/// Expand `strategy.matrix` into (display-name suffix vars) per job
/// instance. Without a matrix this is a single empty combination.
/// Handles `exclude` (drop matching combos) and `include` (merge into
/// the first matching combo, or append as a new combination).
fn expand_matrix(job_id: &str, strategy: Option<&Value>) -> Vec<(String, Vec<(String, String)>)> {
    let single = vec![(job_id.to_string(), Vec::new())];
    let Some(matrix) = strategy
        .and_then(as_map)
        .and_then(|s| s.get("matrix"))
        .and_then(as_map)
    else {
        return single;
    };
    let axes: Vec<(String, Vec<String>)> = matrix
        .iter()
        .filter(|(k, _)| scalar(k).is_some_and(|k| k != "include" && k != "exclude"))
        .map(|(k, v)| {
            let key = scalar(k).unwrap_or_default();
            let values: Vec<String> = match v {
                Value::Sequence(seq) => seq.iter().filter_map(scalar).collect(),
                other => scalar(other).into_iter().collect(),
            };
            (key, values)
        })
        .filter(|(_, values)| !values.is_empty())
        .collect();
    // With no axes, combinations come solely from `include` entries
    // below (an axis-less include merges into the single empty combo).
    let axis_keys: Vec<String> = axes.iter().map(|(k, _)| k.clone()).collect();

    // With axes, start from one empty combo and take the cartesian
    // product; with none, combinations come only from `include`.
    let mut combos: Vec<Vec<(String, String)>> = if axes.is_empty() {
        Vec::new()
    } else {
        vec![Vec::new()]
    };
    for (key, values) in &axes {
        let mut next = Vec::new();
        for combo in &combos {
            for value in values {
                let mut c = combo.clone();
                c.push((key.clone(), value.clone()));
                next.push(c);
            }
        }
        combos = next;
    }

    if let Some(excludes) = matrix.get("exclude").and_then(Value::as_sequence) {
        let excludes: Vec<Vec<(String, String)>> =
            excludes.iter().filter_map(as_map).map(pairs_of).collect();
        combos.retain(|combo| {
            !excludes.iter().any(|ex| {
                ex.iter()
                    .all(|(k, v)| combo.iter().any(|(ck, cv)| ck == k && cv == v))
            })
        });
    }

    if let Some(includes) = matrix.get("include").and_then(Value::as_sequence) {
        for inc in includes.iter().filter_map(as_map) {
            let pairs = pairs_of(inc);
            if axes.is_empty() {
                // No cartesian base to merge into: each include entry
                // is a combination of its own.
                combos.push(pairs);
                continue;
            }
            let (axis_pairs, extra_pairs): (Vec<_>, Vec<_>) =
                pairs.iter().partition(|(k, _)| axis_keys.contains(k));
            // GitHub applies include pairs to *every* combination whose
            // axis values match (not just the first); only when nothing
            // matches does include create a new combination.
            let matching: Vec<usize> = combos
                .iter()
                .enumerate()
                .filter(|(_, combo)| {
                    axis_pairs
                        .iter()
                        .all(|(k, v)| combo.iter().any(|(ck, cv)| ck == k && cv == v))
                })
                .map(|(i, _)| i)
                .collect();
            if matching.is_empty() {
                combos.push(pairs);
                continue;
            }
            for idx in matching {
                let combo = &mut combos[idx];
                for (k, v) in &extra_pairs {
                    if let Some(slot) = combo.iter_mut().find(|(ck, _)| ck == k) {
                        slot.1 = v.clone();
                    } else {
                        combo.push((k.clone(), v.clone()));
                    }
                }
            }
        }
    }

    if combos.is_empty() {
        combos.push(Vec::new());
    }
    combos
        .into_iter()
        .map(|vars| {
            if vars.is_empty() {
                (job_id.to_string(), vars)
            } else {
                let suffix = vars
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                (format!("{job_id} ({suffix})"), vars)
            }
        })
        .collect()
}

fn pairs_of(map: &Mapping) -> Vec<(String, String)> {
    map.iter()
        .filter_map(|(k, v)| Some((scalar(k)?, scalar(v).unwrap_or_default())))
        .collect()
}

/// Replace `${{ <context>.<key> }}` (either spacing) for known keys.
/// Unknown expressions are left literal — GitHub would evaluate them
/// against runner state we do not have, and a visible leftover beats a
/// silently wrong empty substitution.
fn substitute_exprs(text: &str, vars: &[(String, String)], context: &str) -> String {
    let mut out = text.to_string();
    for (key, value) in vars {
        let spaced = format!("${{{{ {context}.{key} }}}}");
        let tight = format!("${{{{{context}.{key}}}}}");
        out = out.replace(&spaced, value).replace(&tight, value);
    }
    out
}

pub fn parse_workflow(text: &str) -> Workflow {
    let root: Value = match serde_yaml::from_str(text) {
        Ok(v) => v,
        Err(e) => {
            return Workflow {
                parse_error: Some(e.to_string()),
                ..Default::default()
            };
        }
    };
    let Some(root_map) = as_map(&root) else {
        return Workflow::default();
    };
    let (wf_wd, wf_shell) = defaults_of(root_map);
    let mut wf = Workflow {
        env: env_of(root_map.get("env")),
        working_directory: wf_wd,
        shell: wf_shell,
        ..Default::default()
    };
    let Some(jobs) = root_map.get("jobs").and_then(as_map) else {
        return wf;
    };
    for (key, value) in jobs {
        let id = scalar(key).unwrap_or_default();
        let Some(job_map) = as_map(value) else {
            continue;
        };
        let (job_wd, job_shell) = defaults_of(job_map);
        let base_steps = parse_steps(job_map.get("steps"));
        let job_env = env_of(job_map.get("env"));
        for (display, vars) in expand_matrix(&id, job_map.get("strategy")) {
            let mut steps = base_steps.clone();
            for step in &mut steps {
                if let Some(name) = &mut step.name {
                    *name = substitute_exprs(name, &vars, "matrix");
                }
                if let Some(run) = &mut step.run {
                    *run = substitute_exprs(run, &vars, "matrix");
                }
                for entry in &mut step.env {
                    entry.1 = substitute_exprs(&entry.1.clone(), &vars, "matrix");
                }
            }
            wf.jobs.push(Job {
                id: id.clone(),
                name: display,
                env: job_env.clone(),
                steps,
                working_directory: job_wd.clone(),
                shell: job_shell.clone(),
                matrix: vars.clone(),
            });
        }
    }
    wf
}

/// Evaluate a step `if:` condition against local runner state.
/// Supports the forms workflows actually use: `true/false`,
/// `always()`, comparisons (`==`/`!=`) over `matrix.*`, `runner.os`
/// and `env.*` operands (quoted or bare), combined with `&&`/`||`/`!`,
/// optionally wrapped in `${{ }}`. Unknown functions/atoms evaluate
/// to true (run the step) — the pre-condition behaviour.
fn eval_condition(
    expr: &str,
    matrix: &[(String, String)],
    env: &[(String, String)],
    runner_os: &str,
) -> bool {
    let inner = expr.trim();
    let inner = inner
        .strip_prefix("${{")
        .and_then(|s| s.strip_suffix("}}"))
        .map(str::trim)
        .unwrap_or(inner);
    eval_or(inner, matrix, env, runner_os)
}

fn lookup_operand(
    token: &str,
    matrix: &[(String, String)],
    env: &[(String, String)],
    runner_os: &str,
) -> Option<String> {
    let token = token.trim();
    if let Some(v) = token.strip_prefix("matrix.") {
        return matrix
            .iter()
            .find(|(k, _)| k == v)
            .map(|(_, val)| val.clone());
    }
    if let Some(v) = token.strip_prefix("env.") {
        return env.iter().find(|(k, _)| k == v).map(|(_, val)| val.clone());
    }
    if token == "runner.os" {
        return Some(runner_os.to_string());
    }
    None
}

fn operand_value(
    token: &str,
    matrix: &[(String, String)],
    env: &[(String, String)],
    runner_os: &str,
) -> Option<String> {
    let token = token.trim();
    if let Some(rest) = token.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        return Some(rest.to_string());
    }
    if let Some(v) = lookup_operand(token, matrix, env, runner_os) {
        return Some(v);
    }
    match token {
        "true" => Some("true".to_string()),
        "false" => Some("false".to_string()),
        _ => None,
    }
}

fn truthy(value: Option<String>) -> bool {
    match value {
        None => false,
        Some(v) => {
            let v = v.trim().to_ascii_lowercase();
            !(v.is_empty() || v == "false" || v == "0")
        }
    }
}

fn eval_or(
    expr: &str,
    matrix: &[(String, String)],
    env: &[(String, String)],
    runner_os: &str,
) -> bool {
    expr.split("||")
        .any(|part| eval_and(part, matrix, env, runner_os))
}

fn eval_and(
    expr: &str,
    matrix: &[(String, String)],
    env: &[(String, String)],
    runner_os: &str,
) -> bool {
    expr.split("&&")
        .all(|part| eval_unary(part, matrix, env, runner_os))
}

fn eval_unary(
    expr: &str,
    matrix: &[(String, String)],
    env: &[(String, String)],
    runner_os: &str,
) -> bool {
    let expr = expr.trim();
    if let Some(rest) = expr.strip_prefix('!') {
        return !eval_unary(rest, matrix, env, runner_os);
    }
    if let Some((lhs, rhs)) = expr.split_once("==") {
        return operand_value(lhs, matrix, env, runner_os)
            == operand_value(rhs, matrix, env, runner_os)
            && operand_value(lhs, matrix, env, runner_os).is_some();
    }
    if let Some((lhs, rhs)) = expr.split_once("!=") {
        return operand_value(lhs, matrix, env, runner_os)
            != operand_value(rhs, matrix, env, runner_os);
    }
    match expr {
        "true" => true,
        "false" => false,
        "always()" | "success()" => true,
        "failure()" => false,
        _ if expr.ends_with(')') && expr.contains('(') => true,
        _ => truthy(lookup_operand(expr, matrix, env, runner_os)),
    }
}

// ---------- engine ----------

/// Merge env layers (workflow -> job -> step): first-seen order, last
/// layer wins. The shell env and `${{ env.X }}` substitution must agree.
fn merge_env(layers: &[&[(String, String)]]) -> Vec<(String, String)> {
    let mut merged: Vec<(String, String)> = Vec::new();
    for layer in layers {
        for (k, v) in *layer {
            if let Some(slot) = merged.iter_mut().find(|(ek, _)| ek == k) {
                slot.1 = v.clone();
            } else {
                merged.push((k.clone(), v.clone()));
            }
        }
    }
    merged
}

fn step_title(step: &Step) -> String {
    if let Some(name) = &step.name {
        return name.clone();
    }
    if let Some(run) = &step.run {
        let first = run.lines().next().unwrap_or("").trim();
        if first.chars().count() > 60 {
            let head: String = first.chars().take(57).collect();
            return format!("{head}…");
        }
        return first.to_string();
    }
    if let Some(uses) = &step.uses {
        return uses.clone();
    }
    String::new()
}

/// Resolve a step working-directory, confined to the workspace.
/// A workflow must not be able to aim steps at paths outside the
/// sandbox (absolute paths and `..` escapes are both refused).
fn confined_cwd(ws: &Path, wd: Option<&str>) -> Result<PathBuf, String> {
    let root = ws
        .canonicalize()
        .unwrap_or_else(|_| crate::backend::normalize_lexically(ws));
    let Some(wd) = wd else {
        return Ok(root);
    };
    let joined = if Path::new(wd).is_absolute() {
        PathBuf::from(wd)
    } else {
        root.join(wd)
    };
    let resolved = joined
        .canonicalize()
        .unwrap_or_else(|_| crate::backend::normalize_lexically(&joined));
    if resolved == root || resolved.starts_with(&root) {
        Ok(resolved)
    } else {
        Err(format!("working-directory '{wd}' escapes workspace"))
    }
}

/// `shell:` mapping: bash/sh get their conventional paths, an explicit
/// path is used as-is, anything else (pwsh on a POSIX box) falls back to sh.
fn shell_program(shell: Option<&str>) -> String {
    match shell {
        Some("bash") => "/bin/bash".to_string(),
        Some("sh") | None => "/bin/sh".to_string(),
        Some(other) if Path::new(other).exists() => other.to_string(),
        Some(_) => "/bin/sh".to_string(),
    }
}

fn runner_os_name() -> &'static str {
    // GitHub `runner.os` labels for the platforms dene can run on.
    const NAMES: &[(&str, &str)] = &[
        ("macos", "macOS"),
        ("linux", "Linux"),
        ("windows", "Windows"),
    ];
    NAMES
        .iter()
        .find(|(k, _)| *k == std::env::consts::OS)
        .map(|(_, v)| *v)
        .unwrap_or("Unknown")
}

fn spawn_shell(cwd: &std::path::Path, env: &[(std::ffi::OsString, std::ffi::OsString)]) {
    let shell = std::env::var_os("SHELL").unwrap_or_else(|| "/bin/sh".into());
    let _ = run_inherit(&[shell.to_string_lossy().into_owned()], cwd, env, None);
}

pub fn run(args: CiArgs) -> i32 {
    let text = match std::fs::read_to_string(&args.workflow) {
        Ok(t) => t,
        Err(e) => {
            return report_error(
                "ci",
                args.json,
                1,
                format!("cannot read {}: {e}", args.workflow.display()),
            );
        }
    };
    if text.len() > 1_048_576 {
        return report_error(
            "ci",
            args.json,
            1,
            format!("workflow too large: {} bytes (limit 1048576)", text.len()),
        );
    }
    let wf = parse_workflow(&text);
    if let Some(error) = &wf.parse_error {
        return report_error(
            "ci",
            args.json,
            1,
            format!("cannot parse {}: {error}", args.workflow.display()),
        );
    }
    if wf.jobs.is_empty() {
        return report_error(
            "ci",
            args.json,
            1,
            format!("no jobs found in {}", args.workflow.display()),
        );
    }
    if let Some(want) = &args.job
        && !wf.jobs.iter().any(|j| &j.id == want || &j.name == want)
    {
        return report_error(
            "ci",
            args.json,
            1,
            format!("job '{want}' not found in {}", args.workflow.display()),
        );
    }

    let source = current_workspace();
    let source: PathBuf = source.canonicalize().unwrap_or(source);
    let bypass = !args.no_cache_bypass;
    let excludes = snapshot_excludes(&source, bypass);
    let diff_excludes = diff_excludes(&source, bypass);

    let ws = match create_snapshot(&source, &unique_sandbox_path(), &excludes) {
        Ok(h) => h,
        Err(e) => {
            return report_error("ci", args.json, 1, format!("cannot create sandbox: {e}"));
        }
    };

    let ws_canonical = ws
        .path()
        .canonicalize()
        .expect("sandbox was just created by dene");

    let mut steps_run = 0usize;
    let mut steps_skipped = 0usize;

    for job in wf
        .jobs
        .iter()
        .filter(|j| args.job.as_ref().is_none_or(|w| w == &j.id || w == &j.name))
    {
        if !args.json {
            println!("▶ Job \"{}\"", job.name);
        }
        for (idx, step) in job.steps.iter().enumerate() {
            let title = step_title(step);
            if let Some(uses) = &step.uses {
                if !args.json {
                    println!("{} Skipping remote action: {uses}", ui::yellow("⚠"));
                }
                steps_skipped += 1;
                continue;
            }
            let Some(script) = &step.run else { continue };
            if let Some(cond) = &step.condition {
                let merged_for_cond = merge_env(&[&wf.env, &job.env, &step.env]);
                if !eval_condition(cond, &job.matrix, &merged_for_cond, runner_os_name()) {
                    (!args.json).then(|| {
                        println!(
                            "{} Skipping step {} \"{title}\" (if: {cond})",
                            ui::yellow("⚠"),
                            idx + 1
                        );
                    });
                    steps_skipped += 1;
                    continue;
                }
            }

            if let Err(e) = ws.verify_intact() {
                return report_error(
                    "ci",
                    args.json,
                    1,
                    format!("sandbox integrity check failed: {e}"),
                );
            }

            // checkpoint before the step runs
            let checkpoint = match create_snapshot(ws.path(), &unique_sandbox_path(), &excludes) {
                Ok(h) => h,
                Err(e) => {
                    return report_error(
                        "ci",
                        args.json,
                        1,
                        format!("cannot create checkpoint: {e}"),
                    );
                }
            };

            let merged = merge_env(&[&wf.env, &job.env, &step.env]);
            let mut envs: Vec<(std::ffi::OsString, std::ffi::OsString)> =
                merged.iter().map(|(k, v)| (k.into(), v.into())).collect();
            envs.extend(command_env(&source, ws.path(), bypass));
            let script_owned = substitute_exprs(script, &merged, "env");
            let script: &str = &script_owned;
            let cwd = confined_cwd(
                &ws_canonical,
                step.working_directory
                    .as_deref()
                    .or(job.working_directory.as_deref())
                    .or(wf.working_directory.as_deref()),
            );
            let shell_cwd: &Path = cwd.as_deref().unwrap_or_else(|_| ws.path());
            let program = shell_program(
                step.shell
                    .as_deref()
                    .or(job.shell.as_deref())
                    .or(wf.shell.as_deref()),
            );

            if args.step && !args.json {
                loop {
                    match ui::prompt_line(&format!(
                        "Step {} \"{title}\" — press [Enter] to run, [s]hell, [a]bort: ",
                        idx + 1
                    )) {
                        Some(answer)
                            if answer.eq_ignore_ascii_case("s")
                                || answer.eq_ignore_ascii_case("shell") =>
                        {
                            spawn_shell(shell_cwd, &envs);
                        }
                        Some(answer)
                            if answer.eq_ignore_ascii_case("a")
                                || answer.eq_ignore_ascii_case("abort") =>
                        {
                            println!("Aborted before step {}.", idx + 1);
                            return 1;
                        }
                        None => {
                            println!("Aborted (EOF) before step {}.", idx + 1);
                            return 1;
                        }
                        _ => break,
                    }
                }
            }

            if !args.json {
                println!("▶ Step {} \"{title}\"", idx + 1);
            }
            let timeout = args.timeout.map(std::time::Duration::from_secs);
            let mut attempt = 0usize;
            let failed_code: i32;
            let mut failed_output = (String::new(), String::new());
            loop {
                attempt += 1;
                let outcome = match &cwd {
                    Err(msg) => Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        msg.clone(),
                    )),
                    Ok(cwd) => {
                        if args.json {
                            run_shell_capture(script, &program, cwd, &envs, timeout).map(|c| {
                                let mut stderr = c.stderr;
                                if c.timed_out {
                                    stderr.push_str(&format!(
                                        "\n[dene ci: step timed out after {}s]\n",
                                        args.timeout.unwrap_or_default()
                                    ));
                                }
                                (c.status, c.stdout, stderr)
                            })
                        } else {
                            run_shell_inherit(script, &program, cwd, &envs, timeout)
                                .map(|s| (s, String::new(), String::new()))
                        }
                    }
                };
                let (code, stdout, stderr) = match outcome {
                    Ok((status, out, err)) => (exit_code(status), out, err),
                    Err(e) => {
                        // A step that cannot even start (bad shell or
                        // working-directory) is a step failure, not a
                        // process abort: the JSON contract and the
                        // recovery menu keep working.
                        let message = format!("cannot start step: {e}");
                        if !args.json {
                            eprintln!("{} {message}", ui::red("✖"));
                        }
                        (1, String::new(), message)
                    }
                };
                if code == 0 {
                    failed_code = 0;
                    break;
                }
                if args.json {
                    failed_code = code;
                    failed_output = (stdout, stderr);
                    break;
                }
                // interactive recovery menu
                let decision: char = loop {
                    println!(
                        "Step {} \"{title}\" failed. [r]ollback & retry | [s]hell in snapshot | [a]bort:",
                        idx + 1
                    );
                    match ui::prompt_line("") {
                        None => break 'a',
                        Some(answer) => match answer.to_ascii_lowercase().as_str() {
                            "r" | "rollback" | "retry" => break 'r',
                            "s" | "shell" => spawn_shell(ws.path(), &envs),
                            "a" | "abort" => break 'a',
                            _ => println!("Please answer r, s, or a."),
                        },
                    }
                };
                match decision {
                    'r' => {
                        let failures = sync_dir(checkpoint.path(), ws.path(), &diff_excludes);
                        for (rel, reason) in &failures {
                            eprintln!(
                                "{} Rollback failed for {}: {reason}",
                                ui::red("✖"),
                                rel.display()
                            );
                        }
                        println!(
                            "↻ Rolled back to checkpoint; retrying step {} (attempt {}).",
                            idx + 1,
                            attempt + 1
                        );
                        continue;
                    }
                    _ => {
                        failed_code = code;
                        break;
                    }
                }
            }
            drop(checkpoint);
            steps_run += 1;
            if failed_code != 0 {
                if args.json {
                    let discarded = if ws.verify_intact().is_ok() {
                        compute_diff(&source, ws.path(), &diff_excludes)
                    } else {
                        DiffReport::default()
                    };
                    println!(
                        "{}",
                        serde_json::json!({
                            "command": "ci",
                            "schema_version": 1,
                            "success": false,
                            "exit_code": failed_code,
                            "applied": false,
                            "failed_step": { "index": idx + 1, "name": title },
                            "stdout": failed_output.0,
                            "stderr": failed_output.1,
                            "discarded_changes": discarded.to_json(),
                            "steps_run": steps_run,
                            "steps_skipped": steps_skipped,
                        })
                    );
                } else {
                    println!(
                        "{} CI aborted at step {} \"{title}\" (exit code {failed_code}). Workspace untouched.",
                        ui::red("✖"),
                        idx + 1
                    );
                }
                return failed_code;
            }
        }
    }

    if let Err(e) = ws.verify_intact() {
        return report_error(
            "ci",
            args.json,
            1,
            format!("sandbox integrity check failed: {e}"),
        );
    }
    let report = compute_diff(&source, ws.path(), &diff_excludes);
    if args.json {
        let failures = if args.discard {
            Vec::new()
        } else {
            apply_and_report(ws.path(), &source, &report)
        };
        let success = failures.is_empty();
        let mut value = serde_json::json!({
            "command": "ci",
            "schema_version": 1,
            "success": success,
            "exit_code": if success { 0 } else { 1 },
            "applied": !args.discard && success,
            "apply_failures": failures,
            "steps_run": steps_run,
            "steps_skipped": steps_skipped,
        });
        let obj = value.as_object_mut().unwrap();
        for (k, v) in report.to_json().as_object().unwrap() {
            obj.insert(k.clone(), v.clone());
        }
        println!("{value}");
        return if success { 0 } else { 1 };
    }
    if args.discard {
        println!(
            "{} CI succeeded. Changes discarded (--discard).",
            ui::green("✔")
        );
        return 0;
    }
    println!(
        "{} CI succeeded. Changes in isolated snapshot:",
        ui::green("✔")
    );
    ui::print_change_list(&report, &source, ws.path());
    let failures = apply_and_report(ws.path(), &source, &report);
    if failures.is_empty() {
        println!("{} Applied to workspace.", ui::green("✔"));
        0
    } else {
        println!(
            "{} CI finished, but {} change(s) could not be applied. Workspace left partially updated.",
            ui::red("✖"),
            failures.len()
        );
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
name: CI
on: [push]
env:
  GLOBAL: yes
jobs:
  build:
    runs-on: ubuntu-latest
    env:
      JOBVAR: jv
    steps:
      - uses: actions/checkout@v4
      - name: Test
        run: |
          echo one
          echo two
        env:
          STEPVAR: sv
      - run: echo single # trailing comment
  deploy:
    steps:
      - run: echo deploy
"#;

    #[test]
    fn parses_jobs_steps_env_and_block_scalars() {
        let wf = parse_workflow(SAMPLE);
        assert_eq!(wf.env, vec![("GLOBAL".into(), "yes".into())]);
        assert_eq!(wf.jobs.len(), 2);
        let build = &wf.jobs[0];
        assert_eq!(build.name, "build");
        assert_eq!(build.env, vec![("JOBVAR".into(), "jv".into())]);
        assert_eq!(build.steps.len(), 3);
        assert_eq!(build.steps[0].uses.as_deref(), Some("actions/checkout@v4"));
        assert_eq!(build.steps[1].name.as_deref(), Some("Test"));
        assert_eq!(build.steps[1].run.as_deref(), Some("echo one\necho two"));
        assert_eq!(build.steps[1].env, vec![("STEPVAR".into(), "sv".into())]);
        assert_eq!(build.steps[2].run.as_deref(), Some("echo single"));
        assert_eq!(wf.jobs[1].name, "deploy");
        assert_eq!(wf.jobs[1].steps[0].run.as_deref(), Some("echo deploy"));
    }

    #[test]
    fn step_title_truncation_is_unicode_safe() {
        // 6-byte prefix puts byte 57 inside a 2-byte char: the old byte
        // slice panicked here ("end byte index 57 is not a char boundary").
        let step = Step {
            run: Some(format!("echo x{} > out.txt", "é".repeat(50))),
            ..Default::default()
        };
        let title = step_title(&step);
        assert_eq!(title.chars().count(), 58);
        assert!(title.ends_with('…'));
    }

    #[test]
    fn matrix_expands_with_exclude_and_include() {
        let wf = parse_workflow(
            r#"
jobs:
  build:
    strategy:
      matrix:
        os: [ubuntu, macos]
        node: [18, 20]
        exclude:
          - os: macos
            node: 18
        include:
          - os: ubuntu
            node: 20
            experimental: true
          - os: windows
            node: 22
    steps:
      - run: echo ${{ matrix.os }}-${{matrix.node}}-${{ matrix.experimental }}
"#,
        );
        let names: Vec<&str> = wf.jobs.iter().map(|j| j.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "build (os=ubuntu, node=18)",
                "build (os=ubuntu, node=20, experimental=true)",
                "build (os=macos, node=20)",
                "build (os=windows, node=22)",
            ]
        );
        assert!(wf.jobs.iter().all(|j| j.id == "build"));
        // Both spacing variants substituted; unknown var stays literal.
        assert_eq!(
            wf.jobs[1].steps[0].run.as_deref(),
            Some("echo ubuntu-20-true")
        );
        assert_eq!(
            wf.jobs[2].steps[0].run.as_deref(),
            Some("echo macos-20-${{ matrix.experimental }}")
        );
    }

    #[test]
    fn matrix_include_extra_keys_apply_to_every_matching_combo() {
        let wf = parse_workflow(
            r#"
jobs:
  build:
    strategy:
      matrix:
        os: [ubuntu, macos]
        node: [18, 20]
        include:
          - node: 20
            experimental: true
    steps:
      - run: echo hi
"#,
        );
        let names: Vec<&str> = wf.jobs.iter().map(|j| j.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "build (os=ubuntu, node=18)",
                "build (os=ubuntu, node=20, experimental=true)",
                "build (os=macos, node=18)",
                "build (os=macos, node=20, experimental=true)",
            ]
        );
    }

    #[test]
    fn matrix_include_without_axis_keys_applies_to_every_combo() {
        let wf = parse_workflow(
            r#"
jobs:
  build:
    strategy:
      matrix:
        os: [ubuntu, macos]
        include:
          - experimental: true
    steps:
      - run: echo hi
"#,
        );
        let names: Vec<&str> = wf.jobs.iter().map(|j| j.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "build (os=ubuntu, experimental=true)",
                "build (os=macos, experimental=true)",
            ]
        );
    }

    #[test]
    fn merged_env_keeps_first_order_and_last_value() {
        let wf = vec![
            ("A".to_string(), "wf".to_string()),
            ("B".to_string(), "wf".to_string()),
        ];
        let job = vec![("B".to_string(), "job".to_string())];
        let step = vec![("A".to_string(), "step".to_string())];
        assert_eq!(
            merge_env(&[&wf, &job, &step]),
            vec![
                ("A".to_string(), "step".to_string()),
                ("B".to_string(), "job".to_string()),
            ]
        );
    }

    #[test]
    fn parses_defaults_and_step_working_directory_and_shell() {
        let wf = parse_workflow(
            r#"
defaults:
  run:
    shell: bash
    working-directory: root-dir
jobs:
  build:
    defaults:
      run:
        working-directory: job-dir
    steps:
      - run: echo a
      - run: echo b
        working-directory: step-dir
        shell: sh
"#,
        );
        assert_eq!(wf.shell.as_deref(), Some("bash"));
        assert_eq!(wf.working_directory.as_deref(), Some("root-dir"));
        let job = &wf.jobs[0];
        assert_eq!(job.working_directory.as_deref(), Some("job-dir"));
        assert_eq!(job.shell, None);
        let step = &job.steps[1];
        assert_eq!(step.working_directory.as_deref(), Some("step-dir"));
        assert_eq!(step.shell.as_deref(), Some("sh"));
    }

    #[test]
    fn substitute_env_handles_both_spacings() {
        let vars = vec![("FOO".to_string(), "bar".to_string())];
        assert_eq!(
            substitute_exprs("echo ${{ env.FOO }} ${{env.FOO}}", &vars, "env"),
            "echo bar bar"
        );
    }

    #[test]
    fn invalid_yaml_reports_parse_error() {
        let wf = parse_workflow("jobs:\n  b: [unclosed\n");
        assert!(wf.parse_error.is_some());
        assert!(wf.jobs.is_empty());
    }

    #[test]
    fn scalar_covers_all_value_kinds() {
        assert_eq!(scalar(&Value::Null), None);
        assert_eq!(scalar(&Value::Bool(true)).as_deref(), Some("true"));
        assert_eq!(scalar(&Value::Number(42.into())).as_deref(), Some("42"));
        assert_eq!(scalar(&Value::Mapping(serde_yaml::Mapping::new())), None);
        assert_eq!(scalar(&Value::Sequence(vec![])), None);
    }

    #[test]
    fn env_of_non_map_is_empty() {
        let wf = parse_workflow("env: not-a-map\njobs:\n  b:\n    steps:\n      - run: echo hi\n");
        assert!(wf.env.is_empty());
        assert_eq!(wf.jobs.len(), 1);
    }

    #[test]
    fn matrix_scalar_axis_and_include_only_matrix() {
        let wf = parse_workflow(
            r#"
jobs:
  one:
    strategy:
      matrix:
        os: ubuntu
    steps:
      - run: echo single
  two:
    strategy:
      matrix:
        include:
          - os: ubuntu
          - os: macos
    steps:
      - run: echo incl
  three:
    strategy:
      matrix:
        include:
          - {}
    steps:
      - run: echo empty
"#,
        );
        let names: Vec<&str> = wf.jobs.iter().map(|j| j.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "one (os=ubuntu)",
                "two (os=ubuntu)",
                "two (os=macos)",
                "three",
            ]
        );
        assert_eq!(wf.jobs[3].id, "three");
    }

    #[test]
    fn matrix_include_overwrites_earlier_extra_value() {
        let wf = parse_workflow(
            r#"
jobs:
  build:
    strategy:
      matrix:
        node: [20]
        include:
          - node: 20
            experimental: true
          - node: 20
            experimental: false
    steps:
      - run: echo ${{ matrix.experimental }}
"#,
        );
        assert_eq!(wf.jobs.len(), 1);
        assert_eq!(wf.jobs[0].steps[0].run.as_deref(), Some("echo false"));
    }

    #[test]
    fn parse_edge_shapes() {
        // Sequence root: no mapping -> default workflow.
        let wf = parse_workflow("- just\n- a\n");
        assert!(wf.jobs.is_empty() && wf.parse_error.is_none());
        // No jobs key.
        let wf = parse_workflow("name: nothing\n");
        assert!(wf.jobs.is_empty());
        // Non-map job value is skipped, other jobs survive.
        let wf = parse_workflow("jobs:\n  broken: 42\n  ok:\n    steps:\n      - run: echo hi\n");
        assert_eq!(wf.jobs.len(), 1);
        assert_eq!(wf.jobs[0].id, "ok");
    }

    #[test]
    fn shell_program_mapping() {
        assert_eq!(shell_program(None), "/bin/sh");
        assert_eq!(shell_program(Some("sh")), "/bin/sh");
        assert_eq!(shell_program(Some("bash")), "/bin/bash");
        assert_eq!(shell_program(Some("/bin/sh")), "/bin/sh");
        assert_eq!(shell_program(Some("pwsh")), "/bin/sh");
        assert_eq!(shell_program(Some("/nonexistent-shell-xyz")), "/bin/sh");
    }

    #[test]
    fn step_title_uses_fallback_and_empty_matrix_single_job() {
        let uses_step = Step {
            uses: Some("actions/checkout@v4".to_string()),
            ..Default::default()
        };
        assert_eq!(step_title(&uses_step), "actions/checkout@v4");
        let bare = Step::default();
        assert_eq!(step_title(&bare), "");

        let wf = parse_workflow(
            "jobs:\n  b:\n    strategy:\n      matrix:\n        os: []\n    steps:\n      - run: echo hi\n",
        );
        assert_eq!(wf.jobs.len(), 1);
        assert_eq!(wf.jobs[0].name, "b");

        // Job without steps key: parse_steps(None) path.
        let wf = parse_workflow("jobs:\n  b:\n    runs-on: ubuntu-latest\n");
        assert_eq!(wf.jobs.len(), 1);
        assert!(wf.jobs[0].steps.is_empty());
    }

    #[test]
    fn confined_cwd_rejects_escapes() {
        let root = std::env::temp_dir().join(format!("dene-confined-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("ws/sub")).unwrap();
        let ws = root.join("ws");
        assert_eq!(confined_cwd(&ws, None).unwrap(), ws.canonicalize().unwrap());
        assert!(confined_cwd(&ws, Some("sub")).unwrap().ends_with("sub"));
        assert!(confined_cwd(&ws, Some("../outside")).is_err());
        assert!(confined_cwd(&ws, Some("sub/../../outside")).is_err());
        assert!(confined_cwd(&ws, Some("/etc")).is_err());
        let inside_abs = ws.canonicalize().unwrap().join("sub");
        assert_eq!(
            confined_cwd(&ws, Some(inside_abs.to_str().unwrap())).unwrap(),
            inside_abs
        );
        assert!(confined_cwd(&ws, Some("not-created-yet")).is_ok());
        let missing = root.join("nope");
        assert_eq!(
            confined_cwd(&missing, None).unwrap(),
            crate::backend::normalize_lexically(&missing)
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn eval_condition_matrix_and_runner() {
        let matrix = vec![
            ("os".to_string(), "ubuntu-latest".to_string()),
            ("cross".to_string(), "true".to_string()),
        ];
        let env = vec![("DEPLOY".to_string(), "yes".to_string())];
        let ev = |e: &str| eval_condition(e, &matrix, &env, "Linux");
        assert!(ev("${{ matrix.cross }}"));
        assert!(!ev("matrix.missing"));
        assert!(ev("matrix.os == 'ubuntu-latest'"));
        assert!(!ev("matrix.os == 'macos-latest'"));
        assert!(ev("matrix.os != 'macos-latest'"));
        assert!(ev("runner.os == 'Linux'"));
        assert!(!ev("runner.os == 'macOS'"));
        assert!(ev("env.DEPLOY == 'yes'"));
        assert!(ev("always()"));
        assert!(ev("success()"));
        assert!(!ev("failure()"));
        assert!(!ev("false"));
        assert!(ev("true"));
        assert!(ev("!false"));
        assert!(!ev("!true"));
        assert!(ev("matrix.cross && runner.os == 'Linux'"));
        assert!(!ev("matrix.cross && runner.os == 'macOS'"));
        assert!(ev("runner.os == 'macOS' || matrix.cross"));
        assert!(!ev("runner.os == 'macOS' || matrix.missing"));
        assert!(ev("startsWith(github.ref, 'refs/tags/')")); // unknown fn: run
        assert!(ev("matrix.cross == true"));
        assert!(!ev("matrix.missing == 'x'"));
        assert!(!ev("matrix.missing == false"));
    }

    #[test]
    fn parses_flow_map_env() {
        let wf =
            parse_workflow("env: {A: 1, B: two}\njobs:\n  j:\n    steps:\n      - run: echo hi\n");
        assert_eq!(
            wf.env,
            vec![("A".into(), "1".into()), ("B".into(), "two".into())]
        );
        assert_eq!(wf.jobs[0].steps[0].run.as_deref(), Some("echo hi"));
    }
}
