# Smart Cache Heat Lifecycle — Phase 1 (Heat Gating) Report

**Branch:** `agy/004-gc-heat1`  
**Worktree:** `.worktrees/agy-004-gc-heat1`  
**Plan:** `docs/superpowers/plans/2026-12-03-cache-heat-phase1-plan.md`  
**Spec:** `docs/superpowers/specs/2026-12-02-smart-cache-heat-lifecycle-design.md` (§1a binding)  
**Scope:** Phase 1 Heat Gating only (no relocation/offload, no retirement, no emergency mode, no Linux/macOS mount changes, no `RelocationStatus::Retired`, no version bump).

---

## 1. Summary of Changes

### T1 — Pure heat types in `greenc-core` (`ee62547`)
- Added `crates/greenc-core/src/cache_heat.rs` and re-exported it from `crates/greenc-core/src/lib.rs`:
  - Constants: `DEFAULT_HOT_CACHE_MAX_DAYS = 7`, `DEFAULT_COLD_CACHE_MIN_DAYS = 30`, `WARM_CACHE_OFFLOAD_MIN_BYTES = 20 * 1024 * 1024`, `EMERGENCY_PRIMARY_DRIVE_RATIO = 0.90`.
  - Enums: `CacheHeat { Hot, Warm, Cold }` and `CacheCleanAgeMode { ColdOnly, IncludeWarm, EmergencyAll }` (serde `snake_case`, `Default = ColdOnly`; `EmergencyAll` declared for Phase 3 and unused in Phase 1).
  - Struct `CacheHeatPolicy { hot_max_days, cold_min_days }` with `Default`, `new()` clamping `1 <= hot_max_days < cold_min_days <= 365`, and `classify_age(Duration)`.
  - Lifted `effective_last_used` (plus pure `effective_last_used_from_times`) into `greenc-core::cache_heat` and kept `greenc_vault::cache_units::effective_last_used` as a backward-compatible `pub use` re-export.
- Added 7 boundary, clamping, and `effective_last_used` tests in `crates/greenc-core/tests/cache_heat_test.rs`.

### T2 — `measure_cache_dir_heat` in `greenc-vault` (`b2ab91a`)
- Added `crates/greenc-vault/src/cache_heat.rs` and re-exported `DirHeat`, `measure_cache_dir_heat`, `measure_cache_dir_heat_with_limits`, `DEFAULT_CACHE_HEAT_MAX_DEPTH` (`8`), and `DEFAULT_CACHE_HEAT_MAX_ENTRIES` (`20_000`) from `crates/greenc-vault/src/lib.rs`.
- Bounded iterative walk (max depth 8, max 20 000 entries), cancel-aware via `TaskControl`, never follows symlinks or NTFS reparse points (`symlink_metadata` + `NativeReparsePointApi::is_reparse_point`).
- Consults `effective_last_used` only when `greenc_platform::detect_atime_reliability(dir).is_reliable()`, falling back to `mtime` otherwise.
- Conservative defaults: symlinked/junctioned root returns `is_link = true, heat = Hot` without traversal; empty, unreadable, cancelled, or truncated walks return `CacheHeat::Hot`.
- Added 10 integration tests in `crates/greenc-vault/tests/cache_heat_test.rs`.

### T3 — Mode-aware scanning in `PresetProfiles` (`75aa9b0`)
- Added `scan_profile_candidates_with_mode`, `scan_profile_candidates_with_probe_and_mode`, `scan_profile_units_with_mode`, and `scan_profile_dirs_as_units_with_mode` to `PresetProfiles`.
- Kept all existing function signatures delegating to `CacheCleanAgeMode::ColdOnly` (so `guard.rs` and `BackgroundGuardian` enforce 30-day Cold gating automatically).
- Applied whole-directory heat gating in `scan_profile_dirs_as_units_with_mode` for `browser_cache` and `chat_media`: skips protected browser paths (`is_protected_browser_user_data_path`) and symlinked/reparse roots (`dir_heat.is_link`), allows `Cold` under `ColdOnly`, and `Cold | Warm` under `IncludeWarm`.
- Updated `package_managers` atomic sub-unit thresholds: `DEFAULT_DEV_CACHE_MIN_AGE_SECS = 30 * 86_400`, added `WARM_DEV_CACHE_MIN_AGE_SECS = 7 * 86_400`, added reparse-point root skip in `scan_dev_cache_root_with_atime_reliability`, and updated the Vietnamese profile description to `≥ 30 ngày`.
- Updated Zalo cache scanning inside `chat_media` (`PresetProfiles::scan_profile_units_with_mode`) to pass `30d` under `ColdOnly` and `7d` under `IncludeWarm`, while leaving `ZALO_CACHE_MIN_AGE_SECS = 300`, `zalo_cleanup.rs` defaults, and manual Zalo commands untouched.
- Added 7 integration tests in `crates/greenc-vault/tests/heat_gating_test.rs` and updated existing test fixtures that previously assumed 7-day / 1-hour defaults (`cache_units_test.rs`, `gc_guard2_regression_test.rs`, `gc_guard3_security_test.rs`, `guard_and_suggest_test.rs`, `unit_tests.rs`).

