# GreenC — Smart Cache Heat Lifecycle (Hot / Warm / Cold)

**Date:** 2026-12-02 (Updated 2026-12-03 with decisions & builder review)
**Status:** Approved by owner 2026-12-03 — delivered in 3 phases (see §1a)
**Target Repo:** `/home/duong/projects/greenc`

---

## 1. Intent & Why

Application caches are not all disposable junk: recently used caches actively speed up browsers, chat apps, and developer toolchains. Deleting them immediately forces apps to rebuild caches from scratch, causing stutter, high CPU/network usage, and re-downloads — while leaving old unused caches on the system drive (`C:` / `/home`) wastes gigabytes.

This design upgrades GreenC's cache lifecycle to a **3-tier Heat Model** (`Hot` / `Warm` / `Cold`) with **cross-platform Warm offloading** (Windows NTFS Junction, Linux & macOS Symlink), **automatic Cold retirement of offloaded caches**, and an **emergency `> 90%` primary-drive safety valve**:

| Heat Tier | Idle Window | Meaning | Action (Fixed Secondary Drive/Mount Available) | Action (Single Drive / No Offload Space) | Emergency Override (Primary Drive `> 90%` & Nowhere to Offload) |
|---|---|---|---|---|---|
| **Hot** | `< 7 days` | Used recently; actively speeds up app | Keep on primary drive (untouched in normal mode & background `guard`) | Keep on primary drive | Last-resort regenerable cache cleanup only if still `> 90%` after Cold + Warm cleanup (NEVER browser profiles/cookies) |
| **Warm** | `7 .. 30 days` | Used within recent weeks; still valuable | **Offload whole cache dir** to fixed secondary drive/mount (`<Target>/GreenC/Relocated/cache_<id>`) via verified copy + Junction/Symlink (tracked in `relocations` DB) | Keep untouched in normal `goal` mode & `guard`; cleanable via manual opt-in (`--include-warm` / UI toggle) or `max_space` | Escalate to clean Warm regenerable caches (LRU-first) to prevent disk exhaustion |
| **Cold** | `>= 30 days` | Unused for a month; stale clutter | **Clean / Delete** (Vault or direct per mode). If already offloaded on secondary drive and now Cold → **Retire** (verify idle, remove link, delete offloaded target, mark `retired` in DB) | **Clean / Delete** (Vault or direct per mode) | **Clean / Delete** first (highest priority) |

---

## 1a. Delivery Phasing & Review Corrections (owner-approved 2026-12-03)

The design ships in **three independently releasable phases**. Each phase must pass `fmt`, `clippy -D warnings`, tests, CI, and a real-laptop check before the next starts. Earlier sections describe the full end state; the phase boundary decides what is built now.

| Phase | Scope | Platforms |
|---|---|---|
| **1 — Heat gating** | §4.1 classifier, §4.2 granularity rules, 30-day Cold default for automatic cleanup, `IncludeWarm` opt-in (CleanupPage toggle, `greenc-cli --include-warm`), `max_space` single-drive fallback = `IncludeWarm`, skip symlinked/junctioned cache roots. **No relocation, no retirement, no emergency mode.** | all |
| **2 — Warm offload (Windows)** | §4.3 allowlist + `TransactionalMover` safety gates + Tier 2b + CleanupPage/CLI offload entry, NTFS Junction only. | Windows |
| **3 — Cross-platform + lifecycle** | Linux/macOS mount-point support, §4.4 Cold retirement, §4.5 emergency pressure mode. | all |

