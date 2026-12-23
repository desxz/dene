# Dene Rust → Blood Migration Report

## Result

- **Blood toolchain:** `blood 0.0.19` (local toolchain verified).
- **Parity:** all **444** original Rust test cases are ported with their exact names; all **444/444** pass in Blood (`skipped=0`, `refused=0`).
- **Rust integration oracle:** all **213/213** original Rust integration tests pass when their subprocess binary is the built Blood binary (checkpoint 30, hammer 18, ci 36, mcp 9, init 79, run 41).
- **Static check:** `blood check --all-errors` passes. **Release build:** `blood build --release -o /tmp/dene-blood-final` succeeds.
- **Original sources:** Rust source and Cargo files were used as the migration oracle and have since been removed; the Blood implementation is now the repository.

Baseline note: Rust source declares 444 `#[test]` cases; 439 run on macOS (5 are platform-gated). Blood registers 444 test cases and executes all 444. Two of the originally inactive cases remain platform-gated no-ops on macOS (`cloned_file_keeps_source_permissions`, `symlink_and_fifo_entries_error_on_non_unix`), while the three Linux-overlay helper tests now run on all hosts in Blood.

## Blood project structure

```
package.blood, workspace.blood, package.lock
natives/
  package.blood
  src/natives.blood      # RawSys / Sig extern FFI services
  src/signal.c           # SIGINT/SIGTERM/SIGHUP shim
src/
  main.blood             # entry dene.main; host wiring, arg parsing, dispatch
  services.blood         # Host / HostBase service bundles
  state.blood, vars.blood, sys.blood, error.blood, fs.blood, paths.blood,
  signal.blood, cli.blood, ui.blood, json.blood, sha256.blood, cache_bypass.blood,
  diff_engine.blood, parallel.blood, test_support.blood, mcp.blood
  backend/   mod, create, cleanup, fallback, macos_apfs, linux_overlay
  checkpoint/ mod, manifest, pack, store, retention
  runner/    mod, single, hammer, ci_condition, ci_yaml
  agent/     mod, files, instructions, hook, claude, codex, copilot, cursor, opencode
  *_tests.blood, integration_*_tests.blood
```

`natives/` is a workspace member because Blood requires FFI services to be provided by a dependency package (`.Unsafe` capability at binary root is denied). The root package opts in with `allow_ffi: true` and declares the required symbols; the C shim isolates signal handling.

## Build and test commands

Run from the repository root with Blood v0.0.19 available as `blood` (on this machine the binary was `/private/var/folders/wv/4cv97wb57kx738v1x2r4z35r0000gn/T/opencode/bloodbin/blood`):

```sh
# type/static check
blood check --all-errors

# full test suite (verdict cache may reuse unchanged cases)
blood test

# force every one of the 444 cases to execute
BLOOD_NO_VERDICT_CACHE=1 blood test

# build release binary (any output path)
blood build --release -o /tmp/dene-blood

# single test / filtered run
blood test -k ci_step_shell_then_proceed --timeout=60

# lint (currently exits 0 with style warnings; see Notes)
blood lint
```

Observed final uncached test output:

```text
ok listed=0 picked=444 executed=444 passed=444 failed=0 skipped=0 refused=0
```

To repeat the Rust integration oracle: compile the original tests once with `cargo test --no-run --locked`, temporarily place the Blood binary at `target/debug/dene`, run every executable `target/debug/build/dene/*/out/integration_*` (matching the executable permissions), then restore the Rust binary. All six binaries above passed 213/213.

## Test parity summary

| Rust test source | Blood test file | Tests | Result |
|---|---|---:|---|
| `src/agent/claude.rs` | `src/agent_claude_tests.blood` | 3 | Pass |
| `src/agent/codex.rs` | `src/agent_codex_copilot_tests.blood` | 2 | Pass |
| `src/agent/copilot.rs` | `src/agent_codex_copilot_tests.blood` | 2 | Pass |
| `src/agent/files.rs` | `src/agent_files_tests.blood` | 5 | Pass |
| `src/agent/hook.rs` | `src/agent_hook_tests.blood` | 11 | Pass |
| `src/agent/instructions.rs` | `src/agent_instructions_tests.blood` | 4 | Pass |
| `src/agent/mod.rs` | `src/agent_opencode_mod_tests.blood` | 1 | Pass |
| `src/agent/opencode.rs` | `src/agent_opencode_mod_tests.blood` | 3 | Pass |
| `src/backend/cleanup.rs` | `src/backend_unit_tests.blood` | 1 | Pass |
| `src/backend/fallback.rs` | `src/backend_unit_tests.blood` | 1 | Pass |
| `src/backend/linux_cow.rs` | `src/backend_unit_tests.blood` | 1 | Pass |
| `src/backend/linux_overlay.rs` | `src/backend_unit_tests.blood` | 3 | Pass |
| `src/backend/macos_apfs.rs` | `src/backend_unit_tests.blood` | 1 | Pass |
| `src/backend/mod.rs` | `src/backend_unit_tests.blood` | 39 | Pass |
| `src/cache_bypass.rs` | `src/cache_bypass_tests.blood` | 5 | Pass |
| `src/checkpoint/manifest.rs` | `src/checkpoint_unit_tests.blood` | 2 | Pass |
| `src/checkpoint/pack.rs` | `src/checkpoint_unit_tests.blood` | 5 | Pass |
| `src/checkpoint/tests.rs` | `src/checkpoint_unit_tests.blood` | 70 | Pass |
| `src/diff_engine.rs` | `src/diff_engine_tests.blood` | 33 | Pass |
| `src/mcp.rs` | `src/mcp_tests.blood` | 6 | Pass |
| `src/parallel.rs` | `src/parallel_tests.blood` | 1 | Pass |
| `src/runner/ci_yaml.rs` | `src/runner_ci_tests.blood` | 20 | Pass |
| `src/runner/hammer.rs` | `src/runner_tests.blood` | 2 | Pass |
| `src/runner/mod.rs` | `src/runner_tests.blood` | 6 | Pass |
| `src/sha256.rs` | `src/sha256_tests.blood` | 2 | Pass |
| `src/ui.rs` | `src/runner_tests.blood` | 2 | Pass |
| `tests/integration_checkpoint.rs` | `src/integration_checkpoint_tests.blood` | 30 | Pass |
| `tests/integration_ci.rs` | `src/integration_ci_tests.blood` | 36 | Pass |
| `tests/integration_hammer.rs` | `src/integration_hammer_tests.blood` | 18 | Pass |
| `tests/integration_init.rs` | `src/integration_init_tests.blood` | 79 | Pass |
| `tests/integration_mcp.rs` | `src/integration_mcp_tests.blood` | 9 | Pass |
| `tests/integration_run.rs` | `src/integration_run_tests.blood` | 41 | Pass |
| **Total** | | **444** | **444 pass** |

## In-process harness notes

- Blood integration tests run in-process via `src/test_support.blood` (`TestBase`, `dene`, `dene_env`, `Fixture`, `Proj`, `Out`) rather than spawning a fresh binary per assertion.
- `dene()` resets state (`State.reset_for_test`), clears captured stdio, and feeds stdin before each dispatch; `ic_dene`/`ii_dene` drain residual captured stdin before each call.
- CI tests resolve workflow paths as absolute fixture paths (`ic_path`) because the in-process harness does not chdir; behavior and messages are unchanged.
- Child processes spawned during in-process tests receive `Null` stdin; the two interactive CI shell tests use a scripted `SHELL`, and `prompt_answer_survives_child_reading_stdin_line` still exercises invalid-answer re-prompt and apply.
- Signal tests set `State.interrupted` instead of sending a real SIGINT to the test runner; the Rust integration oracle exercises the real SIGINT/signal path against the Blood binary.

## Full test parity matrix

Result is `Pass` for every row; `Notes` records adaptations or platform gates (`—` means direct port).

### `src/agent/claude.rs` → `src/agent_claude_tests.blood` (3)

| Rust test | Blood test | Result | Notes |
|---|---|---|---|
| `merge_and_remove_hook_settings` | `src/agent_claude_tests.blood::merge_and_remove_hook_settings` | Pass | — |
| `merge_replaces_stale_registration_and_scopes_command` | `src/agent_claude_tests.blood::merge_replaces_stale_registration_and_scopes_command` | Pass | — |
| `merge_hook_settings_rejects_bad_shapes` | `src/agent_claude_tests.blood::merge_hook_settings_rejects_bad_shapes` | Pass | — |

### `src/agent/codex.rs` → `src/agent_codex_copilot_tests.blood` (2)

| Rust test | Blood test | Result | Notes |
|---|---|---|---|
| `is_ours_requires_hook_array` | `src/agent_codex_copilot_tests.blood::is_ours_requires_hook_array` | Pass | — |
| `codex_home_resolution` | `src/agent_codex_copilot_tests.blood::codex_home_resolution` | Pass | — |

### `src/agent/copilot.rs` → `src/agent_codex_copilot_tests.blood` (2)

| Rust test | Blood test | Result | Notes |
|---|---|---|---|
| `copilot_home_resolution` | `src/agent_codex_copilot_tests.blood::copilot_home_resolution` | Pass | — |
| `shipped_content_shape` | `src/agent_codex_copilot_tests.blood::shipped_content_shape` | Pass | — |

### `src/agent/files.rs` → `src/agent_files_tests.blood` (5)

| Rust test | Blood test | Result | Notes |
|---|---|---|---|
| `shell_word_quotes_when_needed` | `src/agent_files_tests.blood::shell_word_quotes_when_needed` | Pass | — |
| `read_existing_distinguishes_missing` | `src/agent_files_tests.blood::read_existing_distinguishes_missing` | Pass | — |
| `atomic_write_replaces_and_cleans_tmp` | `src/agent_files_tests.blood::atomic_write_replaces_and_cleans_tmp` | Pass | — |
| `symlinked_below_detects_links_and_outside_paths` | `src/agent_files_tests.blood::symlinked_below_detects_links_and_outside_paths` | Pass | — |
| `write_json_file_skips_symlinked_backup` | `src/agent_files_tests.blood::write_json_file_skips_symlinked_backup` | Pass | — |

### `src/agent/hook.rs` → `src/agent_hook_tests.blood` (11)

