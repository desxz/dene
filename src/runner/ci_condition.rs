//! Step `if:` condition evaluation for `dene ci`.
//!
//! Supports the forms workflows actually use: literals,
//! `always()`/`success()`/`failure()`, comparisons over `matrix.*`,
//! `runner.os` and `env.*`, combined with `&&`/`||`/`!`, optionally
//! wrapped in `${{ }}`. Unknown functions evaluate to true (run the
//! step) — the pre-condition behaviour.

/// Evaluate a step `if:` condition against local runner state.
/// Supports the forms workflows actually use: `true/false`,
/// `always()`, comparisons (`==`/`!=`) over `matrix.*`, `runner.os`
/// and `env.*` operands (quoted or bare), combined with `&&`/`||`/`!`,
/// optionally wrapped in `${{ }}`. Unknown functions/atoms evaluate
/// to true (run the step) — the pre-condition behaviour.
pub(crate) fn eval_condition(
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