Corrections made after QA review (binding on all phases):
1. **`RelocationStatus::Retired`** must be a real enum variant AND `from_str_loose` must map `"retired"` to it. Today unknown strings fall through to `Done` ([models.rs:309](../../../crates/greenc-core/src/models.rs)), which would make retired rows look active in the UI and health checks.
2. **Emergency mode (>90%) never auto-cleans Hot caches in the background.** `BackgroundGuardian` and `guard run` may escalate only Cold → Warm. Cleaning Hot caches requires an explicit user action (button / CLI flag `--emergency`) with a confirmation that names the apps affected.
3. **Retirement deletes a cache under `<target>/GreenC/Relocated/cache_*` only** and refuses if the directory contains anything outside the recorded cache tree. It is a direct delete (regenerable cache), recorded as a savings event.
4. **Target drive lost** (Phase 2/3): when a `warm_cache_*` relocation reports `TargetOffline`, the UI/CLI must tell the user which app's cache link is broken and offer 1-click Undo/cleanup of the dead link. Never silently delete the link.
5. **`measure_cache_dir_heat` lives in `greenc-vault`** (it needs `detect_atime_reliability` from `greenc-platform`, which depends on `greenc-core`). `greenc-core` holds only the pure types, constants, `classify_age` and the lifted `effective_last_used`.
6. **mtime-heavy reality on Windows:** NTFS often has last-access updates disabled, so an actively used Chrome cache is classified by mtime. This errs toward Hot (safe). Phase 1 reports must print the measured heat of each cache root so the owner can judge on the real laptop.
7. **Decision for Phase 3 (owner delegated the choice, 2026-12-03):** 
   - An offloaded cache idle ≥ 30 days (Cold) is retired (link removed, target deleted) after the idle/lock checks in §4.4.
   - An offloaded cache still in use (Hot/Warm) stays on the secondary drive.
   - When the primary drive is > 90% and no secondary drive/mount can take more: escalate on the primary drive Cold → Warm (LRU-first), automatically, including in the background guard.
   - If the secondary drive itself is > 90% full, retire offloaded Warm caches LRU-first (they are regenerable; the app rebuilds them on the primary drive after the link is removed).
   - Hot caches are only ever cleaned by an explicit user action (`--emergency` / confirmation dialog), never in the background (see correction 2).
   - Every escalation step is written to the report with the reason shown to the user.

---

## 2. Goals, Non-Goals & Anti-Goals

### Goals
1. **Preserve app speed for Hot & Warm apps** by preventing default/background deletion of caches younger than 30 days unless in emergency `> 90%` pressure.
2. **Cross-platform Warm Cache Offloading (Windows, Linux, macOS):** Transparently move Warm allowlisted regenerable cache directories to a fixed secondary drive/mount point using NTFS Junction (Windows) or Symlink (Linux/macOS), tracked in `relocations` DB with live health watch and 1-click Undo.
3. **Full Post-Offload Lifecycle (Cold Retirement):** When an already-offloaded Warm cache on the secondary drive goes unused for `>= 30 days` (becomes Cold), cleanly retire it (remove link + delete offloaded cache + mark DB record `retired`) so stale offloaded caches don't accumulate forever and never trigger false `TargetOffline` alerts.
4. **Emergency `> 90%` Relief:** If the primary drive exceeds `90%` usage and no secondary drive has free space to offload Warm caches, gracefully escalate from Cold → Warm → (last resort) Hot regenerable caches so the system drive never hits 0 bytes free.
5. **User Choice in Both `Make Green Now` and Manual `CleanupPage` / `greenc-cli`:** Expose Warm-cache offload as an explicit option in `CleanupPage` and `greenc-cli` in addition to `Make Green Now` Tier 2b.
6. **Zero Regression on Browser Profile/Cookie Safety:** Strictly enforce `is_protected_browser_user_data_path()` everywhere (scanner, cleaner, guard, mover preflight, retirement, emergency cleanup).

### Non-Goals
- No per-file splitting inside a single Chromium/Electron app cache directory across two drives.
- No silent background junction creation inside the 45-second `BackgroundGuardian` or cron `guard run` (junction creation/swaps execute only on user-triggered `Make Green Now`, `CleanupPage`, or explicit `greenc-cli` commands; background `guard` enforces Cold deletion + Cold retirement of already-offloaded caches + emergency `> 90%` fallback).
- No junctions/symlinks onto removable USB / exFAT / FAT32 / network / tmpfs mounts.
- No auto-promotion of a Warm-offloaded cache back to `C:` if it warms up again (stays on the secondary drive so the user stays in control via 1-click Undo; only Cold retirement removes it). *(Builder call — documented below.)*

