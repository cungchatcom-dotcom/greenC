# Smart Cache Heat Lifecycle — Phase 3 (Retirement, Disk Pressure, Linux/macOS) Report

**Branch:** `agy/004-gc-heat3`  
**Worktree:** `.worktrees/agy-004-gc-heat3`  
**Plan:** `docs/superpowers/plans/2026-12-03-cache-heat-phase3-plan.md`  
**Spec:** `docs/superpowers/specs/2026-12-02-smart-cache-heat-lifecycle-design.md` (§1a corrections #1–#7 binding; §4.3–§4.6)  
**Scope:** Complete Phase 3 implementation (`T1..T7`), strictly ordered (`T1–T4` safety lifecycle completed before `T5–T6` Unix generalization and warm-cache offload enablement). No version numbers bumped, no unrelated edits, no push.

---

## 1. Summary of Changes

### T1 — `RelocationStatus::Retired` and status-reader audit (`94d04e5`)
- Added `RelocationStatus::Retired` (`as_str() = "retired"`, mapped in `from_str_loose("retired")`) in `crates/greenc-core/src/models.rs` with unit test `relocation_status_retired_round_trip_and_from_str_loose`. No SQLite schema migration needed (`relocations.status` is `TEXT`).
- Audited all status readers so `retired` rows are never treated as active, never health-checked (no false `TargetOffline`), and never offered Undo or Repair:
  - `greenc-storage`: `list_relocations(Some("done"))` excludes `retired`.
  - `crates/greenc-relocate/src/recovery.rs`: `check_junction_health` skips `!= Done`, `repair_junction_target` refuses `Retired`.
  - `crates/greenc-relocate/src/mover.rs`: `undo_relocation` refuses `!= Done` (including `Retired`).
  - `crates/greenc-app/src/commands/relocate.rs`: `list_relocation_history` only invokes `update_relocation_health` when `r.status == RelocationStatus::Done`.
  - `ui/src/pages/RelocatePage.svelte` & `ui/src/pages/RestorePage.svelte`: display `"Đã thu hồi"` / `"Retired"` for `retired`, restrict Undo to `status === 'done'` and Repair to `done | needs_review`, set `canRestore = false` for `retired`.
- Added `"Đã thu hồi"` / `"Retired"` to `messages.json` and all 50 locale files.
- Added integration test `retired_relocation_excluded_from_done_list_health_check_and_undo` in `crates/greenc-relocate/tests/relocation_safety_test.rs`.

### T2 — Safe cold retirement of offloaded warm caches (`c8a9d81`)
- Implemented pure decision core + thin executor in `crates/greenc-relocate/src/warm_cache.rs` (re-exported in `crates/greenc-relocate/src/lib.rs`):
  - `is_relocated_warm_cache_target_path(&Path) -> bool`: strictly enforces `<root>/GreenC/Relocated/cache_<non-empty>` (Windows `\` or Unix `/`), rejecting `.` and `..` traversal (spec §1a #3).
  - `warm_cache_dev_tool_for_app_id(&str) -> Option<DevTool>`.
  - `decide_offloaded_cache_retirement(...) -> RetirementDecision` (`Retire | Keep | Skip`): validates neither source nor target is `is_protected_browser_user_data_path` or `is_windows_apps_or_packages_path`, enforces `is_relocated_warm_cache_target_path`, checks target existence (missing target → `TargetMissing` with `"Ổ đích mất"`, keeping link and DB row intact per spec §1a #4), confirms source is still a link pointing to target, scans for nested symlinks/reparse points (`ContainsNestedLink`), measures target heat via `measure_cache_dir_heat`, and checks running processes, busy/unknown dev tools, and locked files.
  - `retire_cold_offloaded_caches` and `retire_offloaded_caches_with_filter` (`RetirementHeatFilter::ColdOnly | WarmAndColdLru`): acquires `RelocationLock`, processes candidates LRU-first, removes the link at `source_path` first (never leaves a dangling link), strictly deletes the target directory (`remove_dir_all_strict`), marks `NeedsReview` on partial deletion failure, or marks `Retired` and records a savings event (`source_kind: "retire"`) on success.
- Added 11 tests in `crates/greenc-relocate/tests/warm_cache_retirement_test.rs` using real Unix symlinks and real `chmod 0o555` partial-delete failure verification.

### T3 — Disk-pressure escalation planner and `EmergencyAll` stage gating (`854d445`)
- Added pure pressure escalation logic to `crates/greenc-core/src/cache_heat.rs`:
  - `is_drive_over_pressure_threshold(used_bytes, total_bytes) -> bool` using exact `u128` cross-multiplication (`90.0%` exactly returns `false`; 1 byte above returns `true`).
  - `evaluate_emergency_pressure(used_bytes, total_bytes, has_offload_space) -> bool`.
  - `PressureCaller { BackgroundGuard, InteractiveUser }`, `PressureEscalationInput`, `PressureStageKind`, `PressureStage`, and `plan_pressure_escalation(...) -> Vec<PressureStage>` enforcing spec §1a #7:
    1. Stage 1: Cold clean + retire Cold offloaded caches.
    2. Stage 2: If primary drive `> 90%` and no offload space → primary Warm clean LRU-first (allowed in background guard).
    3. Stage 3: If secondary drive `> 90%` → retire offloaded Warm caches LRU-first.
    4. Stage 4 (`EmergencyAll` Hot regenerable caches): ONLY when `caller == InteractiveUser && explicit_user_emergency && primary_emergency`; unreachable from `BackgroundGuard`.
  - Added 4 canonical i18n reason key constants (`STAGE_COLD_REASON_KEY`, `STAGE_PRIMARY_WARM_REASON_KEY`, `STAGE_SECONDARY_WARM_RETIRE_REASON_KEY`, `STAGE_EMERGENCY_HOT_REASON_KEY`) to `messages.json` and all 50 locale files.
- Updated `crates/greenc-vault/src/profiles.rs`: `CacheCleanAgeMode::EmergencyAll` enables Hot regenerable caches (`browser_cache`, `chat_media`, `package_managers` with zero age threshold; Zalo cache-only 300s floor) while preserving `is_protected_browser_user_data_path`, symlink-root skipping, `is_forbidden_dev_cache_path`, and lock/busy-tool guards.
- Updated `crates/greenc-vault/src/guard.rs` & `lib.rs`: added `scan_drive_units_with_mode`, `GuardRunOptions.has_offload_space`, and `GuardDriveOutcome.escalated_stages`; `run_guard_for_quota` escalates from Stage 1 (`ColdOnly`) to Stage 2 (`IncludeWarm`) when still `> 90%` with no offload space, pinned to `PressureCaller::BackgroundGuard`.
- Added 2 tests in `crates/greenc-core/tests/cache_heat_test.rs` and 2 tests in `crates/greenc-vault/tests/pressure_escalation_test.rs`.

### T4 — Caller wiring for retirement, stages 1–3, and explicit Stage 4 emergency clean (`5419eb4`)
- `crates/greenc-cli/src/lib.rs`:
  - Added `--emergency` and `--yes` (`-y`) flags to `greenc-cli clean`. `--emergency --dry-run` previews `EmergencyAll` with `affected_apps` and `escalation_reason`. Non-interactive `--emergency` without `--yes` exits cleanly with `EXIT_PRECONDITION_BLOCKED (2)` deleting nothing; interactive TTY requires explicit confirmation after listing affected apps.
  - Wired `greenc-cli guard run` to execute Stage 1 Cold retirement, pass `has_offload_space` into `run_guard_for_quota` (Stages 1–2), and run Stage 3 secondary-drive `> 90%` Warm LRU retirement (never Stage 4), reporting `retired_cold_*`, `retired_warm_pressure_*`, `retirement_skipped`, and `escalations`.
- `crates/greenc-app/src/guardian.rs`: added `GuardianCycleReport.caches_retired` and wired non-deferred cycles (after power/fullscreen deferral checks) to run Stage 1 Cold retirement, Stages 1–2 via `run_guard_for_quota`, and Stage 3 secondary-drive Warm LRU retirement (never Stage 4).
- `crates/greenc-app/src/commands/autopilot.rs`: added `MakeGreenReportDto.escalation_reasons`; Tier 2a runs Cold retirement first; added Tier 2c executing Stages 2–3 when primary/secondary drives exceed `90%` and recording localized `escalation_reasons`.
- `crates/greenc-app/src/commands/cleanup.rs` & `crates/greenc-app/src/lib.rs`: added and registered Tauri command `emergency_clean_hot_caches(confirm: bool)` (`confirm = false` returns read-only preview listing affected apps & sizes; `confirm = true` performs Vault-backed `EmergencyAll` cleanup with browser profile/cookie protection intact).
- `ui/src/lib/api.ts` & `ui/src/pages/CleanupPage.svelte`: added Stage 4 emergency cleanup section and confirmation dialog listing every affected app and size, plus 10 i18n keys across `messages.json` and all 50 locale files.
- Added 3 tests in `crates/greenc-cli/tests/cli_heat_test.rs`.

### T5 — Cross-platform target volume generalization (`dab89ee`)
- `crates/greenc-platform/src/traits.rs`: added `Win32VolumeApi::is_same_volume` (defaulting to `greenc_core::models::is_same_volume`, which uses POSIX `st_dev` on Unix and drive letters on Windows) and `Win32VolumeApi::is_volume_writable`; extended `MockVolumeApi` with `set_drive_type`, `set_readonly`, and longest-prefix mount matching.
- `crates/greenc-platform/src/unix_parsers.rs` & `crates/greenc-platform/src/unix/volume.rs`: added `find_unix_mount_for_path`, `classify_unix_mount_drive_type`, `is_unix_mount_readonly`, and real Linux `/proc/mounts` + `/sys/block/*/removable` + `access(W_OK)` / macOS `statfs` volume inspection in `NativeWin32VolumeApi::get_volume_info` & `is_volume_writable`.
- `crates/greenc-relocate/src/candidate.rs`: added `is_eligible_unix_relocation_fs` (allowlisting `ext4|ext3|btrfs|xfs|zfs|apfs|hfs+`; rejecting `vfat|exfat|fat32|msdos|tmpfs|nfs|nfs4|cifs|smb|smbfs|overlay|fuse*`), `CandidateQualificationEngine::check_target_volume_eligible_path` (Windows FIXED + NTFS rule unchanged; Unix requires fixed, writable, non-removable, allowlisted fs), `check_target_volume_eligible_for_source` (adds `!is_same_volume` / `st_dev` guard), and `check_free_space_reserve_path` (512 MiB reserve via `get_disk_free_space(target_root)`).
- `crates/greenc-relocate/src/mover.rs`: added `MoveOptions.target_root: Option<PathBuf>` (takes precedence over `target_drive: char` when `Some`, preserving all Windows callers); generalized `undo_relocation` free-space reserve check for Unix paths.
- `crates/greenc-relocate/src/warm_cache.rs`: added `warm_cache_target_path_for_root` (`<root>/GreenC/Relocated/cache_<slug>`).
- Added 8 tests in `crates/greenc-relocate/tests/unix_target_volume_test.rs` (including real Linux symlink move + 1-click Undo).

### T6 — Linux/macOS warm-cache catalogs and Unix offload enablement (`d682935`)
- `crates/greenc-relocate/src/warm_cache.rs`:
  - Extended `WarmCacheEnv` with `home`, `xdg_cache_home`, `xdg_config_home`, `xdg_data_home` (`from_process_env()` populates OS-appropriate roots).
  - Added `warm_cache_catalog_windows`, `warm_cache_catalog_linux` (`$XDG_CACHE_HOME`/`~/.cache` Chrome/Chromium/Brave, `$XDG_CONFIG_HOME` Discord/Slack cache leaves, `~/.cargo/registry/cache`, `~/.gradle/caches`, `~/.npm/_cacache`, `$XDG_CACHE_HOME/{pip,uv}`, `$XDG_DATA_HOME/pnpm/store`), and `warm_cache_catalog_macos` (`~/Library/Caches` Chrome/Edge/Brave/pip/uv, `~/Library/Application Support` Discord/Slack cache leaves, `~/.cargo/registry/cache`, `~/.gradle/caches`, `~/.npm/_cacache`, `~/Library/pnpm/store`), with OS-specific process names and strict exclusion of profiles/cookies, Zalo, `~/.cargo` root/bin, `credentials.toml`, and `~/.ollama/models`.
  - Updated `warm_cache_processes_for_app_id` and `warm_cache_dev_tool_for_app_id` to resolve across Windows, Linux, and macOS catalogs.
  - Added `parse_target_root`, `validate_warm_cache_target_root`, `discover_warm_cache_candidates_for_root`, `discover_warm_cache_entries_for_root`, and `execute_warm_cache_offload_to_root`.
- Enabled Unix Warm-cache offload (after T5 + T6 tests passed) across:
  - `crates/greenc-cli/src/lib.rs` (`greenc-cli relocate warm-caches [--target <drive|mount>] [--dry-run] [--json]`).
  - `crates/greenc-app/src/commands/autopilot.rs` (Tier 2b using `backup_root`).
  - `crates/greenc-app/src/commands/cleanup.rs` (`scan_warm_cache_offload_candidates` & `offload_warm_caches`).
  - `ui/src/pages/CleanupPage.svelte` (passes Unix mount root or Windows drive letter cleanly).
- Added 3 tests in `crates/greenc-relocate/tests/unix_warm_cache_test.rs` (including real fake-HOME/XDG discover → symlink offload → 1-click Undo → re-offload → Cold retire lifecycle on Linux) and updated CLI non-Windows validation test in `crates/greenc-cli/tests/cli_heat_test.rs`.

### T7 — Formatting & Clippy cleanups (`beff42d`)
- Applied `gc-cargo.sh fmt --all` and fixed minor clippy lints (`identity_op`, `needless_borrows_for_generic_args`) in test files.

---

## 2. Verification & Test Counts

### Formatting, Clippy & UI Typecheck
- `/home/duong/.local/state/agy-loop/gc-cargo.sh fmt --all --check`: **PASS** (exit 0)
- `/home/duong/.local/state/agy-loop/gc-cargo.sh clippy -p greenc-cli -p greenc-core -p greenc-scanner -p greenc-vault -p greenc-relocate -p greenc-platform -p greenc-storage -p greenc-i18n --all-targets -- -D warnings`: **PASS** (exit 0, 0 warnings)
- `cd ui && npm run check`: **PASS** (`COMPLETED 3422 FILES 0 ERRORS 0 WARNINGS 0 FILES_WITH_PROBLEMS`)

### Unit & Integration Tests (`gc-cargo.sh test` across all 8 non-GTK crates)

| Crate | Passed | Failed | Ignored | Notes |
|---|---:|---:|---:|---|
| `greenc-core` | 31 | 0 | 0 | **+3 new tests** (`RelocationStatus::Retired` + 2 pressure escalation boundary/gating tests) |
| `greenc-i18n` | 12 | 0 | 0 | 50-locale 100% parity + UI key coverage green |
| `greenc-platform` | 29 | 0 | 0 | Volume, dev_tools, lock probe, unix parsers green |
| `greenc-storage` | 18 | 0 | 0 | No schema migration; `list_relocations(Some("done"))` excludes `retired` |
| `greenc-scanner` | 37 | 0 | 0 | Browser profile & Zalo guards green |
| `greenc-vault` | 79 | 0 | 0 | **+2 new tests** (`pressure_escalation_test.rs`: `EmergencyAll` hot scan + cookie/symlink protection) |
| `greenc-relocate` | 134 | 0 | 0 | **+23 new tests** (+1 T1 safety, +11 T2 retirement, +8 T5 Unix target volume, +3 T6 Unix warm-cache full lifecycle) |
| `greenc-cli` | 19 | 0 | 0 | **+3 new tests** in `cli_heat_test.rs` (emergency flags/gating, guard retirement, Unix warm-cache mount validation) |
| **Total** | **359** | **0** | **0** | **+31 new tests added in Phase 3** |

---

## 3. Real `greenc-cli` Outputs (Linux with fake HOME via `gc-cargo.sh`)

All commands ran against the isolated fake HOME configured by `/home/duong/.local/state/agy-loop/gc-cargo.sh` (`/home/duong/.local/state/agy-loop/gc-home`).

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
  "emergency": false,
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
  "emergency": false,
  "quarantine_status": null,
  "reclaimed_bytes": 0
}
```

### `clean --dry-run --emergency --json` (exited 0)
```json
{
  "_human": "Dry-run: 0 files (0 bytes) eligible",
  "affected_apps": [],
  "archive_id": null,
  "cleaned_files": 0,
  "dry_run": true,
  "emergency": true,
  "escalation_reason": "Dọn khẩn cấp theo xác nhận người dùng — đã dọn cache nóng có thể tái tạo (luôn giữ nguyên hồ sơ và cookie trình duyệt).",
  "quarantine_status": null,
  "reclaimed_bytes": 0
}
```

### `relocate warm-caches --dry-run --json` (exited 2 — `EXIT_PRECONDITION_BLOCKED`)
```json
{"error":"Precondition blocked for check_target_volume_eligible: Phân vùng đích /home chỉ đọc hoặc không có quyền ghi","exit_code":2}
```
*(stderr: `Precondition blocked for check_target_volume_eligible: Phân vùng đích /home chỉ đọc hoặc không có quyền ghi` — real Linux POSIX `is_volume_writable` check accurately caught that the detected secondary `/home` mount root is owned by `root` and not user-writable, exiting cleanly with code 2.)*

### `guard run --dry-run --json` (exited 0)
```json
{
  "_human": "Không có hạn mức ổ đĩa nào đang bật.",
  "direct_deleted_bytes": 0,
  "drives": [],
  "dry_run": true,
  "escalations": [],
  "logical_bytes": 0,
  "net_freed_bytes": 0,
  "reasons": [],
  "retired_cold_bytes": 0,
  "retired_cold_count": 0,
  "retired_warm_pressure_bytes": 0,
  "retired_warm_pressure_count": 0,
  "retirement_skipped": [],
  "target_reached": true,
  "vault_bytes": 0
}
```

### `guard suggest --json` (exited 0)
```json
{
  "_human": "Gợi ý (chỉ đọc): 0 thư mục output build cũ (0.00 GB) | Vault: 0 gói (0.00 GB)",
  "busy_tools": [],
  "busy_tools_unknown": false,
  "suggestions": [],
  "total_suggestable_bytes": 0,
  "truncated_by_time_limit": false,
  "vault": {
    "archive_count": 0,
    "path": "/home/duong/.local/state/agy-loop/gc-home/.local/share/greenc/Vault",
    "total_bytes": 0
  }
}
```

---

## 4. Safety Invariants Verified

- **Browser profile & cookie protection (`is_protected_browser_user_data_path`):** Enforced across `warm_cache_catalog_{windows,linux,macos}`, `discover_warm_cache_entries_for_root`, `decide_offloaded_cache_retirement`, `TransactionalMover::preflight`, `PresetProfiles` (including `CacheCleanAgeMode::EmergencyAll`), `SafeCleaner`, `emergency_clean_hot_caches`, and `greenc-cli clean --emergency`. Verified by `emergency_all_scans_hot_regenerable_cache_while_protecting_browser_profiles_and_cookies`, `cli_clean_emergency_requires_yes_in_noninteractive_and_protects_cookies`, `retire_refuses_protected_browser_profile_and_outside_tree_paths`, and `linux_and_macos_catalogs_cover_allowlisted_caches_and_never_yield_protected_paths`.
- **Background safety boundary (spec §1a #7):** `plan_pressure_escalation` structurally blocks Stage 4 (`EmergencyAll`) whenever `caller == PressureCaller::BackgroundGuard`, even if `explicit_user_emergency` is passed as `true`. Neither `BackgroundGuardian` nor `greenc-cli guard run` can ever clean Hot caches.
- **Cold retirement tree containment & offline target preservation (spec §1a #3, #4):** Retirement refuses any target path outside `…/GreenC/Relocated/cache_*` or containing nested symlinks, never deletes links when target drive is offline (`TargetMissing` → `"Ổ đích mất"`), removes link before deleting target to prevent dangling links, and marks `NeedsReview` on partial deletion failure.
- **Unix mount safety (T5/T6):** Same-volume detection uses real POSIX `st_dev` (`MetadataExt::dev()`); allowlist strictly accepts `ext4|ext3|btrfs|xfs|zfs|apfs|hfs+` on fixed, writable, non-removable mounts, rejecting `vfat`, `exfat`, `fat32`, `tmpfs`, `nfs`, `cifs`, `overlay`, `fuse*`, removable, and read-only mounts; 512 MiB free-space reserve enforced via `get_disk_free_space(target_root)`.

---

## 5. Untested / Environment Limits & Tooling Notes

- **`greenc-app` not compiled locally:** Missing GTK / `pkg-config` system libraries on this Linux host (expected per plan). All changes in `crates/greenc-app/src/commands/autopilot.rs`, `crates/greenc-app/src/commands/cleanup.rs`, `crates/greenc-app/src/commands/relocate.rs`, `crates/greenc-app/src/guardian.rs`, and `crates/greenc-app/src/lib.rs` were manually audited against exact crate signatures and verified with `rustfmt`; CI will verify compilation.
- **Real Windows NTFS Junction retirement & Windows pressure run untested locally:** All decision logic, target guards, partial-failure handling, and real POSIX symlink move/undo/retire flows were verified on Linux; real Windows NTFS Junction retirement and Windows env paths require laptop validation (checklist below).
- **macOS runtime untested locally:** `warm_cache_catalog_macos`, APFS/HFS+ filesystem allowlist, and `statfs` mount parsing were implemented and catalog-tested on Linux, but actual macOS `statfs`/`Library/Caches` runtime behavior requires a macOS host.
- **Graphify (`graphify query`):** Exited 1 (`error: graph file not found: .../graphify-out/graph.json`) because `graphify-out/` is not present in this worktree (and not in `.gitignore`). No untracked `graphify-out/` directory was created.
- **OCR (`ocr doctor` / `ocr review`):**
  - `ocr doctor` exited 1: `OCR is not initialized in this directory. Run: ocr init` (`.ocr/` not present in worktree; git 2.43.0, Claude Code 2.1.295, and `node:sqlite` present; `gh` CLI and OpenCode not found).
  - `ocr review` exited 1: `Running a fresh review from the CLI is not yet supported — start one from your AI CLI's /ocr-review slash command or from the dashboard.`

---

## 6. Changed & Added Files (`337ea33..HEAD`)

- **Core:**
  - `crates/greenc-core/src/cache_heat.rs`
  - `crates/greenc-core/src/models.rs`
  - `crates/greenc-core/tests/cache_heat_test.rs`
- **Platform:**
  - `crates/greenc-platform/src/traits.rs`
  - `crates/greenc-platform/src/unix/volume.rs`
  - `crates/greenc-platform/src/unix_parsers.rs`
- **Vault:**
  - `crates/greenc-vault/src/guard.rs`
  - `crates/greenc-vault/src/lib.rs`
  - `crates/greenc-vault/src/profiles.rs`
  - `crates/greenc-vault/tests/pressure_escalation_test.rs` *(added)*
- **Relocate:**
  - `crates/greenc-relocate/src/candidate.rs`
  - `crates/greenc-relocate/src/lib.rs`
  - `crates/greenc-relocate/src/mover.rs`
  - `crates/greenc-relocate/src/warm_cache.rs`
  - `crates/greenc-relocate/tests/junction_and_recovery_test.rs`
  - `crates/greenc-relocate/tests/relocation_lock_test.rs`
  - `crates/greenc-relocate/tests/relocation_safety_test.rs`
  - `crates/greenc-relocate/tests/unix_target_volume_test.rs` *(added)*
  - `crates/greenc-relocate/tests/unix_warm_cache_test.rs` *(added)*
  - `crates/greenc-relocate/tests/warm_cache_retirement_test.rs` *(added)*
  - `crates/greenc-relocate/tests/warm_cache_test.rs`
- **CLI:**
  - `crates/greenc-cli/src/lib.rs`
  - `crates/greenc-cli/tests/cli_heat_test.rs`
- **App (Tauri — CI-verified):**
  - `crates/greenc-app/src/commands/autopilot.rs`
  - `crates/greenc-app/src/commands/cleanup.rs`
  - `crates/greenc-app/src/commands/relocate.rs`
  - `crates/greenc-app/src/guardian.rs`
  - `crates/greenc-app/src/lib.rs`
- **UI & i18n:**
  - `ui/src/lib/api.ts`
  - `ui/src/pages/CleanupPage.svelte`
  - `ui/src/pages/RelocatePage.svelte`
  - `ui/src/pages/RestorePage.svelte`
  - `crates/greenc-i18n/locales/messages.json` + all 50 locale files (`ar.json` .. `zh_TW.json`)
- **Report:**
  - `docs/reports/gc-heat3.md` *(added in final commit)*

---

## 7. Laptop Test Checklist (For Owner)

### A. Cold retirement of an offloaded Warm cache (dry-run first)
1. Offload one Warm cache to secondary drive (e.g. `D:\GreenC\Relocated\cache_edge_cache` on Windows or `<mount>/GreenC/Relocated/cache_chrome_cache` on Linux/macOS) and confirm `relocations.status == "done"`.
2. Backdate file timestamps inside the offloaded target directory to `>= 31` days ago (or use a genuinely Cold offloaded cache) while the owning app is closed.
3. Run **dry-run first**: `greenc-cli guard run --dry-run --json`.
   - Confirm `retired_cold_count >= 1`, `retired_cold_bytes > 0`, and that the link + target folder are still untouched on disk.
4. Run live: `greenc-cli guard run --json` (or `make_green_now` in desktop app).
   - Confirm link at `source_path` is removed (no dangling junction/symlink), target under `GreenC/Relocated/cache_*` is deleted, DB status is `retired`, and savings event has `source_kind = "retire"`.
   - Open **RelocatePage** and **RestorePage**: confirm the row shows `"Đã thu hồi"` / `"Retired"`, is NOT flagged `TargetOffline`, and has no active Undo/Repair button.
5. **Offline-drive safety check:** Temporarily disconnect/unmount a secondary drive holding an offloaded cache and run `greenc-cli guard run --dry-run --json`. Confirm `retirement_skipped` reports `target_missing` (`"Ổ đích mất"`) and the link + DB row are preserved untouched.

### B. Disk-pressure escalation stages on a nearly-full drive (`--dry-run`)
1. Configure a quota on a drive at `> 90%` usage (or simulate with a small partition/VHDX) with no offload target available.
2. Run `greenc-cli guard run --dry-run --json`.
   - Confirm `escalations` shows Stage 1 (Cold) escalating to Stage 2 (primary Warm LRU-first) and **never** Stage 4 (Hot caches remain untouched).
3. On a machine where the secondary offload drive is itself `> 90%` full with offloaded Warm caches, run `greenc-cli guard run --dry-run --json` and confirm `retired_warm_pressure_count` lists offloaded Warm caches oldest-first (never Hot).

### C. Explicit Stage 4 `--emergency` confirmation (CLI & UI)
1. **CLI dry-run:** Run `greenc-cli clean --emergency --dry-run --json`.
   - Confirm `emergency: true`, `affected_apps` lists only regenerable caches (never browser profiles/cookies), and `escalation_reason` is populated.
2. **CLI non-interactive safety gate:** Run `greenc-cli clean --emergency --json < /dev/null` (without `--yes`).
   - Confirm exit code `2` (`EXIT_PRECONDITION_BLOCKED`) and zero files deleted.
3. **CLI interactive confirmation:** Run `greenc-cli clean --emergency` in a terminal, verify it lists all affected apps and asks for confirmation before touching any files; decline (`n`) to verify abort, then test with `--yes` on a test profile and verify browser cookies/logins remain 100% intact.
4. **Desktop UI (`CleanupPage`):** Click the emergency hot-cache button, confirm the modal lists every affected app and size, verify canceling changes nothing, and verify confirming archives into Vault while keeping browser cookies/sessions untouched.