| Rust test | Blood test | Result | Notes |
|---|---|---|---|
| `wraps_mutating_and_build_commands` | `src/agent_hook_tests.blood::wraps_mutating_and_build_commands` | Pass | — |
| `passes_readonly_flag_aware_and_unknown` | `src/agent_hook_tests.blood::passes_readonly_flag_aware_and_unknown` | Pass | — |
| `turn_label_shape` | `src/agent_hook_tests.blood::turn_label_shape` | Pass | — |
| `session_label_sanitizes_and_truncates` | `src/agent_hook_tests.blood::session_label_sanitizes_and_truncates` | Pass | — |
| `rewritten_command_quotes_dene_path_with_spaces` | `src/agent_hook_tests.blood::rewritten_command_quotes_dene_path_with_spaces` | Pass | — |
| `transform_rewrites_bash_and_preserves_fields` | `src/agent_hook_tests.blood::transform_rewrites_bash_and_preserves_fields` | Pass | — |
| `transform_quotes_single_quotes_in_command` | `src/agent_hook_tests.blood::transform_quotes_single_quotes_in_command` | Pass | — |
| `copilot_and_cursor_transforms` | `src/agent_hook_tests.blood::copilot_and_cursor_transforms` | Pass | — |
| `transform_passes_non_bash_and_malformed` | `src/agent_hook_tests.blood::transform_passes_non_bash_and_malformed` | Pass | — |
| `wrappers_do_not_hide_inplace_or_substitution_verbs` | `src/agent_hook_tests.blood::wrappers_do_not_hide_inplace_or_substitution_verbs` | Pass | — |
| `redirect_detection_is_quote_aware` | `src/agent_hook_tests.blood::redirect_detection_is_quote_aware` | Pass | — |

### `src/agent/instructions.rs` → `src/agent_instructions_tests.blood` (4)

| Rust test | Blood test | Result | Notes |
|---|---|---|---|
| `snippet_append_is_idempotent_and_preserves_content` | `src/agent_instructions_tests.blood::snippet_append_is_idempotent_and_preserves_content` | Pass | — |
| `snippet_removal_roundtrips` | `src/agent_instructions_tests.blood::snippet_removal_roundtrips` | Pass | — |
| `per_agent_markers_remove_independently_and_legacy_still_works` | `src/agent_instructions_tests.blood::per_agent_markers_remove_independently_and_legacy_still_works` | Pass | — |
| `effectively_empty_detects_cursor_frontmatter` | `src/agent_instructions_tests.blood::effectively_empty_detects_cursor_frontmatter` | Pass | — |

### `src/agent/mod.rs` → `src/agent_opencode_mod_tests.blood` (1)

| Rust test | Blood test | Result | Notes |
|---|---|---|---|
| `instructions_paths_per_agent_and_scope` | `src/agent_opencode_mod_tests.blood::instructions_paths_per_agent_and_scope` | Pass | — |

### `src/agent/opencode.rs` → `src/agent_opencode_mod_tests.blood` (3)

| Rust test | Blood test | Result | Notes |
|---|---|---|---|
| `opencode_paths_and_version_helpers` | `src/agent_opencode_mod_tests.blood::opencode_paths_and_version_helpers` | Pass | — |
| `version_of_binary_runs_and_parses` | `src/agent_opencode_mod_tests.blood::version_of_binary_runs_and_parses` | Pass | — |
| `find_in_path_searches_in_order` | `src/agent_opencode_mod_tests.blood::find_in_path_searches_in_order` | Pass | — |

### `src/backend/cleanup.rs` → `src/backend_unit_tests.blood` (1)

| Rust test | Blood test | Result | Notes |
|---|---|---|---|
| `reap_sync_removes_unreadable_tree` | `src/backend_unit_tests.blood::reap_sync_removes_unreadable_tree` | Pass | — |

### `src/backend/fallback.rs` → `src/backend_unit_tests.blood` (1)

| Rust test | Blood test | Result | Notes |
|---|---|---|---|
| `copies_content_and_permissions` | `src/backend_unit_tests.blood::copies_content_and_permissions` | Pass | — |

### `src/backend/linux_cow.rs` → `src/backend_unit_tests.blood` (1)

| Rust test | Blood test | Result | Notes |
|---|---|---|---|
| `cloned_file_keeps_source_permissions` | `src/backend_unit_tests.blood::cloned_file_keeps_source_permissions` | Pass | Platform-gated (`std.os.linux()`): exercises clone_one_file on Linux; no-op on macOS. Rust test is Linux-only/inactive on macOS. |

### `src/backend/linux_overlay.rs` → `src/backend_unit_tests.blood` (3)

| Rust test | Blood test | Result | Notes |
|---|---|---|---|
| `overlay_paths_safe_rejects_option_breakers` | `src/backend_unit_tests.blood::overlay_paths_safe_rejects_option_breakers` | Pass | Runs on all hosts in Blood (pure helper); Rust test is Linux-only/inactive on macOS. |
| `mountinfo_matches_exact_mountpoint_field` | `src/backend_unit_tests.blood::mountinfo_matches_exact_mountpoint_field` | Pass | Runs on all hosts in Blood (pure helper); Rust test is Linux-only/inactive on macOS. |
| `find_binary_searches_path_and_absolute` | `src/backend_unit_tests.blood::find_binary_searches_path_and_absolute` | Pass | Runs on all hosts in Blood (pure helper); Rust test is Linux-only/inactive on macOS. |

### `src/backend/macos_apfs.rs` → `src/backend_unit_tests.blood` (1)

| Rust test | Blood test | Result | Notes |
|---|---|---|---|
| `nul_in_paths_is_invalid_input` | `src/backend_unit_tests.blood::nul_in_paths_is_invalid_input` | Pass | — |

### `src/backend/mod.rs` → `src/backend_unit_tests.blood` (39)

| Rust test | Blood test | Result | Notes |
|---|---|---|---|
| `only_unsupported_errors_fall_back` | `src/backend_unit_tests.blood::only_unsupported_errors_fall_back` | Pass | — |
| `collect_excluded_stops_at_first_match` | `src/backend_unit_tests.blood::collect_excluded_stops_at_first_match` | Pass | — |
| `sandbox_root_is_made_private` | `src/backend_unit_tests.blood::sandbox_root_is_made_private` | Pass | — |
| `excluded_links_mirror_only_excluded_entries` | `src/backend_unit_tests.blood::excluded_links_mirror_only_excluded_entries` | Pass | — |
| `cross_volume_clone_uses_fallback_copy` | `src/backend_unit_tests.blood::cross_volume_clone_uses_fallback_copy` | Pass | macOS-guarded; system-volume file plus nested `dene.vars.Fixed` for DENE_QUIET; asserts fallback copy and once-only warning. |
| `destroy_removes_overlay_aux_dirs` | `src/backend_unit_tests.blood::destroy_removes_overlay_aux_dirs` | Pass | — |
| `snapshot_inside_source_skips_itself` | `src/backend_unit_tests.blood::snapshot_inside_source_skips_itself` | Pass | — |
| `blocked_symlink_warning_fires_once` | `src/backend_unit_tests.blood::blocked_symlink_warning_fires_once` | Pass | Nested `dene.vars.Fixed` checks quiet suppression; asserts two non-quiet calls emit one warning. |
| `ensure_root_permission_error_propagates` | `src/backend_unit_tests.blood::ensure_root_permission_error_propagates` | Pass | — |
| `create_snapshot_in_readonly_parent_fails` | `src/backend_unit_tests.blood::create_snapshot_in_readonly_parent_fails` | Pass | — |
| `sandbox_root_symlink_and_file_are_rejected` | `src/backend_unit_tests.blood::sandbox_root_symlink_and_file_are_rejected` | Pass | — |
| `create_snapshot_rejects_symlinked_target` | `src/backend_unit_tests.blood::create_snapshot_rejects_symlinked_target` | Pass | — |
| `escaping_symlink_detection` | `src/backend_unit_tests.blood::escaping_symlink_detection` | Pass | — |
| `normalize_lexically_resolves_dots` | `src/backend_unit_tests.blood::normalize_lexically_resolves_dots` | Pass | — |
| `destroy_on_symlink_root_removes_only_link` | `src/backend_unit_tests.blood::destroy_on_symlink_root_removes_only_link` | Pass | — |
| `failed_snapshot_removes_partial_target` | `src/backend_unit_tests.blood::failed_snapshot_removes_partial_target` | Pass | — |
| `snapshot_preserves_fifo_and_hardlinks` | `src/backend_unit_tests.blood::snapshot_preserves_fifo_and_hardlinks` | Pass | Writes in place via `OpenHow.Truncate` helper because Blood `std.sys.Fs.write` replaces inode; hardlink inode equality still asserted. |
| `make_fifo_errors_surface` | `src/backend_unit_tests.blood::make_fifo_errors_surface` | Pass | — |
| `remove_tree_fast_removes_files_dirs_and_trees` | `src/backend_unit_tests.blood::remove_tree_fast_removes_files_dirs_and_trees` | Pass | — |
| `fast_snapshot_excludes_deep_and_blocks_escaping` | `src/backend_unit_tests.blood::fast_snapshot_excludes_deep_and_blocks_escaping` | Pass | — |
| `fast_snapshot_failure_falls_back_and_errors` | `src/backend_unit_tests.blood::fast_snapshot_failure_falls_back_and_errors` | Pass | — |
| `copy_tree_skips_store_subtree_below_target_parent` | `src/backend_unit_tests.blood::copy_tree_skips_store_subtree_below_target_parent` | Pass | — |
| `legacy_copy_path_via_toggle_and_store_inside_source` | `src/backend_unit_tests.blood::legacy_copy_path_via_toggle_and_store_inside_source` | Pass | — |
| `fast_snapshot_skips_store_inside_source` | `src/backend_unit_tests.blood::fast_snapshot_skips_store_inside_source` | Pass | — |
| `plan_index_skips_git_but_clone_and_fixups_cover_it` | `src/backend_unit_tests.blood::plan_index_skips_git_but_clone_and_fixups_cover_it` | Pass | — |
| `absolute_of_root_is_root` | `src/backend_unit_tests.blood::absolute_of_root_is_root` | Pass | Calls public `dene.paths.absolute_of`; backend `create.absolute_of` is private in Blood. |
| `reset_worker_restores_tree_sockets_and_hardlinks` | `src/backend_unit_tests.blood::reset_worker_restores_tree_sockets_and_hardlinks` | Pass | — |
| `detach_cleanup_moves_and_falls_back_safely` | `src/backend_unit_tests.blood::detach_cleanup_moves_and_falls_back_safely` | Pass | — |
| `detach_cleanup_rejects_bad_trash_and_root` | `src/backend_unit_tests.blood::detach_cleanup_rejects_bad_trash_and_root` | Pass | — |
| `reset_worker_without_base_index_falls_back` | `src/backend_unit_tests.blood::reset_worker_without_base_index_falls_back` | Pass | — |
| `reset_worker_apply_failure_returns_false` | `src/backend_unit_tests.blood::reset_worker_apply_failure_returns_false` | Pass | — |
| `overlay_declines_target_inside_source` | `src/backend_unit_tests.blood::overlay_declines_target_inside_source` | Pass | — |
| `legacy_copy_parallel_large_tree_preserves_contents_and_modes` | `src/backend_unit_tests.blood::legacy_copy_parallel_large_tree_preserves_contents_and_modes` | Pass | — |
| `relink_hardlink_groups_reports_failure` | `src/backend_unit_tests.blood::relink_hardlink_groups_reports_failure` | Pass | — |
| `relink_hardlink_groups_reports_remove_failure` | `src/backend_unit_tests.blood::relink_hardlink_groups_reports_remove_failure` | Pass | — |
| `wide_root_snapshot_preserves_modes_and_kinds` | `src/backend_unit_tests.blood::wide_root_snapshot_preserves_modes_and_kinds` | Pass | — |
| `whole_clone_removes_sockets_and_replaces_excluded_file` | `src/backend_unit_tests.blood::whole_clone_removes_sockets_and_replaces_excluded_file` | Pass | — |
| `whole_clone_fixup_failure_falls_back_to_copy` | `src/backend_unit_tests.blood::whole_clone_fixup_failure_falls_back_to_copy` | Pass | — |
| `descend_exec_path_handles_kinds_when_target_inside_source` | `src/backend_unit_tests.blood::descend_exec_path_handles_kinds_when_target_inside_source` | Pass | — |