### Anti-Goals (Failure Conditions)
- Deleting individual `>= 30d` files inside a **Hot** Chrome or Discord cache directory (corrupting Chromium HTTP cache indices).
- Creating a junction/symlink on a browser user profile root (`User Data`, `Default`, `.config/google-chrome`) or on `~/.cargo` (contains `bin/` + `credentials.toml`) or `~/.ollama/models` (downloaded LLM weights).
- Traversing through an existing cache junction/symlink during `PresetProfiles` cleanup and triggering false `TargetOffline` watchdog alerts.
- Attempting to relocate a Tier 3 parent app folder (`discord`, `Slack`, `Telegram Desktop`) when a child cache (`discord/Cache`) already has an active relocation junction (`CopyTreeOptions { fail_on_reparse: true }` conflict).

---

## 3. Approaches Considered

1. **Approach 1 — Directory-Level Heat Policy + Cross-Platform Warm Offload + Cold Retirement *(Selected)***
   - Uses whole-directory heat gating for `browser_cache` & `chat_media`, atomic sub-unit `>= 30d` eviction for `package_managers`, cross-platform `TransactionalMover` (Windows NTFS + Linux/macOS fixed mounts) for Warm offload, explicit `Retired` lifecycle state for offloaded caches that turn Cold, and `> 90%` emergency escalation when no offload target exists.
   - *Why selected:* Delivers full relief on the primary drive while keeping active apps fast on Windows, Linux, and macOS, with 1-click Undo and automatic cleanup once an offloaded cache becomes truly unused.

2. **Approach 2 — 30-Day Cold Threshold + Dev Tool-Config Only *(Rejected)***
   - Never moves desktop app caches via junctions/symlinks.
   - *Why rejected:* Leaves multi-GB Warm browser/chat caches on the primary drive until day 30 even when a secondary fixed drive/mount is available.

3. **Approach 3 — Silent Background Daemon Auto-Junctions *(Rejected)***
   - Lets the 45-second `BackgroundGuardian` swap cache folders into junctions silently in the background.
   - *Why rejected:* Higher TOCTOU race risk if an app launches mid-swap and surprising silent filesystem changes.

---

## 4. Technical Design

### 4.1 Core Heat Classifier (`greenc-core::cache_heat`, re-exported from `greenc-core`)
- Shared constants & types:
  - `DEFAULT_HOT_CACHE_MAX_DAYS: u64 = 7`
  - `DEFAULT_COLD_CACHE_MIN_DAYS: u64 = 30`
  - `EMERGENCY_PRIMARY_DRIVE_RATIO: f64 = 0.90`
  - `WARM_CACHE_OFFLOAD_MIN_BYTES: u64 = 20 * 1024 * 1024` (`20 MiB`, avoids creating junctions for tiny caches) *(Builder call)*
  - `enum CacheHeat { Hot, Warm, Cold }`
  - `enum CacheCleanAgeMode { ColdOnly, IncludeWarm, EmergencyAll }`
  - `struct CacheHeatPolicy { pub hot_max_days: u64, pub cold_min_days: u64 }` (clamped `1 <= hot_max_days < cold_min_days <= 365`).
- Lift `effective_last_used(meta, now)` (`max(mtime, reliable_atime)`) into `greenc-core` (re-exported by `greenc-vault::cache_units` for backward compatibility) so `greenc-vault`, `greenc-relocate`, `greenc-app`, and `greenc-cli` share identical recency semantics.
- **Directory recency measurement (`measure_cache_dir_heat`):**
  - Walks regular files inside the cache dir (bounded depth, never following symlinks) to compute `(total_bytes, file_count, newest_last_used)` using `effective_last_used()`.
  - If `detect_atime_reliability(dir)` is `Unreliable` (`noatime`), falls back to `mtime`.
  - Unreadable or empty directories default to `CacheHeat::Hot` (safe conservative default).

