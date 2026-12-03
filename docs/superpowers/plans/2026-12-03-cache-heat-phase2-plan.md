# Smart Cache Heat Lifecycle — Phase 2 (Warm Offload, Windows) Implementation Plan

**Spec:** `docs/superpowers/specs/2026-12-02-smart-cache-heat-lifecycle-design.md` (§1a binding; read §4.3 and §4.6).
**Builds on:** Phase 1 (`docs/reports/gc-heat1.md`, `greenc_core::cache_heat`, `greenc_vault::measure_cache_dir_heat`).
**Goal:** On Windows with a fixed NTFS secondary drive, GreenC can move **Warm** (7–30 d idle) regenerable cache directories to that drive behind an NTFS Junction, tracked in the `relocations` table with health watch and 1-click Undo. Triggered ONLY by explicit user actions: `Make Green Now` Tier 2b, a CleanupPage section, and `greenc-cli relocate warm-caches`. Never from `BackgroundGuardian` or `guard run`.
**Branch/worktree:** `agy/004-gc-heat2` at `.worktrees/agy-004-gc-heat2` (Phase 1 already included).
**Tooling rules:** `/home/duong/.local/state/agy-loop/gc-cargo.sh` (absolute path, never `~`) instead of `cargo`; one build/test command at a time; simple shell commands (no `{a,b}`). `greenc-app` does not compile on this machine (GTK) — edit it with extra care; CI checks it. `ui/node_modules` is symlinked, so `cd ui` then `npm run check` works. Query `graphify query "<q>"` before grepping. Test-first for every task. Windows-only code is `#[cfg(windows)]`, but ALL decision logic (catalog, filtering, ordering, preflight gates, overlap detection) must be pure functions taking injected paths/APIs so it is unit-tested on Linux with the existing fake `Win32VolumeApi`/`ReparsePointApi`/`ProcessServiceProbe` doubles (see `crates/greenc-relocate/tests/relocation_safety_test.rs`).

## Scope guard
In: Windows junction offload, allowlist, safety gates, Tier 2b, CleanupPage section, CLI command, Tier 3 overlap protection, tests, report.
Out (Phase 3, do not build): Linux/macOS mounts, `RelocationStatus::Retired`, Cold retirement, emergency/>90% mode, changing `MoveOptions.target_drive: char` to a path.

## Tasks

### T1 — Warm-cache catalog and discovery (`greenc-relocate/src/warm_cache.rs`, new, re-exported)
- `pub struct WarmCacheEnv { local_app_data, roaming_app_data, user_profile: Option<PathBuf> }` + `WarmCacheEnv::from_process_env()`; tests build their own env from a tempdir.
- `pub struct WarmCacheEntry { slug: &'static str, label, kind: WarmCacheKind{Browser,Chat,Dev(DevTool)}, path: PathBuf, processes: &'static [&'static str] }`.
- `pub fn warm_cache_catalog(env:&WarmCacheEnv)->Vec<WarmCacheEntry>` (Windows layout; compile on all OSes). Allowlist ONLY these leaves:
  - Browser: Chrome/Edge `User Data\Default\{Cache,Code Cache,GPUCache}`, Brave `Default\Cache`, CocCoc `Default\Cache` (under `%LOCALAPPDATA%`); processes `chrome.exe`, `msedge.exe`, `brave.exe`, `browser.exe`.
  - Chat: `%APPDATA%\{discord,Slack,Microsoft\Teams}\{Cache,Code Cache,GPUCache}`, `%APPDATA%\Telegram Desktop\tdata\user_data\{cache,media_cache}`, `%LOCALAPPDATA%\{DingTalk\Cache,LINE\Cache}`; never Zalo, never `Packages\*`.
  - Dev: `%USERPROFILE%\.cargo\registry\cache`, `%USERPROFILE%\.gradle\caches`, `%LOCALAPPDATA%\npm-cache\_cacache`, `%LOCALAPPDATA%\pip\Cache`, `%LOCALAPPDATA%\uv\cache`, pnpm store under `%LOCALAPPDATA%\pnpm\store`. NEVER `~/.cargo` itself, `~/.cargo/bin`, `credentials.toml`, `~/.ollama/models`.
- `pub fn discover_warm_cache_candidates(env, policy, now, ctrl, lock_probe, proc_probe, dev_probe)->WarmCacheScan{candidates:Vec<WarmCacheCandidate>, skipped:Vec<SkippedWarmCache{label,path,reason}>}` where `WarmCacheCandidate{ candidate: RelocationCandidate /* id "warm_cache_<slug>", strategy Junction, is_eligible true */, heat: DirHeat, processes }`.
  Rules, each with a test and a `skipped` reason: path missing; path is symlink/junction (never double-relocate); `is_protected_browser_user_data_path`; heat != Warm (Hot→"đang dùng", Cold→leave to cleanup); size < `WARM_CACHE_OFFLOAD_MIN_BYTES`; owning process running or directory locked (→ reported as locked, not an error); Dev entries: tool busy or `BusyToolsStatus::Unknown` → skipped. Sort LRU-first (oldest newest_last_used first, larger first on ties).