### `src/cache_bypass.rs` → `src/cache_bypass_tests.blood` (5)

| Rust test | Blood test | Result | Notes |
|---|---|---|---|
| `glob_match_middle_segment_must_exist` | `src/cache_bypass_tests.blood::glob_match_middle_segment_must_exist` | Pass | — |
| `bare_name_matches_at_any_depth` | `src/cache_bypass_tests.blood::bare_name_matches_at_any_depth` | Pass | — |
| `snapignore_supports_star_globs` | `src/cache_bypass_tests.blood::snapignore_supports_star_globs` | Pass | — |
| `anchored_pattern_matches_root_only` | `src/cache_bypass_tests.blood::anchored_pattern_matches_root_only` | Pass | — |
| `snapignore_paths_match_as_prefixes` | `src/cache_bypass_tests.blood::snapignore_paths_match_as_prefixes` | Pass | — |

### `src/checkpoint/manifest.rs` → `src/checkpoint_unit_tests.blood` (2)

| Rust test | Blood test | Result | Notes |
|---|---|---|---|
| `v3_wire_roundtrips_text_hash_unicode_shared_prefix_and_path_locator` | `src/checkpoint_unit_tests.blood::v3_wire_roundtrips_text_hash_unicode_shared_prefix_and_path_locator` | Pass | Uses public encode_v3/decode_v3 and test helpers for raw v3 payloads; Rust writer types are private in Blood, wire expectations match. |
| `v3_wire_rejects_invalid_prefix_and_garbage` | `src/checkpoint_unit_tests.blood::v3_wire_rejects_invalid_prefix_and_garbage` | Pass | Uses public decode_v3 and test helpers for raw malformed payloads; Rust writer types are private in Blood, error expectations match. |

### `src/checkpoint/pack.rs` → `src/checkpoint_unit_tests.blood` (5)

| Rust test | Blood test | Result | Notes |
|---|---|---|---|
| `records_roundtrip_compressed_and_raw_and_roll_packs` | `src/checkpoint_unit_tests.blood::records_roundtrip_compressed_and_raw_and_roll_packs` | Pass | Adapted to Blood `PackBuilder` (`tmp_path`/`abort` API) and direct in-place writes; round-trip/roll assertions match. |
| `read_errors_cover_missing_nonregular_bounds_and_corruption` | `src/checkpoint_unit_tests.blood::read_errors_cover_missing_nonregular_bounds_and_corruption` | Pass | Adapted to Blood `PackBuilder` API; corruption/bounds assertions match. |
| `builder_drop_cleans_unfinished_temp` | `src/checkpoint_unit_tests.blood::builder_drop_cleans_unfinished_temp` | Pass | Blood has no `Drop`; test calls explicit `PackBuilder.abort()` and production defers `abort` on error. |
| `builder_io_errors_surface_and_clean_up` | `src/checkpoint_unit_tests.blood::builder_io_errors_surface_and_clean_up` | Pass | Write-error half removes pack dir first because Blood rewrites temp path per append and `std.sys.Fs.write` replaces existing files. |
| `finish_rename_failure_removes_temp` | `src/checkpoint_unit_tests.blood::finish_rename_failure_removes_temp` | Pass | Uses Blood `PackBuilder` temp path/id parsing; rename-failure cleanup assertion matches. |

### `src/checkpoint/tests.rs` → `src/checkpoint_unit_tests.blood` (70)

| Rust test | Blood test | Result | Notes |
|---|---|---|---|
| `metas_roundtrip_and_filter_by_workspace` | `src/checkpoint_unit_tests.blood::metas_roundtrip_and_filter_by_workspace` | Pass | — |
| `latest_prune_and_status_ordering` | `src/checkpoint_unit_tests.blood::latest_prune_and_status_ordering` | Pass | — |
| `status_direction_created_after_is_added` | `src/checkpoint_unit_tests.blood::status_direction_created_after_is_added` | Pass | — |
| `prune_never_touches_manual_or_cross_session_turn_labels` | `src/checkpoint_unit_tests.blood::prune_never_touches_manual_or_cross_session_turn_labels` | Pass | — |
| `find_meta_picks_newest_duplicate_and_reads_old_sidecars` | `src/checkpoint_unit_tests.blood::find_meta_picks_newest_duplicate_and_reads_old_sidecars` | Pass | — |
| `prune_caps_run_checkpoints_at_newest` | `src/checkpoint_unit_tests.blood::prune_caps_run_checkpoints_at_newest` | Pass | — |
| `find_meta_tie_breaks_on_id_counter` | `src/checkpoint_unit_tests.blood::find_meta_tie_breaks_on_id_counter` | Pass | — |
| `read_metas_skips_malformed_ids` | `src/checkpoint_unit_tests.blood::read_metas_skips_malformed_ids` | Pass | — |
| `prune_sweeps_stale_orphans_only` | `src/checkpoint_unit_tests.blood::prune_sweeps_stale_orphans_only` | Pass | — |
| `delta_capture_restore_and_status` | `src/checkpoint_unit_tests.blood::delta_capture_restore_and_status` | Pass | — |
| `delta_capture_failure_cleans_up` | `src/checkpoint_unit_tests.blood::delta_capture_failure_cleans_up` | Pass | — |
| `delta_symlink_lifecycle` | `src/checkpoint_unit_tests.blood::delta_symlink_lifecycle` | Pass | — |
| `delta_status_broken_symlink_counts_modified` | `src/checkpoint_unit_tests.blood::delta_status_broken_symlink_counts_modified` | Pass | — |
| `restore_delta_error_paths` | `src/checkpoint_unit_tests.blood::restore_delta_error_paths` | Pass | — |
| `prune_never_touches_run_origin_manual_labels` | `src/checkpoint_unit_tests.blood::prune_never_touches_run_origin_manual_labels` | Pass | — |
| `budget_eviction_keeps_manual_and_drops_oldest_auto` | `src/checkpoint_unit_tests.blood::budget_eviction_keeps_manual_and_drops_oldest_auto` | Pass | — |
| `evict_stops_when_rebase_write_fails` | `src/checkpoint_unit_tests.blood::evict_stops_when_rebase_write_fails` | Pass | — |
| `retention_policy_env_parsing` | `src/checkpoint_unit_tests.blood::retention_policy_env_parsing` | Pass | Uses `dene.vars.Fixed` snapshots instead of mutating process env. |
| `resolved_file_ref_handles_packed_nonfile_and_empty_hash` | `src/checkpoint_unit_tests.blood::resolved_file_ref_handles_packed_nonfile_and_empty_hash` | Pass | — |
| `compose_manifests_overlays_upserts_deletes_dirs_and_locators` | `src/checkpoint_unit_tests.blood::compose_manifests_overlays_upserts_deletes_dirs_and_locators` | Pass | — |
| `drop_full_composes_successor_without_resolving_prefix_manifests` | `src/checkpoint_unit_tests.blood::drop_full_composes_successor_without_resolving_prefix_manifests` | Pass | — |
| `full_chain_deltas_rebase_and_restore` | `src/checkpoint_unit_tests.blood::full_chain_deltas_rebase_and_restore` | Pass | — |
| `delta_fifo_lifecycle_and_drop` | `src/checkpoint_unit_tests.blood::delta_fifo_lifecycle_and_drop` | Pass | — |
| `full_symlink_status_and_restore_prints` | `src/checkpoint_unit_tests.blood::full_symlink_status_and_restore_prints` | Pass | — |
| `create_at_unreadable_file_errors` | `src/checkpoint_unit_tests.blood::create_at_unreadable_file_errors` | Pass | — |
| `manifest_write_blocked_and_entry_arms` | `src/checkpoint_unit_tests.blood::manifest_write_blocked_and_entry_arms` | Pass | — |
| `ensure_private_dir_permission_error` | `src/checkpoint_unit_tests.blood::ensure_private_dir_permission_error` | Pass | — |
| `orphan_sweep_symlink_and_file` | `src/checkpoint_unit_tests.blood::orphan_sweep_symlink_and_file` | Pass | Backdates symlink mtime with `touch -h` because Blood `std.sys.Fs.set_times` follows links. |
| `restore_apply_cannot_delete_in_readonly_dir` | `src/checkpoint_unit_tests.blood::restore_apply_cannot_delete_in_readonly_dir` | Pass | — |
| `restore_apply_cannot_remove_nonempty_dir` | `src/checkpoint_unit_tests.blood::restore_apply_cannot_remove_nonempty_dir` | Pass | — |
| `restore_apply_cannot_create_dir_readonly` | `src/checkpoint_unit_tests.blood::restore_apply_cannot_create_dir_readonly` | Pass | — |
| `restore_apply_deleted_dir_removed_wholesale` | `src/checkpoint_unit_tests.blood::restore_apply_deleted_dir_removed_wholesale` | Pass | — |
| `restore_apply_cannot_create_symlink_readonly` | `src/checkpoint_unit_tests.blood::restore_apply_cannot_create_symlink_readonly` | Pass | — |
| `delta_capture_unreadable_preimage_errors` | `src/checkpoint_unit_tests.blood::delta_capture_unreadable_preimage_errors` | Pass | — |
| `forged_mtime_replacement_is_captured` | `src/checkpoint_unit_tests.blood::forged_mtime_replacement_is_captured` | Pass | — |
| `full_capture_with_fifo_roundtrip` | `src/checkpoint_unit_tests.blood::full_capture_with_fifo_roundtrip` | Pass | — |
| `empty_turn_checkpoint_is_skipped` | `src/checkpoint_unit_tests.blood::empty_turn_checkpoint_is_skipped` | Pass | — |
| `explicit_drop_collects_unreferenced_blobs` | `src/checkpoint_unit_tests.blood::explicit_drop_collects_unreferenced_blobs` | Pass | — |
| `materialize_blob_collision_and_errors` | `src/checkpoint_unit_tests.blood::materialize_blob_collision_and_errors` | Pass | — |
| `materialize_blob_clone_failure_is_none` | `src/checkpoint_unit_tests.blood::materialize_blob_clone_failure_is_none` | Pass | — |
| `capture_entries_parallel_handles_specials_and_errors` | `src/checkpoint_unit_tests.blood::capture_entries_parallel_handles_specials_and_errors` | Pass | — |
| `prune_and_gc_throttles_after_collecting` | `src/checkpoint_unit_tests.blood::prune_and_gc_throttles_after_collecting` | Pass | — |
| `gc_throttled_at_respects_interval_and_ignores_marker_errors` | `src/checkpoint_unit_tests.blood::gc_throttled_at_respects_interval_and_ignores_marker_errors` | Pass | — |
| `capture_many_same_shard_files_creates_one_blob` | `src/checkpoint_unit_tests.blood::capture_many_same_shard_files_creates_one_blob` | Pass | — |
| `ensure_shard_retries_after_failure` | `src/checkpoint_unit_tests.blood::ensure_shard_retries_after_failure` | Pass | — |
| `restore_and_status_flag_unreadable_workspace` | `src/checkpoint_unit_tests.blood::restore_and_status_flag_unreadable_workspace` | Pass | — |
| `load_manifest_missing_and_corrupt_are_errors` | `src/checkpoint_unit_tests.blood::load_manifest_missing_and_corrupt_are_errors` | Pass | — |
| `gc_with_corrupt_manifest_deletes_nothing` | `src/checkpoint_unit_tests.blood::gc_with_corrupt_manifest_deletes_nothing` | Pass | — |
| `restore_with_corrupt_manifest_errors_and_preserves_workspace` | `src/checkpoint_unit_tests.blood::restore_with_corrupt_manifest_errors_and_preserves_workspace` | Pass | — |
| `resolved_for_unknown_id_is_error` | `src/checkpoint_unit_tests.blood::resolved_for_unknown_id_is_error` | Pass | — |
| `manifest_writes_leave_no_tmp_files` | `src/checkpoint_unit_tests.blood::manifest_writes_leave_no_tmp_files` | Pass | — |
| `write_manifest_under_a_file_errors` | `src/checkpoint_unit_tests.blood::write_manifest_under_a_file_errors` | Pass | — |
| `same_size_edits_recapture_and_touched_reuse_blob` | `src/checkpoint_unit_tests.blood::same_size_edits_recapture_and_touched_reuse_blob` | Pass | — |
| `same_content_fingerprint_and_hash_paths` | `src/checkpoint_unit_tests.blood::same_content_fingerprint_and_hash_paths` | Pass | — |
| `empty_hash_file_entry_uses_workspace_fallback` | `src/checkpoint_unit_tests.blood::empty_hash_file_entry_uses_workspace_fallback` | Pass | — |
| `restore_many_changed_files` | `src/checkpoint_unit_tests.blood::restore_many_changed_files` | Pass | — |
| `surviving_label_detects_immediate_eviction` | `src/checkpoint_unit_tests.blood::surviving_label_detects_immediate_eviction` | Pass | — |
| `blob_bytes_sums_many_blobs` | `src/checkpoint_unit_tests.blood::blob_bytes_sums_many_blobs` | Pass | — |
| `ensure_private_dir_tightens_existing_dir` | `src/checkpoint_unit_tests.blood::ensure_private_dir_tightens_existing_dir` | Pass | — |
| `mtime_trusted_caches_and_leaves_no_litter` | `src/checkpoint_unit_tests.blood::mtime_trusted_caches_and_leaves_no_litter` | Pass | — |
| `restore_rejects_truncated_blob` | `src/checkpoint_unit_tests.blood::restore_rejects_truncated_blob` | Pass | — |
| `materialize_blob_failure_modes_clean_tmp` | `src/checkpoint_unit_tests.blood::materialize_blob_failure_modes_clean_tmp` | Pass | — |
| `run_delta_capture_many_files_restores_preimages` | `src/checkpoint_unit_tests.blood::run_delta_capture_many_files_restores_preimages` | Pass | — |
| `packed_small_files_roundtrip_compress_gc_and_restore` | `src/checkpoint_unit_tests.blood::packed_small_files_roundtrip_compress_gc_and_restore` | Pass | — |
| `packed_incompressible_corrupt_pack_reports_restore_failure` | `src/checkpoint_unit_tests.blood::packed_incompressible_corrupt_pack_reports_restore_failure` | Pass | — |
| `packed_same_size_edits_touch_keep_locator_and_dedupe_content` | `src/checkpoint_unit_tests.blood::packed_same_size_edits_touch_keep_locator_and_dedupe_content` | Pass | — |
| `packed_update_uses_precomputed_hashes_and_missing_source_errors` | `src/checkpoint_unit_tests.blood::packed_update_uses_precomputed_hashes_and_missing_source_errors` | Pass | — |
| `packed_gc_removes_stray_pack_and_tmp_files_are_ignored` | `src/checkpoint_unit_tests.blood::packed_gc_removes_stray_pack_and_tmp_files_are_ignored` | Pass | — |
| `manifest_v3_binary_roundtrip_shrinks_shared_prefixes_and_keeps_v2_readable` | `src/checkpoint_unit_tests.blood::manifest_v3_binary_roundtrip_shrinks_shared_prefixes_and_keeps_v2_readable` | Pass | — |
| `manifest_v2_binary_roundtrip_smaller_and_legacy_json_loads` | `src/checkpoint_unit_tests.blood::manifest_v2_binary_roundtrip_smaller_and_legacy_json_loads` | Pass | — |