### T4 — Callers, i18n, UI, and Canary `atime` Preservation (`fcae3d3`)
- **`greenc-cli/src/lib.rs`**:
  - Added `--include-warm` (default off) to `analyze` and `clean`, passing `ColdOnly`/`IncludeWarm` to `scan_profile_candidates_with_mode`.
  - Added `cache_heat` array (`{ profile_id, path, heat, total_bytes, idle_days }`) to `analyze --json` for all existing non-link, non-protected `browser_cache` and `chat_media` roots; left all existing JSON fields unchanged.
  - Added 2 CLI integration tests in `crates/greenc-cli/tests/cli_heat_test.rs` (including an end-to-end Linux fake-HOME test verifying Hot/Warm/Cold roots, `cache_heat` JSON, `--include-warm`, and protected Chrome `Cookies`).
- **`greenc-platform` & `greenc-vault/src/canary.rs`** (bug caught by T4 TDD):
  - Added `read_bytes_noatime` (`O_NOATIME` on Linux, `accessed`-time restore on Windows) next to `read_to_string_noatime` and used it in `CanaryVerifier::run_sandbox_probe`. Previously, reading a Cold cache file during `analyze` or `scan_cleanup_candidates` bumped its `atime` to `now` under Linux `relatime`, causing the cache directory to turn `Hot` before `cache_heat` reporting or subsequent cleanup execution.
- **`greenc-app/src/commands/cleanup.rs`**:
  - Added `include_warm: Option<bool>` (default `false` → `ColdOnly`) to both `scan_cleanup_candidates` and `execute_cleanup` so the re-scan inside `execute_cleanup` uses the exact same `CacheCleanAgeMode` as the confirmed scan.