### 4.2 Granularity Rules: Whole-Directory vs. Atomic Sub-Unit *(Builder Call)*
To avoid both cache-index corruption and stale dev-cache accumulation:
- **`browser_cache` & `chat_media` (Chromium / Electron / Desktop caches):**
  - **Whole cache-directory heat gating.** Before scanning files inside a cache root dir `D`:
    1. If `D` itself is already a symlink or NTFS junction (`is_reparse_point` / `symlink_metadata().is_symlink()`): **SKIP** `D` completely in `PresetProfiles` so cleanup never traverses through an active relocation onto the secondary drive.
    2. Measure `D`'s directory-level heat via `measure_cache_dir_heat(D)`.
    3. Under `ColdOnly` (default): scan `D` ONLY if `heat == Cold` (`>= 30d`).
    4. Under `IncludeWarm`: scan `D` if `heat` is `Cold` or `Warm` (`>= 7d`).
    5. Under `EmergencyAll` (only when primary drive `> 90%` and no offload target available): allow scanning `Hot` regenerable caches too (never browser profiles/cookies).
  - Never delete individual `>= 30d` files inside a Hot or Warm Chromium/Discord cache directory.
- **`package_managers` (Cargo, Gradle, npm, pip, uv, pnpm):**
  - **Keep atomic sub-unit eviction** (`greenc-vault::cache_units`), raising `DEFAULT_DEV_CACHE_MIN_AGE_SECS` to **`30 * 86_400` (30 days)** for `ColdOnly` (and `7 * 86_400` under `IncludeWarm`). Each `.crate`, Gradle transform, npm `index-v5` entry, or pip wheel is an independent atomic unit, so an active developer's 2-month-old stale build artifacts still get cleaned while recent units (`< 30d`) stay fast.
  - Meanwhile, if an entire dev cache root (e.g. `~/.gradle/caches`) has directory-level heat == `Warm` (`7–30d`) and is `>= 20 MiB` and its tool is idle (`DevToolProbe`), it is eligible for Warm offload to the secondary drive.
- **Zalo PC (`ZALO_CACHE_MIN_AGE_SECS`):** *(Builder call)*
  - Keep `ZALO_CACHE_MIN_AGE_SECS = 300s` for explicit manual `greenc zalo clean` / `ZaloCard` clicks, while `make_green_now` Tier 2a and `guard run` pass `30 days` (`DEFAULT_COLD_CACHE_MIN_DAYS * 86_400`) for automatic Cold cache cleanup.

### 4.3 Cross-Platform Relocation & Allowlisted Warm-Cache Catalog (`greenc-relocate`)
- **Cross-Platform Target Volume Refactor (`candidate.rs`, `mover.rs`, `recovery.rs`):**
  - Generalize `MoveOptions` to accept `target_root: Option<PathBuf>` alongside legacy `target_drive: char` (backward-compatible for existing Windows callers & tests).
  - Update `CandidateQualificationEngine::check_target_volume_eligible_path(target_root: &Path, volume_api: &dyn Win32VolumeApi)`:
    - **Windows:** requires `drive_type == DRIVE_FIXED (3)` and `NTFS` (unchanged).
    - **Linux / macOS:** requires a fixed non-system writable mount point (`is_eligible == true`, `!is_system`, `!is_same_volume(source, target_root)`, filesystem in `ext4 | ext3 | btrfs | xfs | zfs | apfs | hfs+`; rejects `vfat`/`exfat`/`fat32`/`tmpfs`/`nfs`/`cifs`/removable).
  - Target folder path: `<target_root>/GreenC/Relocated/cache_<id>` (Windows: `D:\GreenC\Relocated\cache_<id>`, Linux: `/mnt/data/GreenC/Relocated/cache_<id>`, macOS: `/Volumes/Data/GreenC/Relocated/cache_<id>`).
  - Keep `512 MiB` free-space reserve check via `volume_api.get_disk_free_space(target_root)`.