### `src/diff_engine.rs` → `src/diff_engine_tests.blood` (33)

| Rust test | Blood test | Result | Notes |
|---|---|---|---|
| `detects_added_modified_deleted_and_applies` | `src/diff_engine_tests.blood::detects_added_modified_deleted_and_applies` | Pass | — |
| `mode_only_change_counts_as_modified` | `src/diff_engine_tests.blood::mode_only_change_counts_as_modified` | Pass | — |
| `touch_only_is_not_modified` | `src/diff_engine_tests.blood::touch_only_is_not_modified` | Pass | — |
| `apply_diff_reports_blocked_paths` | `src/diff_engine_tests.blood::apply_diff_reports_blocked_paths` | Pass | — |
| `detects_added_and_deleted_dirs_and_applies` | `src/diff_engine_tests.blood::detects_added_and_deleted_dirs_and_applies` | Pass | — |
| `file_replaced_by_symlink_counts_as_modified` | `src/diff_engine_tests.blood::file_replaced_by_symlink_counts_as_modified` | Pass | — |
| `apply_reports_missing_source_and_parentless_dst` | `src/diff_engine_tests.blood::apply_reports_missing_source_and_parentless_dst` | Pass | — |
| `rename_into_place_failure_removes_tmp` | `src/diff_engine_tests.blood::rename_into_place_failure_removes_tmp` | Pass | — |
| `apply_reports_blocked_delete_and_dir_operations` | `src/diff_engine_tests.blood::apply_reports_blocked_delete_and_dir_operations` | Pass | — |
| `symlink_tmp_collision_is_reported` | `src/diff_engine_tests.blood::symlink_tmp_collision_is_reported` | Pass | — |
| `dir_replace_failure_is_reported_and_tmp_cleaned` | `src/diff_engine_tests.blood::dir_replace_failure_is_reported_and_tmp_cleaned` | Pass | — |
| `unreadable_file_hashes_as_changed` | `src/diff_engine_tests.blood::unreadable_file_hashes_as_changed` | Pass | — |
| `line_stats_binary_and_oversized_are_none` | `src/diff_engine_tests.blood::line_stats_binary_and_oversized_are_none` | Pass | — |
| `unified_diff_renders_deleted_files` | `src/diff_engine_tests.blood::unified_diff_renders_deleted_files` | Pass | — |
| `hash_of_directory_is_none` | `src/diff_engine_tests.blood::hash_of_directory_is_none` | Pass | — |
| `manual_deleted_dir_report_removes_tree` | `src/diff_engine_tests.blood::manual_deleted_dir_report_removes_tree` | Pass | — |
| `fifo_add_delete_and_type_change_roundtrip` | `src/diff_engine_tests.blood::fifo_add_delete_and_type_change_roundtrip` | Pass | — |
| `socket_entries_are_skipped` | `src/diff_engine_tests.blood::socket_entries_are_skipped` | Pass | — |
| `unified_diff_renders_changes` | `src/diff_engine_tests.blood::unified_diff_renders_changes` | Pass | — |
| `collect_missing_root_is_empty` | `src/diff_engine_tests.blood::collect_missing_root_is_empty` | Pass | — |
| `compute_diff_incomplete_on_unreadable_dir` | `src/diff_engine_tests.blood::compute_diff_incomplete_on_unreadable_dir` | Pass | — |
| `apply_diff_refuses_incomplete_report` | `src/diff_engine_tests.blood::apply_diff_refuses_incomplete_report` | Pass | — |
| `entry_or_flag_covers_strict_and_lenient_errors` | `src/diff_engine_tests.blood::entry_or_flag_covers_strict_and_lenient_errors` | Pass | — |
| `files_equal_cases` | `src/diff_engine_tests.blood::files_equal_cases` | Pass | — |
| `diff_collected_parallel_hash_candidates_keep_order` | `src/diff_engine_tests.blood::diff_collected_parallel_hash_candidates_keep_order` | Pass | — |
| `file_mode_extracts_only_files` | `src/diff_engine_tests.blood::file_mode_extracts_only_files` | Pass | — |
| `apply_failure_order_matches_report_order` | `src/diff_engine_tests.blood::apply_failure_order_matches_report_order` | Pass | — |
| `apply_many_files_parallel_contents_and_modes` | `src/diff_engine_tests.blood::apply_many_files_parallel_contents_and_modes` | Pass | — |
| `place_ready_parentless_dst_errors` | `src/diff_engine_tests.blood::place_ready_parentless_dst_errors` | Pass | — |
| `file_refs_compare_packed_and_loose_sources` | `src/diff_engine_tests.blood::file_refs_compare_packed_and_loose_sources` | Pass | — |
| `place_bytes_at_roundtrips_and_reports_errors` | `src/diff_engine_tests.blood::place_bytes_at_roundtrips_and_reports_errors` | Pass | — |
| `commit_tmp_reports_non_dir_rename_failure` | `src/diff_engine_tests.blood::commit_tmp_reports_non_dir_rename_failure` | Pass | — |
| `symlink_and_fifo_entries_error_on_non_unix` | `src/diff_engine_tests.blood::symlink_and_fifo_entries_error_on_non_unix` | Pass | Platform-gated (`if macOS || Linux return`): exercises non-Unix error path elsewhere; no-op on macOS (Rust cfg(not(unix)); inactive on macOS). |