- **`greenc-app/src/commands/autopilot.rs`**:
  - Tier 2 uses `ColdOnly` (`≥ 30 ngày`) by default and `IncludeWarm` (`≥ 7 ngày`) only for `SweepMode::MaxSpace` (including Tier 2's Zalo cache `cache_min_age`); Tier 1 is unchanged.
  - Localized the Tier 2 action detail via `state_inner.catalog.tr(...)` (`"Tầng 2 · Xóa cache nguội (≥ 30 ngày)"` / `"Tier 2 · Clean cold caches (≥ 30 days)"`, plus the `MaxSpace` warm+cold variant).
- **`ui/src/pages/CleanupPage.svelte`, `ui/src/lib/api.ts`, `ui/src/lib/scans.ts`, and `crates/greenc-i18n/locales/*`**:
  - Added the `"Bao gồm cache ấm (7–30 ngày)"` (`"Include warm caches (7–30 days)"`) toggle (default off) and cold-default hint to `CleanupPage.svelte`, wired `includeWarm` into `cleanupKey`, `scanCleanupCandidates`, and `executeCleanup`.
  - Added the 4 new translation keys across `messages.json` and all 50 locale JSON files (`greenc-i18n` 100% parity + UI key coverage tests pass).

### T5 — Formatting & Clippy Fixes (`9ee2106`)
- Ran `fmt --all` / `fmt --all --check` and fixed 4 `clippy::cloned_ref_to_slice_refs` lints in `crates/greenc-vault/tests/heat_gating_test.rs`.

---

## 2. Verification & Test Counts

### Formatting & Clippy
- `gc-cargo.sh fmt --all --check`: **PASS** (exit 0)
- `gc-cargo.sh clippy -p greenc-cli -p greenc-core -p greenc-scanner -p greenc-vault -p greenc-relocate -p greenc-platform -p greenc-storage -p greenc-i18n --all-targets -- -D warnings`: **PASS** (exit 0, 0 warnings)

### Unit & Integration Tests (`gc-cargo.sh test` across all 8 non-GTK crates)

| Crate | Passed | Failed | Ignored | Notes |
|---|---:|---:|---:|---|
| `greenc-cli` | 14 | 0 | 0 | Includes 2 new tests in `cli_heat_test.rs` |
| `greenc-core` | 28 | 0 | 0 | Includes 7 new tests in `cache_heat_test.rs` |
| `greenc-i18n` | 12 | 0 | 0 | 50-locale parity + UI key coverage green |
| `greenc-platform` | 29 | 0 | 0 | All platform tests green |
| `greenc-relocate` | 94 | 0 | 0 | Untouched behavior, all tests green |
| `greenc-scanner` | 37 | 0 | 0 | Includes Zalo & browser-profile radar guards |
| `greenc-storage` | 18 | 0 | 0 | All DB & migration tests green |
| `greenc-vault` | 77 | 0 | 0 | Includes 10 new `cache_heat_test.rs` + 7 new `heat_gating_test.rs` |
| **Total** | **309** | **0** | **0** | **26 new tests added in Phase 1** |

---

## 3. Real `greenc-cli` Outputs (Linux Fake HOME via `gc-cargo.sh`)

### `gc-cargo.sh run -q -p greenc-cli -- analyze --json`
```json
{
  "_human": "Found 0 safe cleanup proposals",
  "cache_heat": [],
  "proposals": []
}
```

### `gc-cargo.sh run -q -p greenc-cli -- analyze --include-warm --json`
```json
{
  "_human": "Found 0 safe cleanup proposals",
  "cache_heat": [],
  "proposals": []
}
```

### `gc-cargo.sh run -q -p greenc-cli -- clean --dry-run --json`
```json
{
  "_human": "Dry-run: 0 files (0 bytes) eligible",
  "archive_id": null,
  "cleaned_files": 0,
  "dry_run": true,
  "quarantine_status": null,
  "reclaimed_bytes": 0
}
```

### `gc-cargo.sh run -q -p greenc-cli -- clean --dry-run --include-warm --json`
```json
{
  "_human": "Dry-run: 0 files (0 bytes) eligible",
  "archive_id": null,
  "cleaned_files": 0,
  "dry_run": true,
  "quarantine_status": null,
  "reclaimed_bytes": 0
}
```

> Note: The sandboxed fake HOME used by `gc-cargo.sh` contains no populated browser/chat cache trees, hence empty `cache_heat`/`proposals`. End-to-end populated Hot (2d) / Warm (15d & 12d) / Cold (45d) / protected Chrome `Cookies` (60d) CLI execution is additionally verified by `crates/greenc-cli/tests/cli_heat_test.rs` (`cli_analyze_and_clean_dry_run_respect_heat_gating_and_emit_cache_heat`, passing).

---

## 4. Safety Invariants Verified

- `is_protected_browser_user_data_path` enforced across `PresetProfiles`, `SafeCleaner`, `greenc-cli analyze` (`cache_heat`), and `greenc-cli clean`; verified by `browser_profile_and_cookie_paths_remain_strictly_protected`, `browser_profile_scanner_never_collects_chrome_user_profiles_or_cookies`, `safe_cleaner_refuses_to_delete_chrome_user_profiles_and_cookies`, and `cli_analyze_and_clean_dry_run_respect_heat_gating_and_emit_cache_heat`.
- Symlinked/junctioned cache roots skipped (`dir_heat.is_link`) without traversal in `measure_cache_dir_heat`, `PresetProfiles`, `scan_dev_cache_root_with_atime_reliability`, and `greenc-cli analyze`.
- Empty, nonexistent, unreadable, cancelled, and truncated walks default conservatively to `CacheHeat::Hot`.
- Manual `greenc zalo clean` and `ZaloCard` keep `ZALO_CACHE_MIN_AGE_SECS = 300`; non-cache profiles (`windows_temp`, `crash_dumps`, `app_logs`, `old_versions`) retain their original ages.

---

## 5. Known Gaps & Tooling Notes

- **`greenc-app` not compiled locally:** Missing GTK / `pkg-config` system libraries on this Linux host (expected per plan). All edits in `crates/greenc-app/src/commands/cleanup.rs` and `crates/greenc-app/src/commands/autopilot.rs` were cross-checked line-by-line against `greenc-core`, `greenc-vault`, `greenc-storage`, `greenc-i18n`, and `AppState` signatures; CI will verify compilation.
- **`cd ui && npm run check` could not execute:** Exited 127 (`sh: 1: svelte-check: not found`) because `ui/node_modules/` is gitignored and absent in this git worktree. Per policy, no workaround (`npm install` / symlinking) was attempted.
- **OCR (`ocr doctor` / `ocr review`):**
  - `ocr doctor` exited 1: `OCR is not initialized in this directory. Run: ocr init` (`.ocr/` not present in worktree).
  - `ocr review` exited 1: `Running a fresh review from the CLI is not yet supported — start one from your AI CLI's /ocr-review slash command or from the dashboard.`
- **Graphify (`graphify query`):** Exited 1 with `error: graph file not found: /home/duong/projects/greenc/.worktrees/agy-004-gc-heat1/graphify-out/graph.json` because `graphify-out/` is not present in the worktree (and is not in `.gitignore`, so `graphify update .` was not run to avoid leaving untracked graph artifacts).

---

## 6. Commits & Files Changed

### Commits on `agy/004-gc-heat1` (above `15df1e3`)
- `ee62547` — `feat(core): add cache_heat types, policy classifier, and lift effective_last_used`
- `b2ab91a` — `feat(vault): implement bounded measure_cache_dir_heat with symlink/truncation guards`
- `75aa9b0` — `feat(vault): add mode-aware heat gating to PresetProfiles and 30d Cold default`
- `fcae3d3` — `feat(callers): wire include-warm opt-in across CLI, app commands, CleanupPage, and preserve atime in canary probes`
- `9ee2106` — `chore(heat1): apply rustfmt and fix clippy cloned_ref_to_slice_refs lints`
- *(final commit)* — `docs(reports): add Phase 1 cache heat gating report (gc-heat1)`

### Exact Files Added / Modified
- `A` `crates/greenc-core/src/cache_heat.rs`
- `M` `crates/greenc-core/src/lib.rs`
- `A` `crates/greenc-core/tests/cache_heat_test.rs`
- `M` `crates/greenc-platform/src/lib.rs`
- `M` `crates/greenc-platform/src/unix/handle.rs`
- `M` `crates/greenc-platform/src/win32/handle.rs`
- `A` `crates/greenc-vault/src/cache_heat.rs`
- `M` `crates/greenc-vault/src/cache_units.rs`
- `M` `crates/greenc-vault/src/canary.rs`
- `M` `crates/greenc-vault/src/lib.rs`
- `M` `crates/greenc-vault/src/profiles.rs`
- `A` `crates/greenc-vault/tests/cache_heat_test.rs`
- `M` `crates/greenc-vault/tests/cache_units_test.rs`
- `M` `crates/greenc-vault/tests/gc_guard2_regression_test.rs`
- `M` `crates/greenc-vault/tests/gc_guard3_security_test.rs`
- `M` `crates/greenc-vault/tests/guard_and_suggest_test.rs`
- `A` `crates/greenc-vault/tests/heat_gating_test.rs`
- `M` `crates/greenc-vault/tests/unit_tests.rs`
- `M` `crates/greenc-cli/src/lib.rs`
- `A` `crates/greenc-cli/tests/cli_heat_test.rs`
- `M` `crates/greenc-app/src/commands/autopilot.rs`
- `M` `crates/greenc-app/src/commands/cleanup.rs`
- `M` `crates/greenc-i18n/locales/messages.json` and all 50 locale files (`ar.json`, `az.json`, `bg.json`, `bn.json`, `cs.json`, `da.json`, `de.json`, `el.json`, `en.json`, `es.json`, `fa.json`, `fi.json`, `fil.json`, `fr.json`, `gu.json`, `he.json`, `hi.json`, `hr.json`, `hu.json`, `id.json`, `it.json`, `ja.json`, `km.json`, `ko.json`, `lo.json`, `mr.json`, `ms.json`, `my.json`, `nb.json`, `ne.json`, `nl.json`, `pa.json`, `pl.json`, `pt_BR.json`, `pt_PT.json`, `ro.json`, `ru.json`, `sk.json`, `sr.json`, `sv.json`, `sw.json`, `ta.json`, `te.json`, `th.json`, `tr.json`, `uk.json`, `ur.json`, `vi.json`, `zh_CN.json`, `zh_TW.json`)
- `M` `ui/src/lib/api.ts`
- `M` `ui/src/lib/scans.ts`
- `M` `ui/src/pages/CleanupPage.svelte`
- `A` `docs/reports/gc-heat1.md`