- **Strict Cache-Only Warm Offload Allowlist (`greenc-relocate::warm_cache`):**
  - **Browser caches** (allowlisted cache leaves ONLY, never user profile/cookie dirs):
    - Windows: Chrome / Edge (`Default\Cache`, `Default\Code Cache`, `Default\GPUCache`), Brave (`Default\Cache`), CocCoc (`Default\Cache`).
    - macOS: `~/Library/Caches/{Google/Chrome/Default/Cache, Google/Chrome/Default/Code Cache, Microsoft Edge/Default/Cache, BraveSoftware/Brave-Browser/Default/Cache}`.
    - Linux: `$XDG_CACHE_HOME/{google-chrome/Default/Cache, google-chrome/Default/Code Cache, chromium/Default/Cache, BraveSoftware/Brave-Browser/Default/Cache}`.
    - Associated process checks: `chrome`/`chrome.exe`, `msedge`/`msedge.exe`, `brave`/`brave.exe`, `coccoc`/`browser.exe`, `chromium`.
  - **Chat & Social caches** (regenerable cache subdirs only; excludes Zalo and Windows MSIX `Packages\*`):
    - Windows: `%APPDATA%\{discord, Slack, Microsoft\Teams}\{Cache, Code Cache, GPUCache}`, `%APPDATA%\Telegram Desktop\tdata\user_data\{cache, media_cache}`, `%LOCALAPPDATA%\{DingTalk\Cache, LINE\Cache}`.
    - macOS / Linux: matching paths from `PresetProfiles`.
  - **Dev tool cache-only subdirs** *(Builder call — NEVER `~/.cargo` or `~/.ollama/models`)*:
    - `~/.cargo/registry/cache`, `~/.gradle/caches`, npm `_cacache`, `pip` cache, `uv` cache, `pnpm` store.
    - Wired to `DevToolProbe::detect_busy_tools()`: if the associated dev tool (`Cargo`, `Gradle`, `Npm`, `Pip`) is running or `BusyToolsStatus::Unknown`, skip safely and report as locked.
- **Safety Gates in `TransactionalMover::preflight`:**
  - Add `is_protected_browser_user_data_path(&candidate.source_path)` refusal.
  - Refuse if `source_path` is already a reparse point / symlink (never double-relocate).
  - Preserve existing Zalo refusal, `WindowsApps`/`Packages` refusal, and MSIX AppData refusal (`cfg!(feature = "store")`).
- **Tier 2b ↔ Tier 3 Overlap Protection:**
  - Before Tier 3 selects whole-app relocation candidates (`discord`, `Slack`, `Telegram Desktop`, `DingTalk`, `LINE`) or WOF compaction dirs, query **both** current-run `relocated_paths_done` **and** active `status = "done"` records from `db.list_relocations(Some("done"))`.
  - If any active relocation is a descendant of a Tier 3 parent folder (e.g., `discord/Cache` is already junctioned), Tier 3 skips relocating `discord` so `CopyTreeOptions { fail_on_reparse: true }` never fails.