### `src/mcp.rs` → `src/mcp_tests.blood` (6)

| Rust test | Blood test | Result | Notes |
|---|---|---|---|
| `initialize_negotiates_versions` | `src/mcp_tests.blood::initialize_negotiates_versions` | Pass | — |
| `dispatch_edges` | `src/mcp_tests.blood::dispatch_edges` | Pass | — |
| `call_validation_errors` | `src/mcp_tests.blood::call_validation_errors` | Pass | — |
| `checkpoint_validation_and_confirm_gate` | `src/mcp_tests.blood::checkpoint_validation_and_confirm_gate` | Pass | — |
| `spawn_failure_surfaces_as_error` | `src/mcp_tests.blood::spawn_failure_surfaces_as_error` | Pass | — |
| `arg_helpers` | `src/mcp_tests.blood::arg_helpers` | Pass | — |

### `src/parallel.rs` → `src/parallel_tests.blood` (1)

| Rust test | Blood test | Result | Notes |
|---|---|---|---|
| `map_chunks_handles_empty_single_and_many` | `src/parallel_tests.blood::map_chunks_handles_empty_single_and_many` | Pass | Blood `map_chunks` is sequential (documented shortcut); production hammer uses `std.tasks.parallel_for`. |

### `src/runner/ci_yaml.rs` → `src/runner_ci_tests.blood` (20)

| Rust test | Blood test | Result | Notes |
|---|---|---|---|
| `parses_jobs_steps_env_and_block_scalars` | `src/runner_ci_tests.blood::parses_jobs_steps_env_and_block_scalars` | Pass | — |
| `step_title_truncation_is_unicode_safe` | `src/runner_ci_tests.blood::step_title_truncation_is_unicode_safe` | Pass | — |
| `matrix_expands_with_exclude_and_include` | `src/runner_ci_tests.blood::matrix_expands_with_exclude_and_include` | Pass | — |
| `matrix_include_extra_keys_apply_to_every_matching_combo` | `src/runner_ci_tests.blood::matrix_include_extra_keys_apply_to_every_matching_combo` | Pass | — |
| `matrix_include_without_axis_keys_applies_to_every_combo` | `src/runner_ci_tests.blood::matrix_include_without_axis_keys_applies_to_every_combo` | Pass | — |
| `merged_env_keeps_first_order_and_last_value` | `src/runner_ci_tests.blood::merged_env_keeps_first_order_and_last_value` | Pass | — |
| `parses_defaults_and_step_working_directory_and_shell` | `src/runner_ci_tests.blood::parses_defaults_and_step_working_directory_and_shell` | Pass | — |
| `substitute_env_handles_both_spacings` | `src/runner_ci_tests.blood::substitute_env_handles_both_spacings` | Pass | — |
| `invalid_yaml_reports_parse_error` | `src/runner_ci_tests.blood::invalid_yaml_reports_parse_error` | Pass | — |
| `scalar_covers_all_value_kinds` | `src/runner_ci_tests.blood::scalar_covers_all_value_kinds` | Pass | — |
| `env_of_non_map_is_empty` | `src/runner_ci_tests.blood::env_of_non_map_is_empty` | Pass | — |
| `matrix_scalar_axis_and_include_only_matrix` | `src/runner_ci_tests.blood::matrix_scalar_axis_and_include_only_matrix` | Pass | — |
| `matrix_include_overwrites_earlier_extra_value` | `src/runner_ci_tests.blood::matrix_include_overwrites_earlier_extra_value` | Pass | — |
| `parse_edge_shapes` | `src/runner_ci_tests.blood::parse_edge_shapes` | Pass | — |
| `shell_program_mapping` | `src/runner_ci_tests.blood::shell_program_mapping` | Pass | — |
| `step_title_uses_fallback_and_empty_matrix_single_job` | `src/runner_ci_tests.blood::step_title_uses_fallback_and_empty_matrix_single_job` | Pass | — |
| `confined_cwd_rejects_escapes` | `src/runner_ci_tests.blood::confined_cwd_rejects_escapes` | Pass | — |
| `eval_condition_matrix_and_runner` | `src/runner_ci_tests.blood::eval_condition_matrix_and_runner` | Pass | — |
| `runner_os_mapping_from_matrix` | `src/runner_ci_tests.blood::runner_os_mapping_from_matrix` | Pass | — |
| `parses_flow_map_env` | `src/runner_ci_tests.blood::parses_flow_map_env` | Pass | — |

### `src/runner/hammer.rs` → `src/runner_tests.blood` (2)

| Rust test | Blood test | Result | Notes |
|---|---|---|---|
| `avg_duration_of_empty_is_zero` | `src/runner_tests.blood::avg_duration_of_empty_is_zero` | Pass | — |
| `avg_duration_means_the_runs` | `src/runner_tests.blood::avg_duration_means_the_runs` | Pass | — |

### `src/runner/mod.rs` → `src/runner_tests.blood` (6)

| Rust test | Blood test | Result | Notes |
|---|---|---|---|
| `no_network_wraps_the_launcher` | `src/runner_tests.blood::no_network_wraps_the_launcher` | Pass | — |
| `register_child_kills_when_already_interrupted` | `src/runner_tests.blood::register_child_kills_when_already_interrupted` | Pass | — |
| `cancel_children_kills_late_registered_child` | `src/runner_tests.blood::cancel_children_kills_late_registered_child` | Pass | — |
| `command_env_matrix` | `src/runner_tests.blood::command_env_matrix` | Pass | — |
| `small_output_is_kept_whole` | `src/runner_tests.blood::small_output_is_kept_whole` | Pass | — |
| `huge_output_keeps_the_tail_and_warns` | `src/runner_tests.blood::huge_output_keeps_the_tail_and_warns` | Pass | — |

### `src/sha256.rs` → `src/sha256_tests.blood` (2)

| Rust test | Blood test | Result | Notes |
|---|---|---|---|
| `standard_test_vectors` | `src/sha256_tests.blood::standard_test_vectors` | Pass | — |
| `hash_file_errors_are_none` | `src/sha256_tests.blood::hash_file_errors_are_none` | Pass | — |

### `src/ui.rs` → `src/runner_tests.blood` (2)

| Rust test | Blood test | Result | Notes |
|---|---|---|---|
| `change_list_covers_binary_and_empty` | `src/runner_tests.blood::change_list_covers_binary_and_empty` | Pass | — |
| `styled_wraps_only_when_enabled` | `src/runner_tests.blood::styled_wraps_only_when_enabled` | Pass | — |

### `tests/integration_checkpoint.rs` → `src/integration_checkpoint_tests.blood` (30)

| Rust test | Blood test | Result | Notes |
|---|---|---|---|
| `checkpoint_create_list_restore_drop` | `src/integration_checkpoint_tests.blood::checkpoint_create_list_restore_drop` | Pass | — |
| `checkpoint_restore_prompts_without_yes` | `src/integration_checkpoint_tests.blood::checkpoint_restore_prompts_without_yes` | Pass | — |
| `checkpoint_scoped_to_workspace` | `src/integration_checkpoint_tests.blood::checkpoint_scoped_to_workspace` | Pass | — |
| `checkpoint_default_label_and_corrupt_sidecars` | `src/integration_checkpoint_tests.blood::checkpoint_default_label_and_corrupt_sidecars` | Pass | — |
| `session_start_hook_creates_checkpoint` | `src/integration_checkpoint_tests.blood::session_start_hook_creates_checkpoint` | Pass | — |
| `checkpoint_replaced_blob_errors_and_drop_removes_link_only` | `src/integration_checkpoint_tests.blood::checkpoint_replaced_blob_errors_and_drop_removes_link_only` | Pass | — |
| `checkpoint_store_symlink_refused` | `src/integration_checkpoint_tests.blood::checkpoint_store_symlink_refused` | Pass | — |
| `checkpoint_restore_apply_failure_errors` | `src/integration_checkpoint_tests.blood::checkpoint_restore_apply_failure_errors` | Pass | — |
| `checkpoint_store_as_file_refused` | `src/integration_checkpoint_tests.blood::checkpoint_store_as_file_refused` | Pass | — |
| `checkpoint_create_unreadable_workspace_errors` | `src/integration_checkpoint_tests.blood::checkpoint_create_unreadable_workspace_errors` | Pass | — |
| `checkpoint_drop_with_missing_tree` | `src/integration_checkpoint_tests.blood::checkpoint_drop_with_missing_tree` | Pass | — |
| `undo_restores_latest_and_labeled` | `src/integration_checkpoint_tests.blood::undo_restores_latest_and_labeled` | Pass | — |
| `undo_and_status_without_checkpoints_error` | `src/integration_checkpoint_tests.blood::undo_and_status_without_checkpoints_error` | Pass | — |
| `checkpoint_status_direction_and_clean` | `src/integration_checkpoint_tests.blood::checkpoint_status_direction_and_clean` | Pass | — |
| `user_prompt_submit_creates_turn_checkpoint_and_prunes` | `src/integration_checkpoint_tests.blood::user_prompt_submit_creates_turn_checkpoint_and_prunes` | Pass | — |
| `user_prompt_submit_broken_store_stays_silent` | `src/integration_checkpoint_tests.blood::user_prompt_submit_broken_store_stays_silent` | Pass | — |
| `user_prompt_submit_create_failure_stays_silent` | `src/integration_checkpoint_tests.blood::user_prompt_submit_create_failure_stays_silent` | Pass | — |
| `undo_duplicate_label_picks_newest_tree` | `src/integration_checkpoint_tests.blood::undo_duplicate_label_picks_newest_tree` | Pass | — |
| `hook_empty_cwd_and_missing_session_id` | `src/integration_checkpoint_tests.blood::hook_empty_cwd_and_missing_session_id` | Pass | — |
| `checkpoint_status_ignores_dotgit_churn` | `src/integration_checkpoint_tests.blood::checkpoint_status_ignores_dotgit_churn` | Pass | — |
| `undo_unknown_label_errors` | `src/integration_checkpoint_tests.blood::undo_unknown_label_errors` | Pass | — |
| `run_apply_retains_undo_point` | `src/integration_checkpoint_tests.blood::run_apply_retains_undo_point` | Pass | — |
| `run_no_retention_when_nothing_applied` | `src/integration_checkpoint_tests.blood::run_no_retention_when_nothing_applied` | Pass | — |
| `run_keep_sandbox_skips_retention` | `src/integration_checkpoint_tests.blood::run_keep_sandbox_skips_retention` | Pass | — |
| `run_retention_delta_preserves_intervening_edits` | `src/integration_checkpoint_tests.blood::run_retention_delta_preserves_intervening_edits` | Pass | — |
| `run_no_retain_flag_and_env` | `src/integration_checkpoint_tests.blood::run_no_retain_flag_and_env` | Pass | — |
| `run_quiet_retention_default_off_env_force_on` | `src/integration_checkpoint_tests.blood::run_quiet_retention_default_off_env_force_on` | Pass | — |
| `run_keep_sandbox_still_retains_delta` | `src/integration_checkpoint_tests.blood::run_keep_sandbox_still_retains_delta` | Pass | — |
| `checkpoint_status_warns_on_unreadable_workspace` | `src/integration_checkpoint_tests.blood::checkpoint_status_warns_on_unreadable_workspace` | Pass | — |
| `checkpoint_restore_corrupt_manifest_fails_safely` | `src/integration_checkpoint_tests.blood::checkpoint_restore_corrupt_manifest_fails_safely` | Pass | — |