- Tests (`crates/greenc-relocate/tests/warm_cache_test.rs`): catalog never yields a path that `is_protected_browser_user_data_path`, never contains `.cargo` root/`bin`/`.ollama`; every skip reason; ordering.

### T2 — Mover safety gates
- In `TransactionalMover::preflight` ([mover.rs](../../crates/greenc-relocate/src/mover.rs)): refuse `is_protected_browser_user_data_path(&source_path)`; refuse a `source_path` that is already a symlink/reparse point. Keep every existing refusal. Tests in `relocation_safety_test.rs`: profile root (`User Data`, `User Data\Default`) refused; allowlisted `Default\Cache` accepted; already-linked source refused.
- Target naming: `<D>:\GreenC\Relocated\cache_<slug>` through the existing `default_target_path`; the relocations row gets `app_id = "warm_cache_<slug>"` (confirm how `app_id` is derived from `candidate.id` and keep the prefix contract; test it).
- Do not change `RelocationStatus` or the DB schema.

### T3 — Tier 3 overlap protection (`greenc-relocate/src/autopilot.rs` + `greenc-app/.../autopilot.rs`)
- Pure helper `fn overlaps_active_relocation(path:&Path, active:&[PathBuf])->bool` (descendant OR ancestor, case-insensitive on Windows paths). Before Tier 3 picks whole-app relocation or WOF compaction, filter out any candidate that overlaps `relocated_paths_done` OR rows from `db.list_relocations(Some("done"))`. Tests: `discord` skipped when `discord\Cache` is relocated; unrelated app untouched; case-insensitive.

### T4 — Tier 2b in `make_green_now` (`greenc-app/src/commands/autopilot.rs`)
- After Tier 2a (Phase 1 cold clean) and only when `backup_drive.is_some()` AND `!budget.is_reached(freed_so_far)` AND not cancelled AND `sweep_mode != Light`: discover Warm candidates, filter by the overlap helper, relocate LRU-first with `TransactionalMover::relocate_junction_with_file` (same options/progress style as `relocate.rs:992`), stop as soon as the goal budget is reached (Goal mode) or run all (MaxSpace). Locked/running → `skipped_locked`. Record `record_savings_event(source_kind "relocate")` and a `MakeGreenActionItemDto{action_kind:"relocate"}` with detail via the i18n catalog (vi: `Tầng 2 · Chuyển cache ấm sang ổ phụ (giữ liên kết)`, plus all locale files — follow how Phase 1 added keys; i18n parity test must stay green).
- Single drive (`backup_drive.is_none()`): do nothing in Goal mode, add a one-line note to the report; MaxSpace already uses `IncludeWarm` cleanup from Phase 1.
- Append each moved path to `relocated_paths_done`.

### T5 — CleanupPage + Tauri commands + CLI
- `greenc-app/src/commands/cleanup.rs` (or `relocate.rs`): `scan_warm_cache_offload_candidates(target_drive: Option<String>)` → DTOs `{id,label,path,bytes,idle_days,skipped_reason?}` and `offload_warm_caches(candidate_ids, target_drive)` using the same mover/progress/savings pattern. Register both in the Tauri handler list in `lib.rs`. Reject unless the target is a fixed NTFS drive different from the source drive (reuse `CandidateQualificationEngine`).
- `ui/src/pages/CleanupPage.svelte` + `ui/src/lib/api.ts`: section "Cache ấm (7–30 ngày) — Chuyển sang ổ phụ, giữ liên kết" (EN: "Warm caches (7–30 days) — move to secondary drive, keep link") shown only when a fixed secondary drive exists and candidates > 0; checkbox list with size and idle days, one button; result toast with freed bytes and a hint that Undo is in Restore/Relocate. Add every new string to all locale files; run `npm run check` in `ui/`.
- `greenc-cli`: `relocate warm-caches [--target D:] [--dry-run] [--json]` (JSON: candidates, skipped with reasons, moved items). On non-Windows it must exit cleanly with a clear "Windows only in this version" message (exit code per existing CLI contract for unsupported/precondition) and a test.

### T6 — Verification (one at a time)
1. `gc-cargo.sh fmt --all` and `fmt --all --check`.
2. `gc-cargo.sh clippy -p greenc-cli -p greenc-core -p greenc-scanner -p greenc-vault -p greenc-relocate -p greenc-platform -p greenc-storage -p greenc-i18n --all-targets -- -D warnings`.
3. `gc-cargo.sh test` for the same crates, all green; report counts.
4. `cd ui` then `npm run check`.
5. `gc-cargo.sh run -q -p greenc-cli -- relocate warm-caches --dry-run --json` (expect the clean non-Windows message) and paste output.
6. `ocr doctor`; if `ocr review` cannot run say so.

### T7 — Report and commits
Commit per task (`feat(relocate): ...`). Last commit: `docs/reports/gc-heat2.md` with changes, test counts, outputs, limits (greenc-app not compiled locally; Windows junction path untested on real NTFS), file list, and a **laptop test checklist** (steps the owner runs on Windows: dry-run list, offload one cache with app closed, verify app still works and junction exists, Undo, offload with app running → skipped). Working tree clean. Do NOT push, bump versions, or touch Phase 3 items.