### 4.4 Post-Offload Lifecycle: Cold Retirement (`greenc-relocate::warm_cache`)
- Add `RelocationStatus::Retired` (`"retired"`) to `greenc-core::models::RelocationStatus` (stored in the existing `relocations.status` TEXT column — no SQLite schema migration required!).
- Identify Warm-cache offloads via `app_id` prefix `"warm_cache_"` (e.g. `warm_cache_chrome_cache`, `warm_cache_discord_cache`, `warm_cache_gradle_caches`).
- **`retire_cold_offloaded_caches(db, reparse_api, proc_probe, dev_tool_probe, lock_probe, policy, now)`:**
  - Queries `db.list_relocations(Some("done"))` filtered to `app_id.starts_with("warm_cache_")`.
  - For each record where `target_path.exists()` and `source_path` still links to `target_path`:
    1. Measure `target_path`'s heat via `measure_cache_dir_heat(&record.target_path, now, policy)`.
    2. If `heat != CacheHeat::Cold` (`< 30 days`): **keep it** (still used!).
    3. If `heat == CacheHeat::Cold` (`>= 30 days` unused):
       - Verify owning process/dev-tool is NOT running and no file inside `target_path` is locked, and `!is_protected_browser_user_data_path(&record.source_path)` and `!is_protected_browser_user_data_path(&record.target_path)`.
       - Remove the junction/symlink at `source_path` (`reparse_api.delete_junction(&record.source_path)`).
       - Remove the offloaded cache directory at `target_path` (`remove_dir_all_safe(&record.target_path)`).
       - Update DB record status to `"retired"` (and record savings event).
       - Because `RecoveryService::check_junction_health` only monitors `status = "done"` records, retired caches never trigger false `TargetOffline` alerts!
  - Runs automatically in `make_green_now` Tier 2a, `greenc-cli guard run`, and `BackgroundGuardian` cycle (when not deferred).

### 4.5 Emergency `> 90%` Primary-Drive Pressure Escalation
- Helper `evaluate_emergency_pressure(used_bytes, total_bytes, has_offload_space) -> bool`:
  - Returns `true` when `(used_bytes as f64 / total_bytes as f64) > 0.90` AND `!has_offload_space` (either no eligible fixed secondary drive/mount exists, or the secondary drive cannot hold the Warm cache while preserving its `512 MiB` reserve).
- Behavior when emergency pressure is active (in `make_green_now`, `BackgroundGuardian`, and `greenc-cli guard run`):
  1. First clean all **Cold (`>= 30d`)** caches & retire Cold offloaded caches.
  2. If primary drive is STILL `> 90%` and no offload target has space: escalate to clean **Warm (`7–30d`)** regenerable caches (LRU-first).
  3. If primary drive is STILL `> 90%`: as a last resort, clean **Hot (`< 7d`)** regenerable caches (LRU-first) — **strictly preserving** `is_protected_browser_user_data_path()`, active locks, busy dev tools, and personal data.
  4. Log/report clearly why Warm/Hot caches were cleaned (e.g., `"Ổ chính đầy > 90% và không còn ổ phụ để chuyển cache ấm — đã dọn khẩn cấp để tránh treo máy"`).

### 4.6 Orchestration Across `Make Green Now`, `CleanupPage`, and `greenc-cli`
1. **`make_green_now` (`crates/greenc-app/src/commands/autopilot.rs`):**
   - **Tier 2a:** Retire Cold offloaded caches + clean Cold caches (`>= 30d`, LRU-first).
   - **Tier 2b:** If `!budget.is_reached(freed_so_far)` and an eligible secondary fixed drive/mount has space (`free >= cache_size + 512 MiB`): offload Warm caches (`7–30d`, `>= 20 MiB`, LRU-first) via `TransactionalMover::relocate_junction_with_file`. Locked/running apps go into `skipped_locked`.
   - **Tier 2c (Emergency / `max_space` fallback):** If primary drive `> 90%` with no offload space (or `sweep_mode == MaxSpace` with single drive), escalate Warm → (only if `> 90%`) Hot regenerable caches.
2. **Manual `CleanupPage` (`crates/greenc-app/src/commands/cleanup.rs` + `ui/src/pages/CleanupPage.svelte`):**
   - Extend `scan_cleanup_candidates` with optional `include_warm: Option<bool>` (default `false` -> `ColdOnly`, `true` -> `IncludeWarm`).
   - Add `scan_warm_cache_offload_candidates` + `offload_warm_caches(candidate_ids, target_root)` Tauri commands so `CleanupPage` displays a clear **"Cache ấm (7–30 ngày) — Chuyển sang ổ phụ giữ liên kết"** card/section when a fixed secondary drive/mount is available, alongside the **"Bao gồm cache ấm (7–30 ngày)"** toggle for manual deletion.
   - Relocated Warm caches automatically show up in **Khôi phục / Di chuyển** with 1-click Undo.