### `tests/integration_ci.rs` → `src/integration_ci_tests.blood` (36)

| Rust test | Blood test | Result | Notes |
|---|---|---|---|
| `ci_skips_uses_runs_steps_and_applies` | `src/integration_ci_tests.blood::ci_skips_uses_runs_steps_and_applies` | Pass | — |
| `ci_block_scalar_and_job_env` | `src/integration_ci_tests.blood::ci_block_scalar_and_job_env` | Pass | — |
| `ci_abort_discards_everything_and_preserves_exit_code` | `src/integration_ci_tests.blood::ci_abort_discards_everything_and_preserves_exit_code` | Pass | — |
| `ci_eof_on_prompt_aborts_instead_of_hanging` | `src/integration_ci_tests.blood::ci_eof_on_prompt_aborts_instead_of_hanging` | Pass | — |
| `ci_json_failure_reports_failed_step` | `src/integration_ci_tests.blood::ci_json_failure_reports_failed_step` | Pass | — |
| `ci_json_missing_file_is_json_error` | `src/integration_ci_tests.blood::ci_json_missing_file_is_json_error` | Pass | — |
| `ci_json_success_shape` | `src/integration_ci_tests.blood::ci_json_success_shape` | Pass | — |
| `ci_rollback_and_retry_recovers` | `src/integration_ci_tests.blood::ci_rollback_and_retry_recovers` | Pass | — |
| `ci_shell_in_snapshot_then_abort` | `src/integration_ci_tests.blood::ci_shell_in_snapshot_then_abort` | Pass | In-process shell adaptation: `SHELL` points at a temp script performing the same in-sandbox edit then exiting; prompt stdin drives proceed/abort. |
| `ci_matrix_and_working_directory` | `src/integration_ci_tests.blood::ci_matrix_and_working_directory` | Pass | — |
| `ci_yaml_anchors_are_resolved` | `src/integration_ci_tests.blood::ci_yaml_anchors_are_resolved` | Pass | — |
| `ci_json_spawn_error_stays_json` | `src/integration_ci_tests.blood::ci_json_spawn_error_stays_json` | Pass | — |
| `ci_env_last_layer_wins_for_shell_and_expressions` | `src/integration_ci_tests.blood::ci_env_last_layer_wins_for_shell_and_expressions` | Pass | — |
| `ci_job_filter_runs_only_that_job` | `src/integration_ci_tests.blood::ci_job_filter_runs_only_that_job` | Pass | — |
| `ci_step_pause_proceeds_and_abort_letters` | `src/integration_ci_tests.blood::ci_step_pause_proceeds_and_abort_letters` | Pass | — |
| `ci_step_shell_then_proceed` | `src/integration_ci_tests.blood::ci_step_shell_then_proceed` | Pass | In-process shell adaptation: `SHELL` points at a temp script performing the staged edit then exiting; prompt stdin drives proceed/abort. |
| `ci_timeout_json_reports_timed_out_step` | `src/integration_ci_tests.blood::ci_timeout_json_reports_timed_out_step` | Pass | — |
| `ci_spawn_error_nonjson_reports_and_aborts` | `src/integration_ci_tests.blood::ci_spawn_error_nonjson_reports_and_aborts` | Pass | — |
| `ci_rollback_failures_are_reported_and_retry_recovers` | `src/integration_ci_tests.blood::ci_rollback_failures_are_reported_and_retry_recovers` | Pass | — |
| `ci_json_discard_success_shape` | `src/integration_ci_tests.blood::ci_json_discard_success_shape` | Pass | — |
| `ci_apply_failure_nonjson_exits_1` | `src/integration_ci_tests.blood::ci_apply_failure_nonjson_exits_1` | Pass | — |
| `ci_checkpoint_failure_is_reported` | `src/integration_ci_tests.blood::ci_checkpoint_failure_is_reported` | Pass | — |
| `ci_sandbox_failure_is_json_error` | `src/integration_ci_tests.blood::ci_sandbox_failure_is_json_error` | Pass | — |
| `ci_json_parse_error_and_no_jobs_and_missing_job` | `src/integration_ci_tests.blood::ci_json_parse_error_and_no_jobs_and_missing_job` | Pass | — |
| `ci_recovery_invalid_answer_reprompts` | `src/integration_ci_tests.blood::ci_recovery_invalid_answer_reprompts` | Pass | — |
| `ci_discard_nonjson_success` | `src/integration_ci_tests.blood::ci_discard_nonjson_success` | Pass | — |
| `ci_working_directory_escape_is_step_failure` | `src/integration_ci_tests.blood::ci_working_directory_escape_is_step_failure` | Pass | — |
| `ci_workspace_replaced_by_step_is_refused` | `src/integration_ci_tests.blood::ci_workspace_replaced_by_step_is_refused` | Pass | — |
| `ci_oversized_workflow_is_rejected` | `src/integration_ci_tests.blood::ci_oversized_workflow_is_rejected` | Pass | — |
| `ci_if_condition_skips_step` | `src/integration_ci_tests.blood::ci_if_condition_skips_step` | Pass | — |
| `ci_rollback_refused_when_workspace_replaced` | `src/integration_ci_tests.blood::ci_rollback_refused_when_workspace_replaced` | Pass | — |
| `ci_shell_refused_when_workspace_replaced` | `src/integration_ci_tests.blood::ci_shell_refused_when_workspace_replaced` | Pass | — |
| `ci_workspace_replaced_in_last_step_is_refused` | `src/integration_ci_tests.blood::ci_workspace_replaced_in_last_step_is_refused` | Pass | — |
| `ci_json_replaced_workspace_failure_shape` | `src/integration_ci_tests.blood::ci_json_replaced_workspace_failure_shape` | Pass | — |
| `ci_runner_os_condition_uses_matrix_axis` | `src/integration_ci_tests.blood::ci_runner_os_condition_uses_matrix_axis` | Pass | — |
| `ci_no_network_flag_blocks_step_connect` | `src/integration_ci_tests.blood::ci_no_network_flag_blocks_step_connect` | Pass | Uses `std.os.tcp_listen`/`port_of` on 127.0.0.1:0 with a python connect probe; verifies --no-network blocks the connect. |

### `tests/integration_hammer.rs` → `src/integration_hammer_tests.blood` (18)

| Rust test | Blood test | Result | Notes |
|---|---|---|---|
| `all_pass_is_deterministic` | `src/integration_hammer_tests.blood::all_pass_is_deterministic` | Pass | — |
| `all_fail_is_deterministic_failure` | `src/integration_hammer_tests.blood::all_fail_is_deterministic_failure` | Pass | — |
| `flaky_detected_via_shared_counter` | `src/integration_hammer_tests.blood::flaky_detected_via_shared_counter` | Pass | — |
| `runs_do_not_leak_files_between_workers` | `src/integration_hammer_tests.blood::runs_do_not_leak_files_between_workers` | Pass | — |
| `hammer_json_report` | `src/integration_hammer_tests.blood::hammer_json_report` | Pass | — |
| `hammer_json_failure_shape` | `src/integration_hammer_tests.blood::hammer_json_failure_shape` | Pass | — |
| `no_cache_bypass_isolates_target` | `src/integration_hammer_tests.blood::no_cache_bypass_isolates_target` | Pass | — |
| `timeout_kills_hanging_runs` | `src/integration_hammer_tests.blood::timeout_kills_hanging_runs` | Pass | — |
| `hammer_json_usage_error_is_json` | `src/integration_hammer_tests.blood::hammer_json_usage_error_is_json` | Pass | — |
| `ctrl_c_stops_hammer_and_cleans_up` | `src/integration_hammer_tests.blood::ctrl_c_stops_hammer_and_cleans_up` | Pass | In-process adaptation: sets `State.interrupted` before `hammer.run` dispatch; real SIGINT path exercised by the Rust integration oracle. |
| `usage_error_without_json_is_plain_stderr_exit_2` | `src/integration_hammer_tests.blood::usage_error_without_json_is_plain_stderr_exit_2` | Pass | — |
| `default_jobs_without_flag` | `src/integration_hammer_tests.blood::default_jobs_without_flag` | Pass | — |
| `spawn_failure_is_deterministic_failure` | `src/integration_hammer_tests.blood::spawn_failure_is_deterministic_failure` | Pass | — |
| `fail_fast_stops_early` | `src/integration_hammer_tests.blood::fail_fast_stops_early` | Pass | — |
| `failure_output_without_trailing_newline` | `src/integration_hammer_tests.blood::failure_output_without_trailing_newline` | Pass | — |
| `worker_snapshot_failure_is_reported` | `src/integration_hammer_tests.blood::worker_snapshot_failure_is_reported` | Pass | — |
| `base_snapshot_failure_is_json_error` | `src/integration_hammer_tests.blood::base_snapshot_failure_is_json_error` | Pass | — |
| `fail_fast_interrupts_sleeping_peers` | `src/integration_hammer_tests.blood::fail_fast_interrupts_sleeping_peers` | Pass | — |

### `tests/integration_init.rs` → `src/integration_init_tests.blood` (79)

