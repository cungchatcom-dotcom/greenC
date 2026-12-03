# Smart Cache Heat Lifecycle — Phase 1 (Heat Gating) Implementation Plan

**Spec:** `docs/superpowers/specs/2026-12-02-smart-cache-heat-lifecycle-design.md` (read §1a first — it overrides the rest).
**Goal:** Stop automatic cleanup from deleting caches younger than 30 days; let the user opt in to Warm (7–30d) cleanup. No relocation, no retirement, no emergency mode in this phase.
**Branch/worktree:** `agy/004-gc-heat1` at `.worktrees/agy-004-gc-heat1` (from local `main` @ the commit that contains this plan).
**Tooling rules:** always `~/.local/state/agy-loop/gc-cargo.sh` instead of `cargo`; one build/test command at a time; every shell command simple (no `{a,b}` brace expansion). `greenc-app` does NOT compile on this machine (no GTK/pkg-config) — edit it with extra care and rely on CI; run `cargo check` on every other crate. Run `graphify query "<question>"` before grepping. Test-first (red → green) for every task.

## Behavior contract

| Mode (`CacheCleanAgeMode`) | Who uses it | browser_cache / chat_media root dir | package_managers units | Zalo cache (via `chat_media`) |
|---|---|---|---|---|
| `ColdOnly` (default) | `guard run`, `BackgroundGuardian`, `make_green_now` Goal mode, CLI `clean`/`analyze` default, CleanupPage default | scan only if root heat == Cold (newest file idle ≥ 30d) | idle ≥ 30d | 30d |
| `IncludeWarm` | CleanupPage toggle, CLI `--include-warm`, `make_green_now` `MaxSpace` | scan if heat is Cold or Warm (≥ 7d) | idle ≥ 7d | 7d |
| `EmergencyAll` | **declared but unused in Phase 1** (Phase 3) | n/a | n/a | n/a |

Invariants (add a test for each): browser profiles/cookies still protected; a root that is itself a symlink/junction is skipped; empty/unreadable/truncated-walk roots are Hot; manual `greenc zalo clean` and the ZaloCard keep `ZALO_CACHE_MIN_AGE_SECS = 300`; `windows_temp`, `crash_dumps`, `app_logs`, `old_versions` ages are unchanged.

## Tasks

### T1 — Pure types in `greenc-core`
- New `crates/greenc-core/src/cache_heat.rs`, `pub use` from `lib.rs`: `DEFAULT_HOT_CACHE_MAX_DAYS=7`, `DEFAULT_COLD_CACHE_MIN_DAYS=30`, `WARM_CACHE_OFFLOAD_MIN_BYTES=20*1024*1024` (declared now, used in Phase 2), `EMERGENCY_PRIMARY_DRIVE_RATIO=0.90` (Phase 3), `enum CacheHeat{Hot,Warm,Cold}`, `enum CacheCleanAgeMode{ColdOnly,IncludeWarm,EmergencyAll}` (serde snake_case, `Default = ColdOnly`), `struct CacheHeatPolicy{hot_max_days,cold_min_days}` with `Default`, `new()` clamping `1 <= hot < cold <= 365`, `classify_age(Duration)`.
- Lift `effective_last_used` from `greenc-vault/src/cache_units.rs` into `greenc-core::cache_heat`; keep `greenc_vault::cache_units::effective_last_used` as a re-export so no caller breaks.
- Tests (`crates/greenc-core/tests/cache_heat_test.rs`): boundaries 0d, 6d23h→Hot; 7d, 15d, 29d23h→Warm; 30d, 90d→Cold; clamping (hot=0, hot>=cold, cold>365); `effective_last_used` atime>mtime, atime in the future (> now+300s) ignored, atime unavailable.

### T2 — `measure_cache_dir_heat` in `greenc-vault`
- New `crates/greenc-vault/src/cache_heat.rs` (re-exported in `lib.rs`): `pub struct DirHeat{heat,total_bytes,file_count,newest_last_used:Option<SystemTime>,truncated:bool}` and `pub fn measure_cache_dir_heat(dir,&CacheHeatPolicy,now,&TaskControl)->DirHeat`.
- Bounded iterative walk: max depth 8, max 20 000 entries, NEVER follow symlinks/reparse points, cancel-aware. Uses `effective_last_used`; atime is trusted only when `greenc_platform::detect_atime_reliability(dir)` is reliable, else mtime.
- Conservative: empty, unreadable, cancelled, or `truncated` ⇒ `Hot`. If `dir` itself is a symlink/reparse point ⇒ return a result flagged so callers skip it (add `is_link: bool`).
- Tests (`crates/greenc-vault/tests/cache_heat_test.rs`, tempdirs with `filetime` or `File::set_modified`): old tree → Cold; one fresh file among old ones → Hot; 10-day-old → Warm; empty dir → Hot; symlinked root → `is_link`; truncation → Hot.