3. **`greenc-cli` (`crates/greenc-cli/src/lib.rs`):**
   - `greenc-cli analyze` & `greenc-cli clean`: default `ColdOnly` (`>= 30d`), plus `--include-warm` flag to include Warm (`7–30d`) caches.
   - `greenc-cli relocate warm-caches [--target <path>] [--dry-run] [--json]`: lists or offloads eligible Warm caches cross-platform (Windows drive / Linux mount / macOS volume), and `greenc-cli guard run` runs Cold cleanup + Cold retirement + `> 90%` emergency fallback automatically.

---

## 5. Engineering & Safety Calls Made (For Your Review)

1. **Whole-directory gating for browser/chat caches vs. atomic sub-unit eviction for dev caches:** Prevents corrupting Chrome/Discord HTTP cache indices by never deleting old files out of a Hot cache folder, while still letting active developers reclaim `>= 30d` stale `.crate`/Gradle/npm units.
2. **Strict cache-only allowlist for Warm dev-cache offload:** Only offloads `~/.cargo/registry/cache`, `~/.gradle/caches`, npm `_cacache`, `pip`/`uv`/`pnpm` caches — **never** `~/.cargo` (contains binaries/credentials) and **never** `~/.ollama/models` (downloaded LLM weights).
3. **`20 MiB` minimum size for Warm offload:** Avoids creating unnecessary junctions/symlinks for tiny `< 20 MiB` cache folders.
4. **No auto-promotion back to `C:` if an offloaded cache warms up:** Once moved to `D:`, it stays there until either the user clicks 1-click Undo or it turns Cold (`>= 30d`) and is cleanly retired.
5. **Zalo manual clean stays responsive (`300s`), automatic Tier 2a / `guard` uses `30 days`:** Clicking "Dọn ngay" directly on ZaloCard still cleans Zalo cache immediately, while automatic sweeps respect the 30-day Cold rule.

---

## 6. Verification Plan
- **Unit tests (`greenc-core`):** `CacheHeatPolicy::classify_age` boundaries (Hot `< 7d`, Warm `7–30d`, Cold `>= 30d`), `effective_last_used`, and `evaluate_emergency_pressure` (`<= 90%` vs `> 90%` with/without offload space).
- **Scanner & Guard tests (`greenc-vault`):**
  - Hot & Warm browser/chat cache dirs are skipped under `ColdOnly`; Cold dirs (`>= 30d`) are collected; symlinked/junctioned cache roots are skipped (no traversal onto `D:`).
  - `package_managers` atomic sub-units honor `30d` Cold default and `7d` under `IncludeWarm`.
  - Emergency `> 90%` escalation cleans Warm (then Hot if still `> 90%`) while NEVER touching browser user profiles/cookies.
- **Cross-platform Relocate & Retirement tests (`greenc-relocate`):**
  - Fixed-volume qualification accepts NTFS on Windows and `ext4`/`btrfs`/`xfs`/`apfs` on Unix, rejecting FAT/exFAT/removable/same-volume.
  - Warm cache discovery classifies Hot/Warm/Cold accurately, enforces `>= 20 MiB`, checks `DevToolProbe` + process locks, and refuses browser user profile roots.
  - End-to-end Warm offload creates working symlink/junction + `relocations` DB row, 1-click Undo restores cleanly, and Tier 3 skips parent app folders with active child cache junctions.
  - Cold retirement removes junction + deletes offloaded target + marks DB status `retired` when idle `>= 30d`, while leaving still-active offloaded caches untouched.
- **CLI contract tests (`greenc-cli`):** `--include-warm`, `relocate warm-caches --dry-run --json`, and `guard run` Cold/retirement behavior.