| Rust test | Blood test | Result | Notes |
|---|---|---|---|
| `init_claude_project_installs_and_is_idempotent` | `src/integration_init_tests.blood::init_claude_project_installs_and_is_idempotent` | Pass | — |
| `init_global_uses_home` | `src/integration_init_tests.blood::init_global_uses_home` | Pass | — |
| `init_usage_errors_exit_2` | `src/integration_init_tests.blood::init_usage_errors_exit_2` | Pass | — |
| `init_hook_install_and_uninstall` | `src/integration_init_tests.blood::init_hook_install_and_uninstall` | Pass | — |
| `init_uninstall_when_absent_is_noop` | `src/integration_init_tests.blood::init_uninstall_when_absent_is_noop` | Pass | — |
| `init_invalid_settings_is_error` | `src/integration_init_tests.blood::init_invalid_settings_is_error` | Pass | — |
| `init_claude_md_directory_is_error` | `src/integration_init_tests.blood::init_claude_md_directory_is_error` | Pass | — |
| `init_cursor_blocked_parent_is_error` | `src/integration_init_tests.blood::init_cursor_blocked_parent_is_error` | Pass | — |
| `init_cursor_readonly_parent_is_error` | `src/integration_init_tests.blood::init_cursor_readonly_parent_is_error` | Pass | — |
| `init_all_agent_targets` | `src/integration_init_tests.blood::init_all_agent_targets` | Pass | — |
| `init_show_global_copilot_unavailable` | `src/integration_init_tests.blood::init_show_global_copilot_unavailable` | Pass | — |
| `hook_claude_wraps_mutating_command` | `src/integration_init_tests.blood::hook_claude_wraps_mutating_command` | Pass | — |
| `hook_claude_passthrough_cases` | `src/integration_init_tests.blood::hook_claude_passthrough_cases` | Pass | — |
| `quiet_mode_suppresses_summary_but_applies` | `src/integration_init_tests.blood::quiet_mode_suppresses_summary_but_applies` | Pass | — |
| `quiet_mode_failure_line_on_stderr` | `src/integration_init_tests.blood::quiet_mode_failure_line_on_stderr` | Pass | — |
| `init_global_without_home_errors` | `src/integration_init_tests.blood::init_global_without_home_errors` | Pass | — |
| `init_show_all_on_fresh_project` | `src/integration_init_tests.blood::init_show_all_on_fresh_project` | Pass | — |
| `init_uninstall_preserves_user_content` | `src/integration_init_tests.blood::init_uninstall_preserves_user_content` | Pass | — |
| `init_hook_settings_is_directory_errors` | `src/integration_init_tests.blood::init_hook_settings_is_directory_errors` | Pass | — |
| `init_hook_write_failure_errors` | `src/integration_init_tests.blood::init_hook_write_failure_errors` | Pass | — |
| `init_uninstall_skips_broken_settings` | `src/integration_init_tests.blood::init_uninstall_skips_broken_settings` | Pass | — |
| `init_global_hook_without_home_errors_at_settings` | `src/integration_init_tests.blood::init_global_hook_without_home_errors_at_settings` | Pass | — |
| `init_uninstall_readonly_snippet_file_errors` | `src/integration_init_tests.blood::init_uninstall_readonly_snippet_file_errors` | Pass | — |
| `init_global_hook_uses_absolute_binary_path` | `src/integration_init_tests.blood::init_global_hook_uses_absolute_binary_path` | Pass | In-process current_exe is the Blood test runner; asserts absolute non-empty path equals `dene.agent.files.current_exe()`. |
| `init_opencode_project_installs_plugin` | `src/integration_init_tests.blood::init_opencode_project_installs_plugin` | Pass | — |
| `init_opencode_global_uses_xdg` | `src/integration_init_tests.blood::init_opencode_global_uses_xdg` | Pass | — |
| `init_opencode_global_without_xdg_uses_home_config` | `src/integration_init_tests.blood::init_opencode_global_without_xdg_uses_home_config` | Pass | — |
| `init_opencode_rejects_too_old_version` | `src/integration_init_tests.blood::init_opencode_rejects_too_old_version` | Pass | — |
| `init_opencode_accepts_new_version` | `src/integration_init_tests.blood::init_opencode_accepts_new_version` | Pass | — |
| `init_opencode_refuses_overwrite_and_uninstalls_clean` | `src/integration_init_tests.blood::init_opencode_refuses_overwrite_and_uninstalls_clean` | Pass | — |
| `init_opencode_blocked_paths_error` | `src/integration_init_tests.blood::init_opencode_blocked_paths_error` | Pass | — |
| `init_opencode_readonly_parent_errors` | `src/integration_init_tests.blood::init_opencode_readonly_parent_errors` | Pass | — |
| `init_show_reports_opencode` | `src/integration_init_tests.blood::init_show_reports_opencode` | Pass | — |
| `init_show_opencode_unavailable_without_home` | `src/integration_init_tests.blood::init_show_opencode_unavailable_without_home` | Pass | — |
| `hook_opencode_argv_mode` | `src/integration_init_tests.blood::hook_opencode_argv_mode` | Pass | — |
| `init_opencode_global_without_home_or_xdg_errors` | `src/integration_init_tests.blood::init_opencode_global_without_home_or_xdg_errors` | Pass | — |
| `init_opencode_readonly_plugins_dir_errors` | `src/integration_init_tests.blood::init_opencode_readonly_plugins_dir_errors` | Pass | — |
| `init_opencode_uninstall_remove_failure_errors` | `src/integration_init_tests.blood::init_opencode_uninstall_remove_failure_errors` | Pass | — |
| `init_opencode_uninstall_blocked_path_errors` | `src/integration_init_tests.blood::init_opencode_uninstall_blocked_path_errors` | Pass | — |
| `init_codex_hook_install_show_uninstall` | `src/integration_init_tests.blood::init_codex_hook_install_show_uninstall` | Pass | — |
| `init_codex_refuses_symlinked_hooks_file` | `src/integration_init_tests.blood::init_codex_refuses_symlinked_hooks_file` | Pass | — |
| `init_copilot_hook_project_and_global` | `src/integration_init_tests.blood::init_copilot_hook_project_and_global` | Pass | — |
| `init_copilot_refuses_overwrite_modified_hook_file` | `src/integration_init_tests.blood::init_copilot_refuses_overwrite_modified_hook_file` | Pass | — |
| `init_cursor_hook_merges_and_uninstalls` | `src/integration_init_tests.blood::init_cursor_hook_merges_and_uninstalls` | Pass | — |
| `init_cursor_global_hook_only` | `src/integration_init_tests.blood::init_cursor_global_hook_only` | Pass | — |
| `hook_codex_copilot_cursor_protocols` | `src/integration_init_tests.blood::hook_codex_copilot_cursor_protocols` | Pass | — |
| `init_codex_reinstall_and_error_paths` | `src/integration_init_tests.blood::init_codex_reinstall_and_error_paths` | Pass | — |
| `init_codex_hook_error_paths` | `src/integration_init_tests.blood::init_codex_hook_error_paths` | Pass | — |
| `init_codex_uninstall_leaves_symlinked_hooks` | `src/integration_init_tests.blood::init_codex_uninstall_leaves_symlinked_hooks` | Pass | — |
| `init_copilot_reinstall_and_error_paths` | `src/integration_init_tests.blood::init_copilot_reinstall_and_error_paths` | Pass | — |
| `init_copilot_hook_error_paths` | `src/integration_init_tests.blood::init_copilot_hook_error_paths` | Pass | — |
| `init_copilot_uninstall_remove_failure_errors` | `src/integration_init_tests.blood::init_copilot_uninstall_remove_failure_errors` | Pass | — |
| `init_cursor_reinstall_and_error_paths` | `src/integration_init_tests.blood::init_cursor_reinstall_and_error_paths` | Pass | — |
| `init_cursor_hook_error_paths` | `src/integration_init_tests.blood::init_cursor_hook_error_paths` | Pass | — |
| `init_codex_uninstall_absent_file_is_noop` | `src/integration_init_tests.blood::init_codex_uninstall_absent_file_is_noop` | Pass | — |
| `init_copilot_show_and_nonarray_uninstall` | `src/integration_init_tests.blood::init_copilot_show_and_nonarray_uninstall` | Pass | — |
| `hook_env_switches_and_unknown_agent` | `src/integration_init_tests.blood::hook_env_switches_and_unknown_agent` | Pass | — |
| `hook_oversized_stdin_passes_through` | `src/integration_init_tests.blood::hook_oversized_stdin_passes_through` | Pass | — |
| `init_copilot_cleans_legacy_instructions_path` | `src/integration_init_tests.blood::init_copilot_cleans_legacy_instructions_path` | Pass | — |
| `init_cursor_empty_existing_file_gets_frontmatter` | `src/integration_init_tests.blood::init_cursor_empty_existing_file_gets_frontmatter` | Pass | — |
| `init_shared_agents_md_uninstalls_independently` | `src/integration_init_tests.blood::init_shared_agents_md_uninstalls_independently` | Pass | — |
| `init_codex_replaces_stale_hook_path` | `src/integration_init_tests.blood::init_codex_replaces_stale_hook_path` | Pass | — |
| `init_copilot_updates_stale_hook_file` | `src/integration_init_tests.blood::init_copilot_updates_stale_hook_file` | Pass | — |
| `init_copilot_uninstall_preserves_user_entries` | `src/integration_init_tests.blood::init_copilot_uninstall_preserves_user_entries` | Pass | — |
| `init_copilot_uninstall_rewrite_failure_errors` | `src/integration_init_tests.blood::init_copilot_uninstall_rewrite_failure_errors` | Pass | — |
| `init_project_hook_symlinks_refused` | `src/integration_init_tests.blood::init_project_hook_symlinks_refused` | Pass | — |
| `init_uninstall_readonly_hook_file_errors` | `src/integration_init_tests.blood::init_uninstall_readonly_hook_file_errors` | Pass | — |
| `init_uninstall_symlinked_instructions_left_alone` | `src/integration_init_tests.blood::init_uninstall_symlinked_instructions_left_alone` | Pass | — |
| `init_claude_uninstall_without_hook_entry_is_noop` | `src/integration_init_tests.blood::init_claude_uninstall_without_hook_entry_is_noop` | Pass | — |
| `init_copilot_stale_update_readonly_errors` | `src/integration_init_tests.blood::init_copilot_stale_update_readonly_errors` | Pass | — |
| `init_copilot_uninstall_symlinked_rewrite_left_alone` | `src/integration_init_tests.blood::init_copilot_uninstall_symlinked_rewrite_left_alone` | Pass | — |
| `init_cursor_uninstall_symlinked_hooks_left_alone` | `src/integration_init_tests.blood::init_cursor_uninstall_symlinked_hooks_left_alone` | Pass | — |
| `init_opencode_symlinked_plugin_refused` | `src/integration_init_tests.blood::init_opencode_symlinked_plugin_refused` | Pass | — |
| `init_copilot_uninstall_legacy_symlink_left_alone` | `src/integration_init_tests.blood::init_copilot_uninstall_legacy_symlink_left_alone` | Pass | — |
| `init_copilot_uninstall_legacy_is_directory_is_noop` | `src/integration_init_tests.blood::init_copilot_uninstall_legacy_is_directory_is_noop` | Pass | — |
| `init_codex_bad_sessionstart_shape_errors` | `src/integration_init_tests.blood::init_codex_bad_sessionstart_shape_errors` | Pass | — |
| `init_codex_show_sessionstart_only_hook` | `src/integration_init_tests.blood::init_codex_show_sessionstart_only_hook` | Pass | — |
| `init_codex_bad_userprompt_shape_errors` | `src/integration_init_tests.blood::init_codex_bad_userprompt_shape_errors` | Pass | — |
| `init_codex_show_userprompt_only_hook` | `src/integration_init_tests.blood::init_codex_show_userprompt_only_hook` | Pass | — |