### T3 — Mode-aware scanning in `PresetProfiles`
- Add `scan_profile_candidates_with_mode`, `scan_profile_units_with_mode` (and a `..._dirs_as_units_with_mode` for tempdir tests). Existing functions keep their signatures and delegate with `CacheCleanAgeMode::ColdOnly` (so `guard.rs` and `guardian.rs` become 30-day automatically).
- In the per-root loop of `scan_profile_dirs_as_units` for `browser_cache` and `chat_media`: skip links; `measure_cache_dir_heat`; apply the table above. File-level `min_file_age_seconds` stays (dir gate is the new rule).
- `package_managers`: pass 30d (`ColdOnly`) or 7d (`IncludeWarm`) as `min_age` to `scan_dev_cache_root`; set `DEFAULT_DEV_CACHE_MIN_AGE_SECS` to `30*86_400` and add `WARM_DEV_CACHE_MIN_AGE_SECS = 7*86_400`; update the profile description text ("≥ 30 ngày").
- Zalo scan inside `chat_media` (profiles.rs ~L554): 30d under `ColdOnly`, 7d under `IncludeWarm`. Do not touch `zalo_cleanup.rs` defaults or the CLI/Tauri manual Zalo paths.
- Fix any existing tests that assumed 300s/60s/7d ages; add new tests in `crates/greenc-vault/tests/heat_gating_test.rs`: Hot and Warm roots yield no units under `ColdOnly`; Warm root yields units under `IncludeWarm`; Cold root yields units in both; symlinked root skipped; browser profile paths still refused; package_managers 20-day unit skipped under `ColdOnly` but cleaned under `IncludeWarm`.

### T4 — Callers
- `greenc-app/src/commands/cleanup.rs`: `scan_cleanup_candidates(profile_ids, include_warm: Option<bool>, state)` (default false) and thread the SAME mode into the re-scan inside the clean command (line ~296) so confirmed candidates do not vanish; update the Tauri invoke handler registration only if its signature changes.
- `greenc-app/src/commands/autopilot.rs`: Tier 2 uses `ColdOnly`, except `SweepMode::MaxSpace` → `IncludeWarm`. Tier 1 unchanged. Update the action detail text: `"Tầng 2 · Xóa cache nguội (≥ 30 ngày)"` (vi) and its English equivalent via the existing i18n mechanism.
- `greenc-cli/src/lib.rs`: `clean` and `analyze` get `--include-warm` (flag, default off), mode passed to the `_with_mode` scanners. `analyze --json` gains an optional `cache_heat` array: `{profile_id, path, heat, total_bytes, idle_days}` for every browser_cache/chat_media root (so the owner can judge heat on the real laptop). No other JSON fields change.
- `ui/src/pages/CleanupPage.svelte`: a toggle "Bao gồm cache ấm (7–30 ngày)" (EN: "Include warm caches (7–30 days)"), default off, passed as `includeWarm` to `scan_cleanup_candidates` and kept for the clean call; one-line hint under the browser/chat groups when warm caches were excluded is optional. Add both language strings wherever the UI keeps i18n. Run `npm run check` in `ui/` (node_modules exist).
- Guard/CLI/other code paths that call the legacy functions need no change (they default to `ColdOnly`).

### T5 — Verification (run in this order, one at a time)
1. `gc-cargo.sh fmt --all` then `fmt --all --check`.
2. `gc-cargo.sh clippy -p greenc-cli -p greenc-core -p greenc-scanner -p greenc-vault -p greenc-relocate -p greenc-platform -p greenc-storage -p greenc-i18n --all-targets -- -D warnings`.
3. `gc-cargo.sh test` for the same crates; all green.
4. `cd ui && npm run check`.
5. Manual CLI check on this Linux box with the fake HOME: build `greenc-cli`, run `analyze --json` and `clean --dry-run` with and without `--include-warm`; paste the outputs in the report.
6. `ocr doctor`; if `ocr review` cannot run, say so in the report.

### T6 — Report and commits
- Commit per task on the branch (conventional commit messages, e.g. `feat(vault): ...`).
- Write `docs/reports/gc-heat1.md` (create the folder): what changed, test counts, CLI outputs, known gaps (greenc-app not compiled locally), and the exact files changed. Commit it as the LAST commit; working tree must be clean.
- Do NOT push, do NOT bump versions, do NOT touch Phase 2/3 items.

## Out of scope (do not build)
Warm offload/relocation, retirement, emergency mode, Linux/macOS mount support, `RelocationStatus::Retired`, any change to `greenc-relocate` behavior.
