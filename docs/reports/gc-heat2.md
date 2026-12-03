# Smart Cache Heat Lifecycle — Phase 2 (Warm Offload, Windows) Report

**Branch:** `agy/004-gc-heat2`  
**Worktree:** `.worktrees/agy-004-gc-heat2`  
**Plan:** `docs/superpowers/plans/2026-12-03-cache-heat-phase2-plan.md`  
**Spec:** `docs/superpowers/specs/2026-12-02-smart-cache-heat-lifecycle-design.md` (§1a binding; §4.3 & §4.6)  
**Scope:** Phase 2 Windows Warm-cache offload via NTFS Junctions only. Out-of-scope Phase 3 items (Cold retirement, `RelocationStatus::Retired`, emergency `> 90%` escalation, Linux/macOS mount support, changing `MoveOptions.target_drive: char` to a path, version bumps) were intentionally not built.

---

## 1. Summary of Changes

### T1 — Warm-cache catalog and discovery (`730dfad`)
- Added `crates/greenc-relocate/src/warm_cache.rs` and re-exported its public API from `crates/greenc-relocate/src/lib.rs` (added `greenc-vault` dependency in `crates/greenc-relocate/Cargo.toml`).
- Implemented `WarmCacheEnv` (`local_app_data`, `roaming_app_data`, `user_profile`, `WarmCacheEnv::from_process_env()`), `WarmCacheKind { Browser, Chat, Dev(DevTool) }`, `WarmCacheEntry`, `WarmCacheSkipKind`, `SkippedWarmCache`, `WarmCacheCandidate`, and `WarmCacheScan`.
- Implemented `warm_cache_catalog(env: &WarmCacheEnv)` with the strict allowlist of 27 regenerable Windows cache leaves (compiles and runs on all OSes using `PathBuf::push` segment joins):
  - **Browser:** Chrome & Edge `User Data\Default\{Cache, Code Cache, GPUCache}`, Brave `Default\Cache`, Cốc Cốc `Default\Cache`.
  - **Chat:** Discord, Slack, and classic Microsoft Teams `{Cache, Code Cache, GPUCache}`, Telegram Desktop `tdata\user_data\{cache, media_cache}`, DingTalk `Cache`, LINE `Cache` (never Zalo, never MSIX `Packages\*`).
  - **Dev:** `.cargo\registry\cache`, `.gradle\caches`, `npm-cache\_cacache`, `pip\Cache`, `uv\cache`, `pnpm\store` (never `.cargo` root, `.cargo\bin`, `credentials.toml`, or `.ollama\models`).
- Implemented `discover_warm_cache_candidates` / `discover_warm_cache_entries` enforcing every skip rule with structured `WarmCacheSkipKind`: protected browser/WindowsApps paths, existing symlinks/junctions, missing paths, non-directories, `Hot` (`"đang dùng"`), `Cold` (left for cleanup), size `< WARM_CACHE_OFFLOAD_MIN_BYTES` (20 MiB), busy or `BusyToolsStatus::Unknown` dev tools, and running owning processes / locked directories. Candidates are sorted LRU-first (oldest `newest_last_used`, largest `total_bytes` on ties).
- Added 9 tests in `crates/greenc-relocate/tests/warm_cache_test.rs`.

### T2 — Mover safety gates and target naming (`2fe063a`)
- Updated `TransactionalMover::preflight` in `crates/greenc-relocate/src/mover.rs` to:
  - Refuse any `source_path` matching `is_protected_browser_user_data_path(&candidate.source_path)`.
  - Refuse any `source_path` that is already a symlink or NTFS reparse point (`symlink_metadata().is_symlink()` or `NativeReparsePointApi.is_reparse_point`).
  - Preserve all existing refusals (Zalo, non-Junction/ToolConfig strategies, ineligible candidates, `WindowsApps`/`Packages`, MSIX `store` AppData).
- Extended `TransactionalMover::undo_relocation` process check with `warm_cache_processes_for_app_id(&record.app_id)` so Undo always refuses while the owning browser/app is running.
- Verified target naming (`<D>:\GreenC\Relocated\cache_<slug>` via `default_target_path`) and `relocations.app_id == "warm_cache_<slug>"` without altering `RelocationStatus` or the SQLite schema.
- Added 3 tests in `crates/greenc-relocate/tests/relocation_safety_test.rs`.

### T3 — Tier 3 overlap protection (`ac92629`)
- Added pure helpers `overlaps_active_relocation(path, active)` (descendant, ancestor, or exact match; case-insensitive and slash/UNC-normalized) and `filter_non_overlapping_relocation_candidates` in `crates/greenc-relocate/src/autopilot.rs`.
- Wired Tier 3 in `crates/greenc-app/src/commands/autopilot.rs` to combine `relocated_paths_done` with active `db.list_relocations(Some("done"))` rows and filter out overlapping Known Folders, whole-app relocation candidates (e.g., `discord` when `discord\Cache` is already relocated), and WOF compaction directories.
- Added 2 unit tests in `crates/greenc-relocate/src/autopilot.rs`.