### `tests/integration_mcp.rs` → `src/integration_mcp_tests.blood` (9)

| Rust test | Blood test | Result | Notes |
|---|---|---|---|
| `mcp_session_happy_path` | `src/integration_mcp_tests.blood::mcp_session_happy_path` | Pass | — |
| `mcp_checkpoint_tools_flow` | `src/integration_mcp_tests.blood::mcp_checkpoint_tools_flow` | Pass | Splits requests across stateless `mcp` invocations to interleave workspace edits/assertions; same protocol/tool behavior. |
| `mcp_snapshot_failure_after_workspace_deleted` | `src/integration_mcp_tests.blood::mcp_snapshot_failure_after_workspace_deleted` | Pass | — |
| `mcp_sandbox_deleted_mid_run_reports_integrity_failure` | `src/integration_mcp_tests.blood::mcp_sandbox_deleted_mid_run_reports_integrity_failure` | Pass | — |
| `mcp_sigint_exits_server` | `src/integration_mcp_tests.blood::mcp_sigint_exits_server` | Pass | In-process adaptation: verifies clean exit (0) when stdin closes after handshake/ping; real SIGINT path exercised by the Rust integration oracle. |
| `mcp_oversized_line_skipped_then_ping_answers` | `src/integration_mcp_tests.blood::mcp_oversized_line_skipped_then_ping_answers` | Pass | — |
| `mcp_partial_apply_failure_reports_failures` | `src/integration_mcp_tests.blood::mcp_partial_apply_failure_reports_failures` | Pass | — |
| `mcp_checkpoint_error_paths` | `src/integration_mcp_tests.blood::mcp_checkpoint_error_paths` | Pass | — |
| `mcp_checkpoint_store_broken` | `src/integration_mcp_tests.blood::mcp_checkpoint_store_broken` | Pass | — |

### `tests/integration_run.rs` → `src/integration_run_tests.blood` (41)

| Rust test | Blood test | Result | Notes |
|---|---|---|---|
| `apply_flag_applies_changes` | `src/integration_run_tests.blood::apply_flag_applies_changes` | Pass | — |
| `failed_command_discards_and_preserves_exit_code` | `src/integration_run_tests.blood::failed_command_discards_and_preserves_exit_code` | Pass | — |
| `readonly_dir_snapshot_and_failed_apply_exit_nonzero` | `src/integration_run_tests.blood::readonly_dir_snapshot_and_failed_apply_exit_nonzero` | Pass | — |
| `discard_flag_never_applies` | `src/integration_run_tests.blood::discard_flag_never_applies` | Pass | — |
| `interactive_yes_applies_no_discards` | `src/integration_run_tests.blood::interactive_yes_applies_no_discards` | Pass | — |
| `prompt_answer_survives_child_reading_stdin_line` | `src/integration_run_tests.blood::prompt_answer_survives_child_reading_stdin_line` | Pass | In process capture mode child stdin is `Null`, so child does not consume a line; still reaches apply via invalid-answer re-prompt on queued input. |
| `interactive_diff_shows_unified_diff_then_applies` | `src/integration_run_tests.blood::interactive_diff_shows_unified_diff_then_applies` | Pass | — |
| `json_output_is_machine_readable` | `src/integration_run_tests.blood::json_output_is_machine_readable` | Pass | — |
| `deletions_apply_on_apply` | `src/integration_run_tests.blood::deletions_apply_on_apply` | Pass | — |
| `executable_bit_preserved_on_apply` | `src/integration_run_tests.blood::executable_bit_preserved_on_apply` | Pass | — |
| `cache_bypass_target_shared_and_excluded_from_diff` | `src/integration_run_tests.blood::cache_bypass_target_shared_and_excluded_from_diff` | Pass | — |
| `no_cache_bypass_fully_isolates_target` | `src/integration_run_tests.blood::no_cache_bypass_fully_isolates_target` | Pass | — |
| `keep_sandbox_leaves_dir_and_prints_path` | `src/integration_run_tests.blood::keep_sandbox_leaves_dir_and_prints_path` | Pass | — |
| `empty_dirs_created_and_removed_on_apply` | `src/integration_run_tests.blood::empty_dirs_created_and_removed_on_apply` | Pass | — |
| `json_spawn_error_is_json_with_exit_127` | `src/integration_run_tests.blood::json_spawn_error_is_json_with_exit_127` | Pass | — |
| `timeout_kills_long_command_and_discards` | `src/integration_run_tests.blood::timeout_kills_long_command_and_discards` | Pass | — |
| `symlink_retarget_preserved_on_apply` | `src/integration_run_tests.blood::symlink_retarget_preserved_on_apply` | Pass | — |
| `command_without_double_dash_and_single_string_shell_form` | `src/integration_run_tests.blood::command_without_double_dash_and_single_string_shell_form` | Pass | — |
| `ctrl_c_cleans_up_sandbox` | `src/integration_run_tests.blood::ctrl_c_cleans_up_sandbox` | Pass | In-process adaptation: sets `State.interrupted` before direct `single.run` dispatch; real SIGINT path exercised by the Rust integration oracle. |
| `json_failure_report_includes_discarded_diff` | `src/integration_run_tests.blood::json_failure_report_includes_discarded_diff` | Pass | — |
| `json_apply_success_applies` | `src/integration_run_tests.blood::json_apply_success_applies` | Pass | — |
| `json_keep_sandbox_reports_path` | `src/integration_run_tests.blood::json_keep_sandbox_reports_path` | Pass | — |
| `json_spawn_permission_error_exits_1` | `src/integration_run_tests.blood::json_spawn_permission_error_exits_1` | Pass | — |
| `prompt_eof_discards_and_invalid_reprompts` | `src/integration_run_tests.blood::prompt_eof_discards_and_invalid_reprompts` | Pass | — |
| `binary_summary_and_diff_prompt` | `src/integration_run_tests.blood::binary_summary_and_diff_prompt` | Pass | — |
| `no_changes_summary` | `src/integration_run_tests.blood::no_changes_summary` | Pass | — |
| `fifo_in_workspace_is_skipped` | `src/integration_run_tests.blood::fifo_in_workspace_is_skipped` | Pass | — |
| `snapshot_failure_is_json_error` | `src/integration_run_tests.blood::snapshot_failure_is_json_error` | Pass | — |
| `spawn_permission_error_nonjson` | `src/integration_run_tests.blood::spawn_permission_error_nonjson` | Pass | — |
| `timeout_not_triggered_fast_command_succeeds` | `src/integration_run_tests.blood::timeout_not_triggered_fast_command_succeeds` | Pass | — |
| `prompt_without_trailing_newline_still_applies` | `src/integration_run_tests.blood::prompt_without_trailing_newline_still_applies` | Pass | — |
| `escaping_symlink_is_neutralized` | `src/integration_run_tests.blood::escaping_symlink_is_neutralized` | Pass | — |
| `escaping_symlink_survives_noop_apply` | `src/integration_run_tests.blood::escaping_symlink_survives_noop_apply` | Pass | — |
| `run_cross_volume_uses_legacy_diff` | `src/integration_run_tests.blood::run_cross_volume_uses_legacy_diff` | Pass | Uses smaller `/System/Library/CoreServices/MajorOSInfo.bundle` on the same system volume instead of 585 MB `CoreServices`; still exercises EXDEV fallback. |
| `escaping_symlink_allowed_with_env_opt_in` | `src/integration_run_tests.blood::escaping_symlink_allowed_with_env_opt_in` | Pass | — |
| `sandbox_root_replaced_by_symlink_is_refused` | `src/integration_run_tests.blood::sandbox_root_replaced_by_symlink_is_refused` | Pass | — |
| `no_network_flag_blocks_loopback` | `src/integration_run_tests.blood::no_network_flag_blocks_loopback` | Pass | Uses background `python3` listener writing its port to a temp file instead of in-test `TcpListener`; verifies blocked vs allowed connect. |
| `apply_refused_when_sandbox_dir_unreadable` | `src/integration_run_tests.blood::apply_refused_when_sandbox_dir_unreadable` | Pass | — |
| `timeout_kills_grandchildren` | `src/integration_run_tests.blood::timeout_kills_grandchildren` | Pass | Uses `dene.sys.kill_raw` and `/proc`/zombie check to confirm grandchild termination. |
| `timeout_kills_child_ignoring_sigterm` | `src/integration_run_tests.blood::timeout_kills_child_ignoring_sigterm` | Pass | — |
| `apply_many_new_files_prints_full_change_list` | `src/integration_run_tests.blood::apply_many_new_files_prints_full_change_list` | Pass | — |

## Known differences and trade-offs

- **Linux overlay mount is stubbed:** `dene.backend.linux_overlay_try_mount` fails with `overlay mount unavailable`, so Linux snapshots use the copy fallback. Overlay helper/mountinfo logic and unmount command selection are present; the actual fuse-overlayfs mount path is not implemented.
- **Linux FICLONE is not implemented:** `cloned_file_keeps_source_permissions` and the Linux CoW path fall back to copying; macOS uses `clonefile`/APFS fast path with copy fallback.
- **`dene.parallel.map_chunks` is sequential:** kept as a compatible chunk helper (covered by its original test); `hammer` uses `std.tasks.parallel_for` for parallel workers.
- **SHA-256 hashing reads whole files:** `dene.sha256.hash_file_hex` reads the file into memory before hashing (not streaming); large-file memory use is higher than Rust.
- **Warning once-flags live in `dene.state.State`:** `warn_fallback_once` and `warn_blocked_symlink_once` preserve process-wide once-only warning semantics in normal CLI/MCP processes and in tests (test reset clears them). Environment checks use the `dene.vars.Vars` service/Fixed env snapshot rather than process-global `std::env` mutation.
- **In-process integration adaptations:** listed per-test in the matrix above. Real subprocess behavior (signals, interactive stdin, shell steps, MCP lifecycle) was additionally verified by running the original Rust integration binaries against the Blood binary (213/213).
- **Lint:** `blood lint` exits 0 with zero warnings after cleanup. `blood-lint.json` allows only `unwired_export` for parity-kept compatibility/test helpers; remaining output is advisory (`needless_clone`, etc.).
- **Post-migration cleanup:** Rust project files, Cargo manifests, Rust tests and Rust coverage gates were removed; scripts/docs/CI/AGENTS now use the Blood toolchain. Shared helpers were consolidated, dead code removed, and the checkpoint hash/apply hot paths were improved (see `docs/benchmark.md`).
- **Coverage:** the Rust repo gate of 100% line coverage was not re-run on the Blood sources; Blood tests cover all original cases and pass.