### T4 — Tier 2b in `make_green_now` (`a504ac8`)
- Added injectable `execute_warm_cache_offload`, `WarmCacheMovedItem`, and `WarmCacheOffloadReport` in `crates/greenc-relocate/src/warm_cache.rs` (2 new integration tests in `crates/greenc-relocate/tests/warm_cache_test.rs` verifying `Goal` early-stop, `MaxSpace` run-all, overlap filtering, and `skipped_locked` mapping).
- Wired Tier 2b into `make_green_now` (`crates/greenc-app/src/commands/autopilot.rs`) right after Tier 2a:
  - Runs only on Windows when `backup_drive.is_some()` AND `!budget.is_reached(freed_so_far)` AND not cancelled AND `sweep_mode != Light`.
  - Discovers Warm candidates, filters overlaps, moves LRU-first via `TransactionalMover::relocate_junction_with_file` with 100ms-throttled progress events, records `SavingsEventInput { source_kind: "relocate" }` and `MakeGreenActionItemDto { action_kind: "relocate" }` using i18n key `"Tầng 2 · Chuyển cache ấm sang ổ phụ (giữ liên kết)"`, appends moved paths to `relocated_paths_done`, and maps locked/running apps into `skipped_locked`.
  - Single-drive `Goal` mode (`backup_drive.is_none()`): keeps Warm caches untouched and adds a one-line localized note to `warnings` (`MaxSpace` continues using Phase 1's `IncludeWarm` cleanup).
- Added both new i18n keys to `messages.json` and all 50 locale files.

### T5 — CleanupPage, Tauri commands, and CLI (`ff63235`)
- Added `parse_windows_drive_letter` and `validate_warm_cache_target_drive` in `crates/greenc-relocate/src/warm_cache.rs` (reusing `CandidateQualificationEngine::check_target_volume_eligible` and refusing `target == source`) + unit test in `warm_cache_test.rs`.
- Added Tauri commands `scan_warm_cache_offload_candidates(target_drive: Option<String>)` and `offload_warm_caches(candidate_ids, target_drive)` in `crates/greenc-app/src/commands/cleanup.rs` and registered both in `crates/greenc-app/src/lib.rs`.
- Updated `ui/src/lib/api.ts` and `ui/src/pages/CleanupPage.svelte` with the `"Cache ấm (7–30 ngày) — Chuyển sang ổ phụ, giữ liên kết"` (`"Warm caches (7–30 days) — move to secondary drive, keep link"`) card shown only when a fixed secondary drive exists and candidates > 0, featuring checkboxes with size and idle days, one offload button, and a result toast with freed bytes and a 1-click Undo hint in Restore/Relocate.
- Added all 7 UI i18n keys to `messages.json` and all 50 locale files.
- Added `greenc-cli relocate warm-caches [--target D:] [--dry-run] [--json]` in `crates/greenc-cli/src/lib.rs` (exits cleanly with `EXIT_PRECONDITION_BLOCKED = 2` and `"Windows only in this version."` on non-Windows) + 2 tests in `crates/greenc-cli/tests/cli_heat_test.rs`.

### Formatting & Lockfile (`a90a789`)
- Applied `gc-cargo.sh fmt --all` and updated `Cargo.lock` for the `greenc-relocate -> greenc-vault` workspace dependency.

---

## 2. Verification & Test Counts

### Formatting, Clippy & UI Typecheck
- `/home/duong/.local/state/agy-loop/gc-cargo.sh fmt --all --check`: **PASS** (exit 0)
- `/home/duong/.local/state/agy-loop/gc-cargo.sh clippy -p greenc-cli -p greenc-core -p greenc-scanner -p greenc-vault -p greenc-relocate -p greenc-platform -p greenc-storage -p greenc-i18n --all-targets -- -D warnings`: **PASS** (exit 0, 0 warnings)
- `cd ui && npm run check`: **PASS** (`COMPLETED 3422 FILES 0 ERRORS 0 WARNINGS 0 FILES_WITH_PROBLEMS`)

### Unit & Integration Tests (`gc-cargo.sh test` across all 8 non-GTK crates)

| Crate | Passed | Failed | Ignored | Notes |
|---|---:|---:|---:|---|
| `greenc-core` | 28 | 0 | 0 | All core + `cache_heat` tests green |
| `greenc-i18n` | 12 | 0 | 0 | 50-locale 100% parity + UI key coverage green |
| `greenc-platform` | 29 | 0 | 0 | Volume, dev_tools, lock probe, unix parsers green |
| `greenc-storage` | 18 | 0 | 0 | DB schema untouched, all tests green |
| `greenc-scanner` | 37 | 0 | 0 | Browser profile & Zalo guards green |
| `greenc-vault` | 77 | 0 | 0 | Phase 1 heat measurement & gating green |
| `greenc-relocate` | 111 | 0 | 0 | **+17 new tests** (12 `warm_cache_test`, 3 `relocation_safety_test`, 2 `autopilot` overlap) |
| `greenc-cli` | 16 | 0 | 0 | **+2 new tests** in `cli_heat_test.rs` |
| **Total** | **328** | **0** | **0** | **+19 new tests added in Phase 2** |

---

## 3. Real `greenc-cli` Outputs (Linux via `gc-cargo.sh`)

### `relocate warm-caches --dry-run --json` (exited 2 — `EXIT_PRECONDITION_BLOCKED`)
```json
{"error":"Precondition blocked for relocate warm-caches: Warm-cache NTFS Junction offload is Windows only in this version.","exit_code":2}
```
*(stderr: `Precondition blocked for relocate warm-caches: Warm-cache NTFS Junction offload is Windows only in this version.`)*

### `analyze --json` (exited 0)
```json
{
  "_human": "Found 0 safe cleanup proposals",
  "cache_heat": [],
  "proposals": []
}
```

### `clean --dry-run --json` (exited 0)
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

### `clean --dry-run --include-warm --json` (exited 0)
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

---

## 4. Safety Invariants Verified

- `is_protected_browser_user_data_path` enforced across `warm_cache_catalog`, `discover_warm_cache_entries`, `TransactionalMover::preflight`, `PresetProfiles`, `SafeCleaner`, and `greenc-cli`; verified by `catalog_never_yields_protected_browser_or_forbidden_dev_paths`, `discovery_skips_protected_browser_user_data_path`, and `preflight_refuses_browser_profile_roots_and_accepts_allowlisted_cache`.
- Existing symlinks and NTFS junctions are never double-relocated (`discovery_skips_symlink_and_mock_junction`, `preflight_refuses_source_that_is_already_a_symlink`, `move_refuses_a_source_that_is_already_a_link`).
- Dev caches skip fail-safely when the corresponding tool is busy or `BusyToolsStatus::Unknown` (`discovery_skips_dev_entries_when_tool_busy_or_unknown`).
- Tier 3 whole-app relocation and WOF compaction skip any folder overlapping an active relocation (`overlaps_active_relocation_detects_ancestor_descendant_and_case_insensitivity`, `filter_non_overlapping_relocation_candidates_skips_parent_when_child_cache_relocated`).
- `BackgroundGuardian` and `guard run` were not modified and never create junctions silently in the background.

---

## 5. Known Limits & Tooling Notes

- **`greenc-app` not compiled locally:** Missing GTK / `pkg-config` system libraries on this Linux host (expected per plan). All edits in `crates/greenc-app/src/commands/autopilot.rs`, `crates/greenc-app/src/commands/cleanup.rs`, and `crates/greenc-app/src/lib.rs` were audited line-by-line against `greenc-core`, `greenc-platform`, `greenc-relocate`, `greenc-storage`, and `greenc-i18n` signatures and checked by `rustfmt`; CI will verify compilation.
- **Real Windows NTFS Junction path untested locally:** All decision logic, target validation, preflight gates, transactional copy/link/undo state machine, and overlap checks were verified on Linux using tempdir fixtures and `MockVolumeApi`/`MockReparsePointApi`/`MockProcessServiceProbe`/`MockDevToolProbe`. Real NTFS junctions and Windows env layout require validation on a Windows laptop (checklist below).
- **Graphify (`graphify query`):** Exited 1 (`error: graph file not found: .../graphify-out/graph.json`) because `graphify-out/` is not present in this worktree.
- **OCR (`ocr doctor` / `ocr review`):**
  - `ocr doctor` exited 1: `OCR is not initialized in this directory. Run: ocr init` (`.ocr/` not present in worktree).
  - `ocr review` exited 1: `Running a fresh review from the CLI is not yet supported — start one from your AI CLI's /ocr-review slash command or from the dashboard.`

---

## 6. Windows Laptop Test Checklist (For Owner)

Run on a Windows machine with `C:` (system) and a fixed NTFS secondary drive (e.g., `D:`):

1. **Dry-run list (CLI):**
   - Run `greenc-cli relocate warm-caches --target D: --dry-run --json`.
   - Confirm JSON lists `candidates` (only Warm 7–30d caches `>= 20 MiB`, never `User Data` / `Default` / cookies / `.cargo` root / `.ollama`) and `skipped` with clear reasons (`hot_in_use`, `cold_for_cleanup`, `too_small`, `locked`, etc.).
2. **Offload one Warm cache while app is closed:**
   - Close one target app (e.g., Edge, Brave, or Discord) whose cache is Warm `>= 20 MiB`.
   - Either select it in **CleanupPage → "Cache ấm (7–30 ngày) — Chuyển sang ổ phụ, giữ liên kết"** and click **"Chuyển sang ổ D: (...)"**, or run `greenc-cli relocate warm-caches --target D: --json`.
   - Confirm toast displays freed bytes and hints that 1-click Undo is in **Khôi phục / Di chuyển**.
3. **Verify real NTFS Junction & app still works:**
   - Run `dir /AL` on the parent directory (e.g., `%LOCALAPPDATA%\Microsoft\Edge\User Data\Default`) and confirm `<JUNCTION> Cache [D:\GreenC\Relocated\cache_edge_cache]`.
   - Run `greenc-cli relocate check-health --json` and confirm `healthy_junctions` includes the new record (`app_id = "warm_cache_..."`).
   - Open the app and confirm it launches cleanly with cookies/sessions intact and reads/writes cache normally.
4. **1-click Undo:**
   - Close the app, then click **Hoàn tác** in **Khôi phục / Di chuyển** (or run `greenc-cli relocate undo <record_id>`).
   - Confirm the junction is replaced with the restored real directory on `C:`, the copy under `D:\GreenC\Relocated\cache_<slug>` is removed, and the DB row status becomes `undone`.
5. **Running-app lock safety:**
   - Leave Chrome/Discord open and re-scan CleanupPage or run `greenc-cli relocate warm-caches --dry-run --json`.
   - Confirm its cache is shown as locked/skipped (disabled checkbox in UI, `kind: "locked"` in CLI, `skipped_locked` in `Make Green Now`), with no error or partial move.
6. **Tier 2b & Tier 3 overlap check (`Make Green Now`):**
   - With a child cache (e.g., `discord\Cache`) relocated, run **Make Green Now** (`goal` or `max_space`) and confirm Tier 3 skips moving the parent `discord` folder without `fail_on_reparse` errors.

---

## 7. Commits & Files Changed

### Commits on `agy/004-gc-heat2` (above `d228588`)
- `730dfad` — `feat(relocate): add allowlisted warm-cache catalog and heat-gated discovery`
- `2fe063a` — `feat(relocate): enforce browser profile and symlink guards in mover preflight`
- `ac92629` — `feat(relocate): protect Tier 3 moves and compaction from overlapping active relocations`
- `a504ac8` — `feat(autopilot): wire Tier 2b warm-cache offload and single-drive note`
- `ff63235` — `feat(cleanup,cli,ui): add warm-cache offload Tauri commands, CleanupPage section, and CLI subcommand`
- `a90a789` — `chore(heat2): apply rustfmt and update Cargo.lock`
- *(final commit)* — `docs(reports): add Phase 2 warm-cache offload report (gc-heat2)`

### Exact Files Added / Modified
- `M` `Cargo.lock`
- `M` `crates/greenc-relocate/Cargo.toml`
- `M` `crates/greenc-relocate/src/autopilot.rs`
- `M` `crates/greenc-relocate/src/lib.rs`
- `M` `crates/greenc-relocate/src/mover.rs`
- `A` `crates/greenc-relocate/src/warm_cache.rs`
- `M` `crates/greenc-relocate/tests/relocation_safety_test.rs`
- `A` `crates/greenc-relocate/tests/warm_cache_test.rs`
- `M` `crates/greenc-app/src/commands/autopilot.rs`
- `M` `crates/greenc-app/src/commands/cleanup.rs`
- `M` `crates/greenc-app/src/lib.rs`
- `M` `crates/greenc-cli/src/lib.rs`
- `M` `crates/greenc-cli/tests/cli_heat_test.rs`
- `M` `crates/greenc-i18n/locales/messages.json` and all 50 locale files (`ar.json`, `az.json`, `bg.json`, `bn.json`, `cs.json`, `da.json`, `de.json`, `el.json`, `en.json`, `es.json`, `fa.json`, `fi.json`, `fil.json`, `fr.json`, `gu.json`, `he.json`, `hi.json`, `hr.json`, `hu.json`, `id.json`, `it.json`, `ja.json`, `km.json`, `ko.json`, `lo.json`, `mr.json`, `ms.json`, `my.json`, `nb.json`, `ne.json`, `nl.json`, `pa.json`, `pl.json`, `pt_BR.json`, `pt_PT.json`, `ro.json`, `ru.json`, `sk.json`, `sr.json`, `sv.json`, `sw.json`, `ta.json`, `te.json`, `th.json`, `tr.json`, `uk.json`, `ur.json`, `vi.json`, `zh_CN.json`, `zh_TW.json`)
- `M` `ui/src/lib/api.ts`
- `M` `ui/src/pages/CleanupPage.svelte`
- `A` `docs/reports/gc-heat2.md`
