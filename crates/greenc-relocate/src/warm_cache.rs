//! Allowlisted Warm-cache catalog and discovery for Windows NTFS Junction offloading (Phase 2).
//!
//! All decision logic (catalog construction, heat gating, threshold filtering, lock/process/dev-tool
//! checks, and LRU-first ordering) is pure/injectable so it compiles and is unit-tested on all OSes.

use crate::autopilot::{overlaps_active_relocation, GoalBudget, LockedAppSummary};
use crate::candidate::{CandidateQualificationEngine, RelocationCandidate};
use crate::mover::{MoveOptions, TransactionalMover};
use crate::verified_copy::{is_meta_reparse_or_symlink, to_extended_io_path};
use chrono::Utc;
use greenc_core::cache_heat::{CacheHeat, CacheHeatPolicy, WARM_CACHE_OFFLOAD_MIN_BYTES};
use greenc_core::config::{is_protected_browser_user_data_path, is_windows_apps_or_packages_path};
use greenc_core::error::GreenCError;
use greenc_core::models::{
    same_windows_path, RelocationHealthStatus, RelocationRecord, RelocationStatus,
    RelocationStrategyKind,
};
use greenc_core::task::TaskControl;
use greenc_platform::dev_tools::{BusyToolsStatus, DevTool, DevToolProbe};
use greenc_platform::traits::{
    FileLockProbe, ProcessServiceProbe, ReparsePointApi, ShellFolderApi, Win32VolumeApi,
};
use greenc_platform::RelocationLock;
use greenc_storage::db::{GreenCDb, SavingsEventInput};
use greenc_vault::{measure_cache_dir_heat, DirHeat};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Prefix for `RelocationCandidate::id` and `RelocationRecord::app_id` of Warm-cache offloads.
pub const WARM_CACHE_APP_ID_PREFIX: &str = "warm_cache_";

const SECS_PER_DAY: u64 = 86_400;

/// Environment root directories used to construct the cross-platform Warm-cache catalog.
///
/// Production code calls [`WarmCacheEnv::from_process_env`]; tests inject temporary directories.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WarmCacheEnv {
    pub local_app_data: Option<PathBuf>,
    pub roaming_app_data: Option<PathBuf>,
    pub user_profile: Option<PathBuf>,
    pub home: Option<PathBuf>,
    pub xdg_cache_home: Option<PathBuf>,
    pub xdg_config_home: Option<PathBuf>,
    pub xdg_data_home: Option<PathBuf>,
}

impl WarmCacheEnv {
    /// Builds [`WarmCacheEnv`] from standard OS environment variables:
    /// - Windows: `LOCALAPPDATA`, `APPDATA`, `USERPROFILE`
    /// - Linux/macOS: `HOME`, `XDG_CACHE_HOME` (fallback `$HOME/.cache`),
    ///   `XDG_CONFIG_HOME` (fallback `$HOME/.config`),
    ///   `XDG_DATA_HOME` (fallback `$HOME/.local/share`)
    ///
    /// Empty/blank values map to `None`.
    pub fn from_process_env() -> Self {
        let non_empty_env = |key: &str| {
            std::env::var(key)
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        if cfg!(windows) {
            Self {
                local_app_data: non_empty_env("LOCALAPPDATA"),
                roaming_app_data: non_empty_env("APPDATA"),
                user_profile: non_empty_env("USERPROFILE"),
                home: None,
                xdg_cache_home: None,
                xdg_config_home: None,
                xdg_data_home: None,
            }
        } else {
            let home = non_empty_env("HOME");
            let xdg_cache_home =
                non_empty_env("XDG_CACHE_HOME").or_else(|| home.as_ref().map(|h| h.join(".cache")));
            let xdg_config_home = non_empty_env("XDG_CONFIG_HOME")
                .or_else(|| home.as_ref().map(|h| h.join(".config")));
            let xdg_data_home = non_empty_env("XDG_DATA_HOME")
                .or_else(|| home.as_ref().map(|h| h.join(".local").join("share")));
            Self {
                local_app_data: None,
                roaming_app_data: None,
                user_profile: None,
                home,
                xdg_cache_home,
                xdg_config_home,
                xdg_data_home,
            }
        }
    }
}

/// Classification of an allowlisted Warm-cache directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WarmCacheKind {
    Browser,
    Chat,
    Dev(DevTool),
}

/// Static allowlist entry describing a regenerable cache leaf eligible for Warm offloading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WarmCacheEntry {
    pub slug: &'static str,
    pub label: String,
    pub kind: WarmCacheKind,
    pub path: PathBuf,
    pub processes: &'static [&'static str],
}

/// Structured reason why a catalog entry was skipped during discovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WarmCacheSkipKind {
    Missing,
    AlreadyLinked,
    ProtectedPath,
    NotADirectory,
    HotInUse,
    ColdForCleanup,
    TooSmall,
    Locked,
    DevToolBusy,
}

/// A catalog entry skipped during Warm-cache discovery, with human-readable explanation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedWarmCache {
    pub slug: String,
    pub label: String,
    pub path: PathBuf,
    pub bytes: u64,
    pub idle_days: Option<u64>,
    pub kind: WarmCacheSkipKind,
    pub processes: Vec<String>,
    pub reason: String,
}

/// An eligible Warm cache directory ready for NTFS Junction offloading.
#[derive(Debug, Clone)]
pub struct WarmCacheCandidate {
    pub candidate: RelocationCandidate,
    pub heat: DirHeat,
    pub processes: Vec<String>,
    pub idle_days: u64,
}

/// Discovery result partitioning eligible Warm caches from skipped entries.
#[derive(Debug, Clone, Default)]
pub struct WarmCacheScan {
    pub candidates: Vec<WarmCacheCandidate>,
    pub skipped: Vec<SkippedWarmCache>,
}

/// Builds the canonical `app_id` / `candidate.id` for a Warm-cache slug (`warm_cache_<slug>`).
pub fn warm_cache_app_id(slug: &str) -> String {
    format!("{WARM_CACHE_APP_ID_PREFIX}{slug}")
}

/// Parses a Windows drive specifier (`"D"`, `"D:"`, `"D:\\"`, `"D:/"`) into an uppercase letter.
pub fn parse_windows_drive_letter(raw: &str) -> Option<char> {
    let bytes = raw.trim().as_bytes();
    let valid = match bytes.len() {
        1 => bytes[0].is_ascii_alphabetic(),
        2 => bytes[0].is_ascii_alphabetic() && bytes[1] == b':',
        3 => {
            bytes[0].is_ascii_alphabetic()
                && bytes[1] == b':'
                && (bytes[2] == b'\\' || bytes[2] == b'/')
        }
        _ => false,
    };
    valid.then(|| (bytes[0] as char).to_ascii_uppercase())
}

/// Validates that `target_drive` is a fixed NTFS volume different from `source_drive`,
/// reusing [`CandidateQualificationEngine::check_target_volume_eligible`].
pub fn validate_warm_cache_target_drive(
    target_drive: char,
    source_drive: char,
    volume_api: &dyn Win32VolumeApi,
) -> greenc_core::error::Result<char> {
    let target = target_drive.to_ascii_uppercase();
    let source = source_drive.to_ascii_uppercase();
    if !target.is_ascii_alphabetic() {
        return Err(GreenCError::PreconditionBlocked {
            operation: "warm_cache_offload".to_string(),
            reason: format!("Ký tự ổ đĩa đích không hợp lệ: '{target_drive}'"),
        });
    }
    if target == source {
        return Err(GreenCError::PreconditionBlocked {
            operation: "warm_cache_offload".to_string(),
            reason: format!(
                "Ổ đĩa đích {target}:\\ trùng với ổ nguồn {source}:\\ — cần chọn ổ phụ cố định NTFS khác"
            ),
        });
    }
    CandidateQualificationEngine::check_target_volume_eligible(target, volume_api)?;
    Ok(target)
}

/// Builds the canonical Windows offload target path `<D>:\GreenC\Relocated\cache_<slug>`.
pub fn warm_cache_target_path(target_drive: char, slug: &str) -> PathBuf {
    PathBuf::from(format!(
        "{}:\\GreenC\\Relocated\\cache_{}",
        target_drive.to_ascii_uppercase(),
        slug
    ))
}

/// Builds the canonical cross-platform offload target path `<target_root>/GreenC/Relocated/cache_<slug>`
/// (or `<D>:\GreenC\Relocated\cache_<slug>` when `target_root` is a Windows drive root).
pub fn warm_cache_target_path_for_root(target_root: &Path, slug: &str) -> PathBuf {
    if let Some(drive) = parse_windows_drive_letter(&target_root.to_string_lossy()) {
        return warm_cache_target_path(drive, slug);
    }
    target_root
        .join("GreenC")
        .join("Relocated")
        .join(format!("cache_{slug}"))
}

/// Parses a target mount/drive specifier (`"D"`, `"D:"`, `"D:\\"`, `"/mnt/data"`, `"/Volumes/Data"`).
pub fn parse_target_root(raw: &str) -> Option<PathBuf> {
    if let Some(drive) = parse_windows_drive_letter(raw) {
        return Some(PathBuf::from(format!("{drive}:\\")));
    }
    greenc_core::models::normalize_drive_root(raw).map(PathBuf::from)
}

/// Validates that `target_root` is an eligible fixed, writable target volume distinct from
/// `source_root` (Windows: FIXED + NTFS; Unix: FIXED + writable + `ext4|ext3|btrfs|xfs|zfs|apfs|hfs+`
/// + different `st_dev`).
pub fn validate_warm_cache_target_root(
    target_root: &Path,
    source_root: &Path,
    volume_api: &dyn Win32VolumeApi,
) -> greenc_core::error::Result<PathBuf> {
    CandidateQualificationEngine::check_target_volume_eligible_for_source(
        source_root,
        target_root,
        volume_api,
    )?;
    Ok(target_root.to_path_buf())
}

/// Looks up the owning process names for a `warm_cache_<slug>` record across Windows, Linux, and
/// macOS catalogs (useful during Undo/Retire).
pub fn warm_cache_processes_for_app_id(app_id: &str) -> Vec<String> {
    let Some(slug) = app_id.strip_prefix(WARM_CACHE_APP_ID_PREFIX) else {
        return Vec::new();
    };
    let all_env = WarmCacheEnv {
        local_app_data: Some(PathBuf::from("L")),
        roaming_app_data: Some(PathBuf::from("R")),
        user_profile: Some(PathBuf::from("U")),
        home: Some(PathBuf::from("/home/u")),
        xdg_cache_home: Some(PathBuf::from("/home/u/.cache")),
        xdg_config_home: Some(PathBuf::from("/home/u/.config")),
        xdg_data_home: Some(PathBuf::from("/home/u/.local/share")),
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for entry in warm_cache_catalog_windows(&all_env)
        .into_iter()
        .chain(warm_cache_catalog_linux(&all_env))
        .chain(warm_cache_catalog_macos(&all_env))
        .filter(|e| e.slug == slug)
    {
        for p in entry.processes {
            if seen.insert(p.to_ascii_lowercase()) {
                out.push((*p).to_string());
            }
        }
    }
    out
}

/// Looks up the [`DevTool`] associated with a `warm_cache_<slug>` record across all OS catalogs.
pub fn warm_cache_dev_tool_for_app_id(app_id: &str) -> Option<DevTool> {
    let slug = app_id.strip_prefix(WARM_CACHE_APP_ID_PREFIX)?;
    let all_env = WarmCacheEnv {
        local_app_data: Some(PathBuf::from("L")),
        roaming_app_data: Some(PathBuf::from("R")),
        user_profile: Some(PathBuf::from("U")),
        home: Some(PathBuf::from("/home/u")),
        xdg_cache_home: Some(PathBuf::from("/home/u/.cache")),
        xdg_config_home: Some(PathBuf::from("/home/u/.config")),
        xdg_data_home: Some(PathBuf::from("/home/u/.local/share")),
    };
    warm_cache_catalog_windows(&all_env)
        .into_iter()
        .chain(warm_cache_catalog_linux(&all_env))
        .chain(warm_cache_catalog_macos(&all_env))
        .find(|e| e.slug == slug)
        .and_then(|e| match e.kind {
            WarmCacheKind::Dev(tool) => Some(tool),
            _ => None,
        })
}

/// Verifies that `path` points strictly to a `<root>/GreenC/Relocated/cache_<slug>` directory
/// (Windows `\` or Unix `/`), with no `.` or `..` traversal components (spec §1a #3).
pub fn is_relocated_warm_cache_target_path(path: &Path) -> bool {
    let raw = path.to_string_lossy();
    let trimmed = raw
        .trim()
        .trim_start_matches(r"\\?\")
        .trim_start_matches(r"\??\");
    let segments: Vec<&str> = trimmed
        .split(['\\', '/'])
        .filter(|s| !s.is_empty())
        .collect();
    if segments.len() < 3 {
        return false;
    }
    if segments.iter().any(|&s| s == "." || s == "..") {
        return false;
    }
    let len = segments.len();
    let greenc_ok = segments[len - 3].eq_ignore_ascii_case("GreenC");
    let relocated_ok = segments[len - 2].eq_ignore_ascii_case("Relocated");
    let leaf = segments[len - 1];
    let leaf_lower = leaf.to_ascii_lowercase();
    let cache_ok = leaf_lower.starts_with("cache_") && leaf.len() > "cache_".len();
    greenc_ok && relocated_ok && cache_ok
}

fn join_segments(base: &std::path::Path, segments: &[&str]) -> PathBuf {
    let mut path = base.to_path_buf();
    for seg in segments {
        path.push(seg);
    }
    path
}

/// Returns the strict Warm-cache allowlist for `env`.
///
/// If Windows env roots (`local_app_data`/`roaming_app_data`/`user_profile`) are populated,
/// returns the Windows catalog (preserving full backward compatibility for Windows callers & tests).
/// Otherwise, if Unix env roots (`home`/`xdg_*`) are populated, returns the macOS catalog on macOS
/// and the Linux catalog on Linux/other Unix.
pub fn warm_cache_catalog(env: &WarmCacheEnv) -> Vec<WarmCacheEntry> {
    if env.local_app_data.is_some()
        || env.roaming_app_data.is_some()
        || env.user_profile.is_some()
    {
        return warm_cache_catalog_windows(env);
    }
    if env.home.is_some()
        || env.xdg_cache_home.is_some()
        || env.xdg_config_home.is_some()
        || env.xdg_data_home.is_some()
    {
        if cfg!(target_os = "macos") {
            return warm_cache_catalog_macos(env);
        }
        return warm_cache_catalog_linux(env);
    }
    Vec::new()
}

/// Returns the strict Windows Warm-cache allowlist for `env`.
///
/// Safety invariants:
/// - Browser entries point ONLY to regenerable cache leaves (`Cache`, `Code Cache`, `GPUCache`),
///   never to `User Data`, `Default`, cookies, or login databases.
/// - Chat entries exclude Zalo and Windows MSIX `Packages\*`.
/// - Dev entries point ONLY to cache subtrees, never `~/.cargo`, `~/.cargo/bin`,
///   `credentials.toml`, or `~/.ollama/models`.
pub fn warm_cache_catalog_windows(env: &WarmCacheEnv) -> Vec<WarmCacheEntry> {
    let mut entries = Vec::new();

    if let Some(ref lad) = env.local_app_data {
        // Browser caches (allowlisted leaves only)
        entries.push(WarmCacheEntry {
            slug: "chrome_cache",
            label: "Google Chrome Cache".to_string(),
            kind: WarmCacheKind::Browser,
            path: join_segments(lad, &["Google", "Chrome", "User Data", "Default", "Cache"]),
            processes: &["chrome.exe"],
        });
        entries.push(WarmCacheEntry {
            slug: "chrome_code_cache",
            label: "Google Chrome Code Cache".to_string(),
            kind: WarmCacheKind::Browser,
            path: join_segments(
                lad,
                &["Google", "Chrome", "User Data", "Default", "Code Cache"],
            ),
            processes: &["chrome.exe"],
        });
        entries.push(WarmCacheEntry {
            slug: "chrome_gpu_cache",
            label: "Google Chrome GPU Cache".to_string(),
            kind: WarmCacheKind::Browser,
            path: join_segments(
                lad,
                &["Google", "Chrome", "User Data", "Default", "GPUCache"],
            ),
            processes: &["chrome.exe"],
        });

        entries.push(WarmCacheEntry {
            slug: "edge_cache",
            label: "Microsoft Edge Cache".to_string(),
            kind: WarmCacheKind::Browser,
            path: join_segments(lad, &["Microsoft", "Edge", "User Data", "Default", "Cache"]),
            processes: &["msedge.exe"],
        });
        entries.push(WarmCacheEntry {
            slug: "edge_code_cache",
            label: "Microsoft Edge Code Cache".to_string(),
            kind: WarmCacheKind::Browser,
            path: join_segments(
                lad,
                &["Microsoft", "Edge", "User Data", "Default", "Code Cache"],
            ),
            processes: &["msedge.exe"],
        });
        entries.push(WarmCacheEntry {
            slug: "edge_gpu_cache",
            label: "Microsoft Edge GPU Cache".to_string(),
            kind: WarmCacheKind::Browser,
            path: join_segments(
                lad,
                &["Microsoft", "Edge", "User Data", "Default", "GPUCache"],
            ),
            processes: &["msedge.exe"],
        });

        entries.push(WarmCacheEntry {
            slug: "brave_cache",
            label: "Brave Browser Cache".to_string(),
            kind: WarmCacheKind::Browser,
            path: join_segments(
                lad,
                &[
                    "BraveSoftware",
                    "Brave-Browser",
                    "User Data",
                    "Default",
                    "Cache",
                ],
            ),
            processes: &["brave.exe"],
        });

        entries.push(WarmCacheEntry {
            slug: "coccoc_cache",
            label: "Cốc Cốc Browser Cache".to_string(),
            kind: WarmCacheKind::Browser,
            path: join_segments(lad, &["CocCoc", "Browser", "User Data", "Default", "Cache"]),
            processes: &["browser.exe"],
        });

        // Chat caches under %LOCALAPPDATA% (no Zalo, no Packages\*)
        entries.push(WarmCacheEntry {
            slug: "dingtalk_cache",
            label: "DingTalk Cache".to_string(),
            kind: WarmCacheKind::Chat,
            path: join_segments(lad, &["DingTalk", "Cache"]),
            processes: &["dingtalk.exe"],
        });
        entries.push(WarmCacheEntry {
            slug: "line_cache",
            label: "LINE Cache".to_string(),
            kind: WarmCacheKind::Chat,
            path: join_segments(lad, &["LINE", "Cache"]),
            processes: &["line.exe"],
        });

        // Dev caches under %LOCALAPPDATA%
        entries.push(WarmCacheEntry {
            slug: "npm_cacache",
            label: "npm Cache".to_string(),
            kind: WarmCacheKind::Dev(DevTool::Npm),
            path: join_segments(lad, &["npm-cache", "_cacache"]),
            processes: &["npm.exe", "node.exe"],
        });
        entries.push(WarmCacheEntry {
            slug: "pip_cache",
            label: "pip Cache".to_string(),
            kind: WarmCacheKind::Dev(DevTool::Pip),
            path: join_segments(lad, &["pip", "Cache"]),
            processes: &["pip.exe", "pip3.exe", "python.exe"],
        });
        entries.push(WarmCacheEntry {
            slug: "uv_cache",
            label: "uv Cache".to_string(),
            kind: WarmCacheKind::Dev(DevTool::Pip),
            path: join_segments(lad, &["uv", "cache"]),
            processes: &["uv.exe"],
        });
        entries.push(WarmCacheEntry {
            slug: "pnpm_store",
            label: "pnpm Store".to_string(),
            kind: WarmCacheKind::Dev(DevTool::Npm),
            path: join_segments(lad, &["pnpm", "store"]),
            processes: &["pnpm.exe", "node.exe"],
        });
    }

    if let Some(ref appdata) = env.roaming_app_data {
        // Chat caches under %APPDATA%
        entries.push(WarmCacheEntry {
            slug: "discord_cache",
            label: "Discord Cache".to_string(),
            kind: WarmCacheKind::Chat,
            path: join_segments(appdata, &["discord", "Cache"]),
            processes: &["discord.exe"],
        });
        entries.push(WarmCacheEntry {
            slug: "discord_code_cache",
            label: "Discord Code Cache".to_string(),
            kind: WarmCacheKind::Chat,
            path: join_segments(appdata, &["discord", "Code Cache"]),
            processes: &["discord.exe"],
        });
        entries.push(WarmCacheEntry {
            slug: "discord_gpu_cache",
            label: "Discord GPU Cache".to_string(),
            kind: WarmCacheKind::Chat,
            path: join_segments(appdata, &["discord", "GPUCache"]),
            processes: &["discord.exe"],
        });

        entries.push(WarmCacheEntry {
            slug: "slack_cache",
            label: "Slack Cache".to_string(),
            kind: WarmCacheKind::Chat,
            path: join_segments(appdata, &["Slack", "Cache"]),
            processes: &["slack.exe"],
        });
        entries.push(WarmCacheEntry {
            slug: "slack_code_cache",
            label: "Slack Code Cache".to_string(),
            kind: WarmCacheKind::Chat,
            path: join_segments(appdata, &["Slack", "Code Cache"]),
            processes: &["slack.exe"],
        });
        entries.push(WarmCacheEntry {
            slug: "slack_gpu_cache",
            label: "Slack GPU Cache".to_string(),
            kind: WarmCacheKind::Chat,
            path: join_segments(appdata, &["Slack", "GPUCache"]),
            processes: &["slack.exe"],
        });

        entries.push(WarmCacheEntry {
            slug: "teams_cache",
            label: "Microsoft Teams Cache".to_string(),
            kind: WarmCacheKind::Chat,
            path: join_segments(appdata, &["Microsoft", "Teams", "Cache"]),
            processes: &["teams.exe", "ms-teams.exe"],
        });
        entries.push(WarmCacheEntry {
            slug: "teams_code_cache",
            label: "Microsoft Teams Code Cache".to_string(),
            kind: WarmCacheKind::Chat,
            path: join_segments(appdata, &["Microsoft", "Teams", "Code Cache"]),
            processes: &["teams.exe", "ms-teams.exe"],
        });
        entries.push(WarmCacheEntry {
            slug: "teams_gpu_cache",
            label: "Microsoft Teams GPU Cache".to_string(),
            kind: WarmCacheKind::Chat,
            path: join_segments(appdata, &["Microsoft", "Teams", "GPUCache"]),
            processes: &["teams.exe", "ms-teams.exe"],
        });

        entries.push(WarmCacheEntry {
            slug: "telegram_cache",
            label: "Telegram Desktop Cache".to_string(),
            kind: WarmCacheKind::Chat,
            path: join_segments(
                appdata,
                &["Telegram Desktop", "tdata", "user_data", "cache"],
            ),
            processes: &["telegram.exe"],
        });
        entries.push(WarmCacheEntry {
            slug: "telegram_media_cache",
            label: "Telegram Desktop Media Cache".to_string(),
            kind: WarmCacheKind::Chat,
            path: join_segments(
                appdata,
                &["Telegram Desktop", "tdata", "user_data", "media_cache"],
            ),
            processes: &["telegram.exe"],
        });
    }

    if let Some(ref profile) = env.user_profile {
        // Dev cache leaves ONLY (never .cargo root, .cargo/bin, credentials.toml, or .ollama/models)
        entries.push(WarmCacheEntry {
            slug: "cargo_registry_cache",
            label: "Cargo Registry Cache".to_string(),
            kind: WarmCacheKind::Dev(DevTool::Cargo),
            path: join_segments(profile, &[".cargo", "registry", "cache"]),
            processes: &["cargo.exe", "rustc.exe"],
        });
        entries.push(WarmCacheEntry {
            slug: "gradle_caches",
            label: "Gradle Caches".to_string(),
            kind: WarmCacheKind::Dev(DevTool::Gradle),
            path: join_segments(profile, &[".gradle", "caches"]),
            processes: &["gradle.exe", "java.exe", "javaw.exe"],
        });
    }

    entries
}

/// Returns the strict Linux Warm-cache allowlist for `env` (`$XDG_CACHE_HOME`/`$HOME/.cache`,
/// `$XDG_CONFIG_HOME`/`$HOME/.config`, `$XDG_DATA_HOME`/`$HOME/.local/share`, `$HOME`).
///
/// Same allowlist philosophy as Windows: regenerable cache leaves only; never profile/cookie
/// directories, Zalo, `~/.cargo`, `~/.cargo/bin`, `credentials.toml`, or `~/.ollama/models`.
pub fn warm_cache_catalog_linux(env: &WarmCacheEnv) -> Vec<WarmCacheEntry> {
    let mut entries = Vec::new();
    let cache_home = env
        .xdg_cache_home
        .clone()
        .or_else(|| env.home.as_ref().map(|h| h.join(".cache")));
    let config_home = env
        .xdg_config_home
        .clone()
        .or_else(|| env.home.as_ref().map(|h| h.join(".config")));
    let data_home = env
        .xdg_data_home
        .clone()
        .or_else(|| env.home.as_ref().map(|h| join_segments(h, &[".local", "share"])));

    if let Some(ref cache) = cache_home {
        // Browser caches (allowlisted leaves under $XDG_CACHE_HOME only)
        entries.push(WarmCacheEntry {
            slug: "chrome_cache",
            label: "Google Chrome Cache".to_string(),
            kind: WarmCacheKind::Browser,
            path: join_segments(cache, &["google-chrome", "Default", "Cache"]),
            processes: &["chrome", "google-chrome"],
        });
        entries.push(WarmCacheEntry {
            slug: "chrome_code_cache",
            label: "Google Chrome Code Cache".to_string(),
            kind: WarmCacheKind::Browser,
            path: join_segments(cache, &["google-chrome", "Default", "Code Cache"]),
            processes: &["chrome", "google-chrome"],
        });
        entries.push(WarmCacheEntry {
            slug: "chromium_cache",
            label: "Chromium Cache".to_string(),
            kind: WarmCacheKind::Browser,
            path: join_segments(cache, &["chromium", "Default", "Cache"]),
            processes: &["chromium", "chromium-browser"],
        });
        entries.push(WarmCacheEntry {
            slug: "brave_cache",
            label: "Brave Browser Cache".to_string(),
            kind: WarmCacheKind::Browser,
            path: join_segments(
                cache,
                &["BraveSoftware", "Brave-Browser", "Default", "Cache"],
            ),
            processes: &["brave", "brave-browser"],
        });

        // Dev caches under $XDG_CACHE_HOME
        entries.push(WarmCacheEntry {
            slug: "pip_cache",
            label: "pip Cache".to_string(),
            kind: WarmCacheKind::Dev(DevTool::Pip),
            path: cache.join("pip"),
            processes: &["pip", "pip3", "python", "python3"],
        });
        entries.push(WarmCacheEntry {
            slug: "uv_cache",
            label: "uv Cache".to_string(),
            kind: WarmCacheKind::Dev(DevTool::Pip),
            path: cache.join("uv"),
            processes: &["uv"],
        });
    }

    if let Some(ref config) = config_home {
        // Chat cache leaves only (never profiles, tokens, or databases)
        entries.push(WarmCacheEntry {
            slug: "discord_cache",
            label: "Discord Cache".to_string(),
            kind: WarmCacheKind::Chat,
            path: join_segments(config, &["discord", "Cache"]),
            processes: &["Discord", "discord"],
        });
        entries.push(WarmCacheEntry {
            slug: "discord_code_cache",
            label: "Discord Code Cache".to_string(),
            kind: WarmCacheKind::Chat,
            path: join_segments(config, &["discord", "Code Cache"]),
            processes: &["Discord", "discord"],
        });
        entries.push(WarmCacheEntry {
            slug: "discord_gpu_cache",
            label: "Discord GPU Cache".to_string(),
            kind: WarmCacheKind::Chat,
            path: join_segments(config, &["discord", "GPUCache"]),
            processes: &["Discord", "discord"],
        });

        entries.push(WarmCacheEntry {
            slug: "slack_cache",
            label: "Slack Cache".to_string(),
            kind: WarmCacheKind::Chat,
            path: join_segments(config, &["Slack", "Cache"]),
            processes: &["Slack", "slack"],
        });
        entries.push(WarmCacheEntry {
            slug: "slack_code_cache",
            label: "Slack Code Cache".to_string(),
            kind: WarmCacheKind::Chat,
            path: join_segments(config, &["Slack", "Code Cache"]),
            processes: &["Slack", "slack"],
        });
        entries.push(WarmCacheEntry {
            slug: "slack_gpu_cache",
            label: "Slack GPU Cache".to_string(),
            kind: WarmCacheKind::Chat,
            path: join_segments(config, &["Slack", "GPUCache"]),
            processes: &["Slack", "slack"],
        });
    }

    if let Some(ref data) = data_home {
        entries.push(WarmCacheEntry {
            slug: "pnpm_store",
            label: "pnpm Store".to_string(),
            kind: WarmCacheKind::Dev(DevTool::Npm),
            path: join_segments(data, &["pnpm", "store"]),
            processes: &["pnpm", "node"],
        });
    }

    if let Some(ref home) = env.home {
        // Dev cache leaves ONLY (never ~/.cargo, ~/.cargo/bin, credentials.toml, ~/.ollama/models)
        entries.push(WarmCacheEntry {
            slug: "cargo_registry_cache",
            label: "Cargo Registry Cache".to_string(),
            kind: WarmCacheKind::Dev(DevTool::Cargo),
            path: join_segments(home, &[".cargo", "registry", "cache"]),
            processes: &["cargo", "rustc"],
        });
        entries.push(WarmCacheEntry {
            slug: "gradle_caches",
            label: "Gradle Caches".to_string(),
            kind: WarmCacheKind::Dev(DevTool::Gradle),
            path: join_segments(home, &[".gradle", "caches"]),
            processes: &["gradle", "java"],
        });
        entries.push(WarmCacheEntry {
            slug: "npm_cacache",
            label: "npm Cache".to_string(),
            kind: WarmCacheKind::Dev(DevTool::Npm),
            path: join_segments(home, &[".npm", "_cacache"]),
            processes: &["npm", "node"],
        });
    }

    entries
}

/// Returns the strict macOS Warm-cache allowlist for `env` (`$HOME/Library/Caches`,
/// `$HOME/Library/Application Support`, `$HOME`).
///
/// Same allowlist philosophy as Windows/Linux: regenerable cache leaves only; never profile/cookie
/// directories, Zalo, `~/.cargo`, `~/.cargo/bin`, `credentials.toml`, or `~/.ollama/models`.
pub fn warm_cache_catalog_macos(env: &WarmCacheEnv) -> Vec<WarmCacheEntry> {
    let mut entries = Vec::new();
    let Some(ref home) = env.home else {
        return entries;
    };

    let caches = join_segments(home, &["Library", "Caches"]);
    let app_support = join_segments(home, &["Library", "Application Support"]);

    // Browser caches under ~/Library/Caches
    entries.push(WarmCacheEntry {
        slug: "chrome_cache",
        label: "Google Chrome Cache".to_string(),
        kind: WarmCacheKind::Browser,
        path: join_segments(&caches, &["Google", "Chrome", "Default", "Cache"]),
        processes: &["Google Chrome", "chrome"],
    });
    entries.push(WarmCacheEntry {
        slug: "chrome_code_cache",
        label: "Google Chrome Code Cache".to_string(),
        kind: WarmCacheKind::Browser,
        path: join_segments(&caches, &["Google", "Chrome", "Default", "Code Cache"]),
        processes: &["Google Chrome", "chrome"],
    });
    entries.push(WarmCacheEntry {
        slug: "edge_cache",
        label: "Microsoft Edge Cache".to_string(),
        kind: WarmCacheKind::Browser,
        path: join_segments(&caches, &["Microsoft Edge", "Default", "Cache"]),
        processes: &["Microsoft Edge", "msedge"],
    });
    entries.push(WarmCacheEntry {
        slug: "brave_cache",
        label: "Brave Browser Cache".to_string(),
        kind: WarmCacheKind::Browser,
        path: join_segments(
            &caches,
            &["BraveSoftware", "Brave-Browser", "Default", "Cache"],
        ),
        processes: &["Brave Browser", "brave"],
    });

    // Chat cache leaves under ~/Library/Application Support
    entries.push(WarmCacheEntry {
        slug: "discord_cache",
        label: "Discord Cache".to_string(),
        kind: WarmCacheKind::Chat,
        path: join_segments(&app_support, &["discord", "Cache"]),
        processes: &["Discord", "discord"],
    });
    entries.push(WarmCacheEntry {
        slug: "discord_code_cache",
        label: "Discord Code Cache".to_string(),
        kind: WarmCacheKind::Chat,
        path: join_segments(&app_support, &["discord", "Code Cache"]),
        processes: &["Discord", "discord"],
    });
    entries.push(WarmCacheEntry {
        slug: "discord_gpu_cache",
        label: "Discord GPU Cache".to_string(),
        kind: WarmCacheKind::Chat,
        path: join_segments(&app_support, &["discord", "GPUCache"]),
        processes: &["Discord", "discord"],
    });
    entries.push(WarmCacheEntry {
        slug: "slack_cache",
        label: "Slack Cache".to_string(),
        kind: WarmCacheKind::Chat,
        path: join_segments(&app_support, &["Slack", "Cache"]),
        processes: &["Slack", "slack"],
    });
    entries.push(WarmCacheEntry {
        slug: "slack_code_cache",
        label: "Slack Code Cache".to_string(),
        kind: WarmCacheKind::Chat,
        path: join_segments(&app_support, &["Slack", "Code Cache"]),
        processes: &["Slack", "slack"],
    });
    entries.push(WarmCacheEntry {
        slug: "slack_gpu_cache",
        label: "Slack GPU Cache".to_string(),
        kind: WarmCacheKind::Chat,
        path: join_segments(&app_support, &["Slack", "GPUCache"]),
        processes: &["Slack", "slack"],
    });

    // Dev cache leaves only
    entries.push(WarmCacheEntry {
        slug: "cargo_registry_cache",
        label: "Cargo Registry Cache".to_string(),
        kind: WarmCacheKind::Dev(DevTool::Cargo),
        path: join_segments(home, &[".cargo", "registry", "cache"]),
        processes: &["cargo", "rustc"],
    });
    entries.push(WarmCacheEntry {
        slug: "gradle_caches",
        label: "Gradle Caches".to_string(),
        kind: WarmCacheKind::Dev(DevTool::Gradle),
        path: join_segments(home, &[".gradle", "caches"]),
        processes: &["gradle", "java"],
    });
    entries.push(WarmCacheEntry {
        slug: "npm_cacache",
        label: "npm Cache".to_string(),
        kind: WarmCacheKind::Dev(DevTool::Npm),
        path: join_segments(home, &[".npm", "_cacache"]),
        processes: &["npm", "node"],
    });
    entries.push(WarmCacheEntry {
        slug: "pip_cache",
        label: "pip Cache".to_string(),
        kind: WarmCacheKind::Dev(DevTool::Pip),
        path: caches.join("pip"),
        processes: &["pip", "pip3", "python3"],
    });
    entries.push(WarmCacheEntry {
        slug: "uv_cache",
        label: "uv Cache".to_string(),
        kind: WarmCacheKind::Dev(DevTool::Pip),
        path: caches.join("uv"),
        processes: &["uv"],
    });
    entries.push(WarmCacheEntry {
        slug: "pnpm_store",
        label: "pnpm Store".to_string(),
        kind: WarmCacheKind::Dev(DevTool::Npm),
        path: join_segments(home, &["Library", "pnpm", "store"]),
        processes: &["pnpm", "node"],
    });

    entries
}

/// Discovers eligible Warm cache directories from the standard allowlist catalog targeting a
/// Windows drive letter.
pub fn discover_warm_cache_candidates(
    env: &WarmCacheEnv,
    target_drive: char,
    policy: &CacheHeatPolicy,
    now: SystemTime,
    ctrl: &TaskControl,
    reparse_api: &dyn ReparsePointApi,
    lock_probe: &dyn FileLockProbe,
    proc_probe: &dyn ProcessServiceProbe,
    dev_probe: &dyn DevToolProbe,
) -> WarmCacheScan {
    let entries = warm_cache_catalog(env);
    discover_warm_cache_entries(
        &entries,
        target_drive,
        policy,
        now,
        ctrl,
        reparse_api,
        lock_probe,
        proc_probe,
        dev_probe,
    )
}

/// Discovers eligible Warm cache directories from the standard allowlist catalog targeting any
/// cross-platform mount or Windows drive root (`D:\`, `/mnt/data`, `/Volumes/Data`).
pub fn discover_warm_cache_candidates_for_root(
    env: &WarmCacheEnv,
    target_root: &Path,
    policy: &CacheHeatPolicy,
    now: SystemTime,
    ctrl: &TaskControl,
    reparse_api: &dyn ReparsePointApi,
    lock_probe: &dyn FileLockProbe,
    proc_probe: &dyn ProcessServiceProbe,
    dev_probe: &dyn DevToolProbe,
) -> WarmCacheScan {
    let entries = warm_cache_catalog(env);
    discover_warm_cache_entries_for_root(
        &entries,
        target_root,
        policy,
        now,
        ctrl,
        reparse_api,
        lock_probe,
        proc_probe,
        dev_probe,
    )
}

/// Discovers eligible Warm cache directories from an explicit slice of [`WarmCacheEntry`] items
/// targeting a Windows drive letter.
pub fn discover_warm_cache_entries(
    entries: &[WarmCacheEntry],
    target_drive: char,
    policy: &CacheHeatPolicy,
    now: SystemTime,
    ctrl: &TaskControl,
    reparse_api: &dyn ReparsePointApi,
    lock_probe: &dyn FileLockProbe,
    proc_probe: &dyn ProcessServiceProbe,
    dev_probe: &dyn DevToolProbe,
) -> WarmCacheScan {
    let root = PathBuf::from(format!("{}:\\", target_drive.to_ascii_uppercase()));
    discover_warm_cache_entries_for_root(
        entries,
        &root,
        policy,
        now,
        ctrl,
        reparse_api,
        lock_probe,
        proc_probe,
        dev_probe,
    )
}

/// Discovers eligible Warm cache directories from an explicit slice of [`WarmCacheEntry`] items
/// targeting any cross-platform mount or Windows drive root.
///
/// Results are sorted LRU-first (oldest `newest_last_used` first, largest `total_bytes` first on ties).
pub fn discover_warm_cache_entries_for_root(
    entries: &[WarmCacheEntry],
    target_root: &Path,
    policy: &CacheHeatPolicy,
    now: SystemTime,
    ctrl: &TaskControl,
    reparse_api: &dyn ReparsePointApi,
    lock_probe: &dyn FileLockProbe,
    proc_probe: &dyn ProcessServiceProbe,
    dev_probe: &dyn DevToolProbe,
) -> WarmCacheScan {
    let mut candidates = Vec::new();
    let mut skipped = Vec::new();

    // Probe busy dev tools once only if the catalog contains any Dev entries.
    let busy_dev_tools: Option<BusyToolsStatus> = entries
        .iter()
        .any(|e| matches!(e.kind, WarmCacheKind::Dev(_)))
        .then(|| dev_probe.detect_busy_tools());

    for entry in entries {
        if ctrl.is_cancelled() {
            break;
        }

        // 1. Strict browser profile / WindowsApps / Packages protection
        if is_protected_browser_user_data_path(&entry.path)
            || is_windows_apps_or_packages_path(&entry.path)
        {
            skipped.push(SkippedWarmCache {
                slug: entry.slug.to_string(),
                label: entry.label.clone(),
                path: entry.path.clone(),
                bytes: 0,
                idle_days: None,
                kind: WarmCacheSkipKind::ProtectedPath,
                processes: Vec::new(),
                reason: "Đường dẫn hồ sơ trình duyệt hoặc vùng hệ thống được bảo vệ".to_string(),
            });
            continue;
        }

        // 2. Existing symlink / NTFS junction check (never double-relocate)
        let symlink_meta = std::fs::symlink_metadata(&entry.path);
        let is_mock_or_native_reparse = reparse_api.is_reparse_point(&entry.path);
        if is_mock_or_native_reparse
            || symlink_meta
                .as_ref()
                .is_ok_and(|m| m.file_type().is_symlink())
        {
            skipped.push(SkippedWarmCache {
                slug: entry.slug.to_string(),
                label: entry.label.clone(),
                path: entry.path.clone(),
                bytes: 0,
                idle_days: None,
                kind: WarmCacheSkipKind::AlreadyLinked,
                processes: Vec::new(),
                reason: "Đã là liên kết (symlink/junction), bỏ qua để tránh chuyển lồng"
                    .to_string(),
            });
            continue;
        }

        // 3. Missing path check
        let meta = match symlink_meta {
            Ok(m) => m,
            Err(_) => {
                skipped.push(SkippedWarmCache {
                    slug: entry.slug.to_string(),
                    label: entry.label.clone(),
                    path: entry.path.clone(),
                    bytes: 0,
                    idle_days: None,
                    kind: WarmCacheSkipKind::Missing,
                    processes: Vec::new(),
                    reason: "Thư mục cache không tồn tại".to_string(),
                });
                continue;
            }
        };

        if !meta.is_dir() {
            skipped.push(SkippedWarmCache {
                slug: entry.slug.to_string(),
                label: entry.label.clone(),
                path: entry.path.clone(),
                bytes: 0,
                idle_days: None,
                kind: WarmCacheSkipKind::NotADirectory,
                processes: Vec::new(),
                reason: "Đường dẫn không phải thư mục hợp lệ".to_string(),
            });
            continue;
        }

        // 4. Measure directory-level heat
        let heat = measure_cache_dir_heat(&entry.path, policy, now, ctrl);
        if heat.is_link {
            skipped.push(SkippedWarmCache {
                slug: entry.slug.to_string(),
                label: entry.label.clone(),
                path: entry.path.clone(),
                bytes: 0,
                idle_days: None,
                kind: WarmCacheSkipKind::AlreadyLinked,
                processes: Vec::new(),
                reason: "Đã là liên kết (symlink/junction), bỏ qua để tránh chuyển lồng"
                    .to_string(),
            });
            continue;
        }

        let idle_days = heat
            .newest_last_used
            .and_then(|t| now.duration_since(t).ok())
            .map(|d| d.as_secs() / SECS_PER_DAY);

        match heat.heat {
            CacheHeat::Hot => {
                skipped.push(SkippedWarmCache {
                    slug: entry.slug.to_string(),
                    label: entry.label.clone(),
                    path: entry.path.clone(),
                    bytes: heat.total_bytes,
                    idle_days,
                    kind: WarmCacheSkipKind::HotInUse,
                    processes: Vec::new(),
                    reason: "Cache đang dùng (Hot < 7 ngày)".to_string(),
                });
                continue;
            }
            CacheHeat::Cold => {
                skipped.push(SkippedWarmCache {
                    slug: entry.slug.to_string(),
                    label: entry.label.clone(),
                    path: entry.path.clone(),
                    bytes: heat.total_bytes,
                    idle_days,
                    kind: WarmCacheSkipKind::ColdForCleanup,
                    processes: Vec::new(),
                    reason: "Cache nguội (Cold ≥ 30 ngày) — để bước dọn dẹp xử lý".to_string(),
                });
                continue;
            }
            CacheHeat::Warm => {}
        }

        // 5. Minimum size threshold (20 MiB)
        if heat.total_bytes < WARM_CACHE_OFFLOAD_MIN_BYTES {
            skipped.push(SkippedWarmCache {
                slug: entry.slug.to_string(),
                label: entry.label.clone(),
                path: entry.path.clone(),
                bytes: heat.total_bytes,
                idle_days,
                kind: WarmCacheSkipKind::TooSmall,
                processes: Vec::new(),
                reason: format!(
                    "Dung lượng nhỏ hơn ngưỡng tối thiểu {} MiB",
                    WARM_CACHE_OFFLOAD_MIN_BYTES / (1024 * 1024)
                ),
            });
            continue;
        }

        // 6. Dev tool busy / Unknown probe check (fail-safe)
        if let WarmCacheKind::Dev(tool) = entry.kind {
            match busy_dev_tools.as_ref() {
                Some(BusyToolsStatus::Unknown { reason }) => {
                    skipped.push(SkippedWarmCache {
                        slug: entry.slug.to_string(),
                        label: entry.label.clone(),
                        path: entry.path.clone(),
                        bytes: heat.total_bytes,
                        idle_days,
                        kind: WarmCacheSkipKind::DevToolBusy,
                        processes: entry.processes.iter().map(|s| (*s).to_string()).collect(),
                        reason: format!(
                            "Không xác định được trạng thái công cụ lập trình (an toàn bỏ qua): {reason}"
                        ),
                    });
                    continue;
                }
                Some(BusyToolsStatus::Known(busy_set)) if busy_set.contains(&tool) => {
                    skipped.push(SkippedWarmCache {
                        slug: entry.slug.to_string(),
                        label: entry.label.clone(),
                        path: entry.path.clone(),
                        bytes: heat.total_bytes,
                        idle_days,
                        kind: WarmCacheSkipKind::DevToolBusy,
                        processes: entry.processes.iter().map(|s| (*s).to_string()).collect(),
                        reason: format!(
                            "Công cụ {} đang chạy nên tạm bỏ qua",
                            tool.display_name_vi()
                        ),
                    });
                    continue;
                }
                _ => {}
            }
        }

        // 7. Owning process running or directory/file locked
        let running_procs: Vec<String> = entry
            .processes
            .iter()
            .filter(|proc_name| proc_probe.is_process_running(&proc_name.to_lowercase()))
            .map(|s| (*s).to_string())
            .collect();
        let dir_locked = CandidateQualificationEngine::is_path_locked(&entry.path, lock_probe);

        if !running_procs.is_empty() || dir_locked {
            let reason = if !running_procs.is_empty() {
                format!(
                    "Cần đóng {} trước khi chuyển cache",
                    running_procs.join(", ")
                )
            } else {
                format!("{} đang bị khóa bởi ứng dụng khác", entry.label)
            };
            skipped.push(SkippedWarmCache {
                slug: entry.slug.to_string(),
                label: entry.label.clone(),
                path: entry.path.clone(),
                bytes: heat.total_bytes,
                idle_days,
                kind: WarmCacheSkipKind::Locked,
                processes: if !running_procs.is_empty() {
                    running_procs
                } else {
                    entry.processes.iter().map(|s| (*s).to_string()).collect()
                },
                reason,
            });
            continue;
        }

        let processes: Vec<String> = entry.processes.iter().map(|s| (*s).to_string()).collect();
        let how_desc = if cfg!(windows) {
            "Chuyển cache ấm sang ổ phụ bằng liên kết NTFS Junction (hoàn tác 1 chạm)"
        } else {
            "Chuyển cache ấm sang phân vùng phụ bằng liên kết thư mục symlink (hoàn tác 1 chạm)"
        };
        let candidate = RelocationCandidate {
            id: warm_cache_app_id(entry.slug),
            name: entry.label.clone(),
            strategy: RelocationStrategyKind::Junction,
            source_path: entry.path.clone(),
            default_target_path: warm_cache_target_path_for_root(target_root, entry.slug),
            size_bytes: heat.total_bytes,
            file_count: heat.file_count,
            is_locked: false,
            locked_processes: processes.clone(),
            how_description: how_desc.to_string(),
            is_advanced: false,
            is_eligible: true,
            ineligible_reason: None,
        };

        candidates.push(WarmCacheCandidate {
            candidate,
            heat,
            processes,
            idle_days: idle_days.unwrap_or(0),
        });
    }

    // Sort LRU-first: oldest newest_last_used ascending, then larger total_bytes descending.
    candidates.sort_by(|a, b| {
        let ts_a = a
            .heat
            .newest_last_used
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let ts_b = b
            .heat
            .newest_last_used
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        ts_a.cmp(&ts_b)
            .then_with(|| b.heat.total_bytes.cmp(&a.heat.total_bytes))
            .then_with(|| a.candidate.id.cmp(&b.candidate.id))
    });

    WarmCacheScan {
        candidates,
        skipped,
    }
}

/// Summary of a single Warm cache successfully offloaded behind an NTFS Junction.
#[derive(Debug, Clone)]
pub struct WarmCacheMovedItem {
    pub record: RelocationRecord,
    pub candidate_id: String,
    pub label: String,
    pub source_path: PathBuf,
    pub target_path: PathBuf,
    pub bytes_moved: u64,
}

/// Aggregated outcome of a Warm-cache offload run (Tier 2b, CleanupPage, or CLI).
#[derive(Debug, Clone, Default)]
pub struct WarmCacheOffloadReport {
    pub moved: Vec<WarmCacheMovedItem>,
    pub skipped_locked: Vec<LockedAppSummary>,
    pub warnings: Vec<String>,
    pub total_moved_bytes: u64,
}

/// Relocates Warm cache candidates LRU-first using [`TransactionalMover::relocate_junction_with_file`],
/// filtering out any candidate overlapping `active_relocation_paths`, stopping early when `budget`
/// is reached (in `Goal` mode), and surfacing locked/running apps as `skipped_locked`.
#[allow(clippy::too_many_arguments)]
pub fn execute_warm_cache_offload<F>(
    scan: WarmCacheScan,
    active_relocation_paths: &[PathBuf],
    target_drive: char,
    budget: Option<&GoalBudget>,
    initial_freed_bytes: u64,
    db: &GreenCDb,
    volume_api: &dyn Win32VolumeApi,
    reparse_api: &dyn ReparsePointApi,
    proc_probe: &dyn ProcessServiceProbe,
    shell_api: &dyn ShellFolderApi,
    ctrl: &TaskControl,
    on_progress: F,
) -> WarmCacheOffloadReport
where
    F: FnMut(usize, usize, &WarmCacheCandidate, u64, u64, &str),
{
    execute_warm_cache_offload_inner(
        scan,
        active_relocation_paths,
        target_drive,
        None,
        budget,
        initial_freed_bytes,
        db,
        volume_api,
        reparse_api,
        proc_probe,
        shell_api,
        ctrl,
        on_progress,
    )
}

/// Cross-platform Warm-cache offload executor targeting any eligible mount or Windows drive root
/// (`D:\`, `/mnt/data`, `/Volumes/Data`) via [`MoveOptions::target_root`].
#[allow(clippy::too_many_arguments)]
pub fn execute_warm_cache_offload_to_root<F>(
    scan: WarmCacheScan,
    active_relocation_paths: &[PathBuf],
    target_root: &Path,
    budget: Option<&GoalBudget>,
    initial_freed_bytes: u64,
    db: &GreenCDb,
    volume_api: &dyn Win32VolumeApi,
    reparse_api: &dyn ReparsePointApi,
    proc_probe: &dyn ProcessServiceProbe,
    shell_api: &dyn ShellFolderApi,
    ctrl: &TaskControl,
    on_progress: F,
) -> WarmCacheOffloadReport
where
    F: FnMut(usize, usize, &WarmCacheCandidate, u64, u64, &str),
{
    let target_drive = parse_windows_drive_letter(&target_root.to_string_lossy()).unwrap_or('D');
    execute_warm_cache_offload_inner(
        scan,
        active_relocation_paths,
        target_drive,
        Some(target_root.to_path_buf()),
        budget,
        initial_freed_bytes,
        db,
        volume_api,
        reparse_api,
        proc_probe,
        shell_api,
        ctrl,
        on_progress,
    )
}

#[allow(clippy::too_many_arguments)]
fn execute_warm_cache_offload_inner<F>(
    scan: WarmCacheScan,
    active_relocation_paths: &[PathBuf],
    target_drive: char,
    target_root: Option<PathBuf>,
    budget: Option<&GoalBudget>,
    initial_freed_bytes: u64,
    db: &GreenCDb,
    volume_api: &dyn Win32VolumeApi,
    reparse_api: &dyn ReparsePointApi,
    proc_probe: &dyn ProcessServiceProbe,
    shell_api: &dyn ShellFolderApi,
    ctrl: &TaskControl,
    mut on_progress: F,
) -> WarmCacheOffloadReport
where
    F: FnMut(usize, usize, &WarmCacheCandidate, u64, u64, &str),
{
    let mut report = WarmCacheOffloadReport::default();

    for skipped in scan.skipped {
        if matches!(
            skipped.kind,
            WarmCacheSkipKind::Locked | WarmCacheSkipKind::DevToolBusy
        ) {
            report.skipped_locked.push(LockedAppSummary {
                app_id: warm_cache_app_id(&skipped.slug),
                app_name: skipped.label,
                size_bytes: skipped.bytes,
                process_names: skipped.processes,
                reason: skipped.reason,
            });
        }
    }

    let mut active_paths: Vec<PathBuf> = active_relocation_paths.to_vec();
    let eligible: Vec<WarmCacheCandidate> = scan
        .candidates
        .into_iter()
        .filter(|item| !overlaps_active_relocation(&item.candidate.source_path, &active_paths))
        .collect();

    let total_items = eligible.len();
    let mut freed_so_far = initial_freed_bytes;

    for (idx, item) in eligible.into_iter().enumerate() {
        if ctrl.is_cancelled() || budget.is_some_and(|b| b.is_reached(freed_so_far)) {
            break;
        }
        if overlaps_active_relocation(&item.candidate.source_path, &active_paths) {
            continue;
        }

        let res = TransactionalMover::relocate_junction_with_file(
            &item.candidate,
            MoveOptions {
                target_drive,
                target_root: target_root.clone(),
                custom_target_path: None,
            },
            db,
            volume_api,
            reparse_api,
            proc_probe,
            shell_api,
            ctrl,
            |done_b, done_f, rel_file| {
                on_progress(idx + 1, total_items, &item, done_b, done_f, rel_file);
            },
        );

        match res {
            Ok(rec) => {
                let bytes = rec.size_bytes;
                active_paths.push(item.candidate.source_path.clone());
                freed_so_far = freed_so_far.saturating_add(bytes);
                report.total_moved_bytes = report.total_moved_bytes.saturating_add(bytes);
                report.moved.push(WarmCacheMovedItem {
                    candidate_id: item.candidate.id,
                    label: item.candidate.name,
                    source_path: item.candidate.source_path,
                    target_path: rec.target_path.clone(),
                    bytes_moved: bytes,
                    record: rec,
                });
            }
            Err(GreenCError::FileLocked { reason, .. }) => {
                report.skipped_locked.push(LockedAppSummary {
                    app_id: item.candidate.id,
                    app_name: item.candidate.name,
                    size_bytes: item.candidate.size_bytes,
                    process_names: item.processes,
                    reason,
                });
            }
            Err(e) => {
                report.warnings.push(format!(
                    "Bỏ qua chuyển cache ấm {}: {e}",
                    item.candidate.name
                ));
            }
        }
    }

    report
}

// ==========================================
// Phase 3: Cold / Secondary-Pressure Retirement of Offloaded Caches (spec §1a #3, #4, #7; §4.4)
// ==========================================

/// Controls which offloaded cache heat tiers are eligible for retirement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetirementHeatFilter {
    /// Normal automatic lifecycle: retire ONLY `CacheHeat::Cold` (>= 30 days idle).
    ColdOnly,
    /// Secondary drive > 90% pressure relief: retire `Cold` and `Warm` caches LRU-first
    /// (never `Hot`).
    WarmAndColdLru,
}

/// Structured reason why an offloaded cache relocation record was skipped during retirement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RetirementSkipKind {
    ProtectedPath,
    OutsideRelocatedTree,
    TargetMissing,
    LinkInvalid,
    ContainsNestedLink,
    ProcessRunning,
    DevToolBusy,
    FileLocked,
    LinkRemoveFailed,
    DeleteFailedNeedsReview,
}

/// Pure decision produced by [`decide_offloaded_cache_retirement`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetirementDecision {
    Retire {
        bytes: u64,
        idle_days: u64,
        heat: CacheHeat,
        newest_last_used: Option<SystemTime>,
    },
    Keep {
        heat: CacheHeat,
        bytes: u64,
        idle_days: Option<u64>,
        reason: String,
    },
    Skip {
        kind: RetirementSkipKind,
        reason: String,
    },
}

/// An offloaded cache that was retired (or would be retired in dry-run mode).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetiredCacheItem {
    pub record_id: i64,
    pub app_id: String,
    pub app_name: String,
    pub source_path: PathBuf,
    pub target_path: PathBuf,
    pub bytes_freed: u64,
    pub idle_days: u64,
    pub heat: CacheHeat,
    pub dry_run: bool,
}

/// An offloaded cache intentionally kept because it is still active (`Hot`/`Warm`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptOffloadedCache {
    pub record_id: i64,
    pub app_id: String,
    pub app_name: String,
    pub target_path: PathBuf,
    pub heat: CacheHeat,
    pub bytes: u64,
    pub idle_days: Option<u64>,
    pub reason: String,
}

/// An offloaded cache skipped during retirement, with a structured reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedRetirement {
    pub record_id: i64,
    pub app_id: String,
    pub app_name: String,
    pub source_path: PathBuf,
    pub target_path: PathBuf,
    pub kind: RetirementSkipKind,
    pub reason: String,
}

/// Aggregated report returned by [`retire_cold_offloaded_caches`] and
/// [`retire_offloaded_caches_with_filter`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RetirementReport {
    pub retired: Vec<RetiredCacheItem>,
    pub kept: Vec<KeptOffloadedCache>,
    pub skipped_with_reason: Vec<SkippedRetirement>,
    pub total_reclaimed_bytes: u64,
}

/// Fail-closed check: returns `true` if `root` contains any nested symlink/reparse point or
/// cannot be read, ensuring retirement never traverses outside the recorded cache tree.
fn contains_nested_reparse_or_symlink(root: &Path) -> bool {
    const MAX_DEPTH: usize = 64;
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = fs::read_dir(to_extended_io_path(&dir)) else {
            return true;
        };
        for entry in entries {
            let Ok(entry) = entry else {
                return true;
            };
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(to_extended_io_path(&path)) else {
                return true;
            };
            if is_meta_reparse_or_symlink(&meta) {
                return true;
            }
            if meta.is_dir() && depth < MAX_DEPTH {
                stack.push((path, depth + 1));
            }
        }
    }
    false
}

/// Strictly deletes a directory tree without following symlinks, returning the first I/O error
/// encountered instead of silently ignoring failures.
fn remove_dir_all_strict(path: &Path) -> std::io::Result<()> {
    let io_path = to_extended_io_path(path);
    let meta = fs::symlink_metadata(&io_path)?;
    if is_meta_reparse_or_symlink(&meta) || !meta.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "target path is not a regular directory",
        ));
    }
    for entry in fs::read_dir(&io_path)? {
        let entry = entry?;
        let child = entry.path();
        let child_io = to_extended_io_path(&child);
        let child_meta = fs::symlink_metadata(&child_io)?;
        if is_meta_reparse_or_symlink(&child_meta) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("refusing to follow nested link {}", child.display()),
            ));
        }
        if child_meta.is_dir() {
            remove_dir_all_strict(&child)?;
        } else {
            fs::remove_file(&child_io)?;
        }
    }
    fs::remove_dir(&io_path)
}

fn drive_letter_for_savings(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let clean = raw.trim_start_matches(r"\\?\");
    let bytes = clean.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return (bytes[0] as char).to_ascii_uppercase().to_string();
    }
    "/".to_string()
}

/// Pure decision core evaluating whether a single offloaded `warm_cache_*` relocation record
/// should be retired, kept, or skipped with a structured reason.
#[allow(clippy::too_many_arguments)]
pub fn decide_offloaded_cache_retirement(
    record: &RelocationRecord,
    reparse_api: &dyn ReparsePointApi,
    proc_probe: &dyn ProcessServiceProbe,
    busy_dev_tools: Option<&BusyToolsStatus>,
    lock_probe: &dyn FileLockProbe,
    policy: &CacheHeatPolicy,
    filter: RetirementHeatFilter,
    now: SystemTime,
    ctrl: &TaskControl,
) -> RetirementDecision {
    // 1. Browser profile/cookie & WindowsApps/Packages protection on BOTH source and target.
    if is_protected_browser_user_data_path(&record.source_path)
        || is_protected_browser_user_data_path(&record.target_path)
        || is_windows_apps_or_packages_path(&record.source_path)
        || is_windows_apps_or_packages_path(&record.target_path)
    {
        return RetirementDecision::Skip {
            kind: RetirementSkipKind::ProtectedPath,
            reason: "Đường dẫn hồ sơ trình duyệt hoặc vùng hệ thống được bảo vệ — từ chối thu hồi"
                .to_string(),
        };
    }

    // 2. Spec §1a #3: target_path MUST be under `<root>/GreenC/Relocated/cache_*`.
    if !is_relocated_warm_cache_target_path(&record.target_path) {
        return RetirementDecision::Skip {
            kind: RetirementSkipKind::OutsideRelocatedTree,
            reason: format!(
                "Đích '{}' nằm ngoài cây GreenC/Relocated/cache_* — từ chối thu hồi",
                record.target_path.display()
            ),
        };
    }

    // 3. Spec §1a #4: missing/offline target drive is NOT retired; never delete the link.
    let target_meta = match fs::symlink_metadata(to_extended_io_path(&record.target_path)) {
        Ok(m) => m,
        Err(_) => {
            return RetirementDecision::Skip {
                kind: RetirementSkipKind::TargetMissing,
                reason: format!(
                    "Ổ đích mất — không tìm thấy {} (giữ nguyên liên kết và bản ghi để người dùng xử lý)",
                    record.target_path.display()
                ),
            };
        }
    };
    if is_meta_reparse_or_symlink(&target_meta) || !target_meta.is_dir() {
        return RetirementDecision::Skip {
            kind: RetirementSkipKind::OutsideRelocatedTree,
            reason: format!(
                "Đích '{}' không phải thư mục thực hợp lệ — từ chối thu hồi",
                record.target_path.display()
            ),
        };
    }

    // 4. Confirm source_path is still a link pointing to record.target_path.
    if !reparse_api.is_reparse_point(&record.source_path) {
        return RetirementDecision::Skip {
            kind: RetirementSkipKind::LinkInvalid,
            reason: format!(
                "{} không còn là liên kết tới đích — bỏ qua thu hồi",
                record.source_path.display()
            ),
        };
    }
    let link_matches = reparse_api
        .get_junction_target(&record.source_path)
        .is_ok_and(|t| same_windows_path(&t, &record.target_path));
    if !link_matches {
        return RetirementDecision::Skip {
            kind: RetirementSkipKind::LinkInvalid,
            reason: format!(
                "Liên kết {} đang trỏ sang nơi khác — bỏ qua thu hồi",
                record.source_path.display()
            ),
        };
    }

    // 5. Spec §1a #3: refuse if target tree contains nested symlinks/reparse points.
    if contains_nested_reparse_or_symlink(&record.target_path) {
        return RetirementDecision::Skip {
            kind: RetirementSkipKind::ContainsNestedLink,
            reason: format!(
                "Thư mục đích '{}' chứa liên kết lồng hoặc không đọc được — từ chối thu hồi",
                record.target_path.display()
            ),
        };
    }

    // 6. Measure heat of target_path.
    let heat = measure_cache_dir_heat(&record.target_path, policy, now, ctrl);
    let idle_days = heat
        .newest_last_used
        .and_then(|t| now.duration_since(t).ok())
        .map(|d| d.as_secs() / SECS_PER_DAY);

    let heat_eligible = match filter {
        RetirementHeatFilter::ColdOnly => heat.heat == CacheHeat::Cold,
        RetirementHeatFilter::WarmAndColdLru => {
            matches!(heat.heat, CacheHeat::Cold | CacheHeat::Warm)
        }
    };
    if !heat_eligible {
        let reason = match heat.heat {
            CacheHeat::Hot => "Cache đang dùng (Hot < 7 ngày) — giữ nguyên trên ổ phụ".to_string(),
            CacheHeat::Warm => {
                "Cache còn ấm (Warm 7–30 ngày) — giữ nguyên trên ổ phụ".to_string()
            }
            CacheHeat::Cold => "Cache nguội".to_string(),
        };
        return RetirementDecision::Keep {
            heat: heat.heat,
            bytes: heat.total_bytes,
            idle_days,
            reason,
        };
    }

    // 7. Verify owning processes are not running.
    let mut proc_set = HashSet::new();
    let mut procs = Vec::new();
    for p in record
        .process_names
        .iter()
        .cloned()
        .chain(warm_cache_processes_for_app_id(&record.app_id))
    {
        let lower = p.to_lowercase();
        if !lower.is_empty() && proc_set.insert(lower.clone()) {
            procs.push(lower);
        }
    }
    let running: Vec<String> = procs
        .into_iter()
        .filter(|p| proc_probe.is_process_running(p))
        .collect();
    if !running.is_empty() {
        return RetirementDecision::Skip {
            kind: RetirementSkipKind::ProcessRunning,
            reason: format!(
                "Ứng dụng đang chạy ({}) — tạm bỏ qua thu hồi",
                running.join(", ")
            ),
        };
    }

    // 8. Verify associated dev tool is not busy (fail-safe on Unknown).
    if let Some(tool) = warm_cache_dev_tool_for_app_id(&record.app_id) {
        match busy_dev_tools {
            Some(BusyToolsStatus::Unknown { reason }) => {
                return RetirementDecision::Skip {
                    kind: RetirementSkipKind::DevToolBusy,
                    reason: format!(
                        "Không xác định được trạng thái công cụ lập trình (an toàn bỏ qua): {reason}"
                    ),
                };
            }
            Some(BusyToolsStatus::Known(set)) if set.contains(&tool) => {
                return RetirementDecision::Skip {
                    kind: RetirementSkipKind::DevToolBusy,
                    reason: format!(
                        "Công cụ {} đang chạy — tạm bỏ qua thu hồi",
                        tool.display_name_vi()
                    ),
                };
            }
            _ => {}
        }
    }

    // 9. Verify no file inside target_path is locked.
    if CandidateQualificationEngine::is_path_locked(&record.target_path, lock_probe) {
        return RetirementDecision::Skip {
            kind: RetirementSkipKind::FileLocked,
            reason: format!(
                "Tệp trong {} đang bị khóa bởi ứng dụng khác — tạm bỏ qua thu hồi",
                record.target_path.display()
            ),
        };
    }

    let bytes = if heat.total_bytes > 0 {
        heat.total_bytes
    } else {
        record.size_bytes
    };
    RetirementDecision::Retire {
        bytes,
        idle_days: idle_days.unwrap_or(0),
        heat: heat.heat,
        newest_last_used: heat.newest_last_used,
    }
}

/// Retires all offloaded `warm_cache_*` caches that have turned `Cold` (>= 30 days idle),
/// removing the link at `source_path`, deleting `target_path` under `GreenC/Relocated/cache_*`,
/// marking the DB row `retired`, and recording a `"retire"` savings event.
#[allow(clippy::too_many_arguments)]
pub fn retire_cold_offloaded_caches(
    db: &GreenCDb,
    reparse_api: &dyn ReparsePointApi,
    proc_probe: &dyn ProcessServiceProbe,
    dev_probe: &dyn DevToolProbe,
    lock_probe: &dyn FileLockProbe,
    policy: &CacheHeatPolicy,
    now: SystemTime,
    ctrl: &TaskControl,
    dry_run: bool,
) -> RetirementReport {
    retire_offloaded_caches_with_filter(
        db,
        reparse_api,
        proc_probe,
        dev_probe,
        lock_probe,
        policy,
        RetirementHeatFilter::ColdOnly,
        None,
        None,
        now,
        ctrl,
        dry_run,
    )
}

/// General retirement executor supporting both normal Cold retirement and secondary-drive `> 90%`
/// Warm LRU retirement (optionally scoped to `target_root_filter` and `target_reclaim_bytes`).
#[allow(clippy::too_many_arguments)]
pub fn retire_offloaded_caches_with_filter(
    db: &GreenCDb,
    reparse_api: &dyn ReparsePointApi,
    proc_probe: &dyn ProcessServiceProbe,
    dev_probe: &dyn DevToolProbe,
    lock_probe: &dyn FileLockProbe,
    policy: &CacheHeatPolicy,
    filter: RetirementHeatFilter,
    target_root_filter: Option<&Path>,
    target_reclaim_bytes: Option<u64>,
    now: SystemTime,
    ctrl: &TaskControl,
    dry_run: bool,
) -> RetirementReport {
    let mut report = RetirementReport::default();

    let _lock = if dry_run {
        None
    } else {
        match RelocationLock::acquire_for_db(db.path()) {
            Ok(l) => Some(l),
            Err(e) => {
                tracing::warn!("Could not acquire relocation lock for cache retirement: {e}");
                return report;
            }
        }
    };

    let done_records = match db.list_relocations(Some("done")) {
        Ok(rows) => rows,
        Err(e) => {
            tracing::warn!("Failed to list relocations for retirement: {e}");
            return report;
        }
    };

    let warm_records: Vec<RelocationRecord> = done_records
        .into_iter()
        .filter(|r| r.app_id.starts_with(WARM_CACHE_APP_ID_PREFIX))
        .filter(|r| {
            target_root_filter
                .is_none_or(|root| greenc_core::models::is_same_volume(&r.target_path, root))
        })
        .collect();

    if warm_records.is_empty() {
        return report;
    }

    let busy_dev_tools = warm_records
        .iter()
        .any(|r| warm_cache_dev_tool_for_app_id(&r.app_id).is_some())
        .then(|| dev_probe.detect_busy_tools());

    // Stage 1: pure decisions for every active warm_cache_* relocation record.
    let mut to_retire: Vec<(RelocationRecord, u64, u64, CacheHeat, Option<SystemTime>)> =
        Vec::new();
    for rec in warm_records {
        if ctrl.is_cancelled() {
            break;
        }
        let rec_id = rec.id.unwrap_or(0);
        match decide_offloaded_cache_retirement(
            &rec,
            reparse_api,
            proc_probe,
            busy_dev_tools.as_ref(),
            lock_probe,
            policy,
            filter,
            now,
            ctrl,
        ) {
            RetirementDecision::Retire {
                bytes,
                idle_days,
                heat,
                newest_last_used,
            } => {
                to_retire.push((rec, bytes, idle_days, heat, newest_last_used));
            }
            RetirementDecision::Keep {
                heat,
                bytes,
                idle_days,
                reason,
            } => {
                report.kept.push(KeptOffloadedCache {
                    record_id: rec_id,
                    app_id: rec.app_id,
                    app_name: rec.app_name,
                    target_path: rec.target_path,
                    heat,
                    bytes,
                    idle_days,
                    reason,
                });
            }
            RetirementDecision::Skip { kind, reason } => {
                report.skipped_with_reason.push(SkippedRetirement {
                    record_id: rec_id,
                    app_id: rec.app_id,
                    app_name: rec.app_name,
                    source_path: rec.source_path,
                    target_path: rec.target_path,
                    kind,
                    reason,
                });
            }
        }
    }

    // Sort LRU-first: oldest newest_last_used first, then largest bytes descending.
    to_retire.sort_by(|a, b| {
        let ts_a = a
            .4
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let ts_b = b
            .4
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        ts_a.cmp(&ts_b)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.0.app_id.cmp(&b.0.app_id))
    });

    // Stage 2: thin executor (respects dry_run and optional target_reclaim_bytes).
    for (mut rec, bytes, idle_days, heat, _) in to_retire {
        if ctrl.is_cancelled() {
            break;
        }
        if target_reclaim_bytes.is_some_and(|goal| report.total_reclaimed_bytes >= goal) {
            break;
        }

        let rec_id = rec.id.unwrap_or(0);
        if dry_run {
            report.total_reclaimed_bytes = report.total_reclaimed_bytes.saturating_add(bytes);
            report.retired.push(RetiredCacheItem {
                record_id: rec_id,
                app_id: rec.app_id,
                app_name: rec.app_name,
                source_path: rec.source_path,
                target_path: rec.target_path,
                bytes_freed: bytes,
                idle_days,
                heat,
                dry_run: true,
            });
            continue;
        }

        // Step A: remove the link at source_path first (so we never leave a dangling link).
        if let Err(err) = reparse_api.delete_junction(&rec.source_path) {
            report.skipped_with_reason.push(SkippedRetirement {
                record_id: rec_id,
                app_id: rec.app_id,
                app_name: rec.app_name,
                source_path: rec.source_path,
                target_path: rec.target_path,
                kind: RetirementSkipKind::LinkRemoveFailed,
                reason: format!("Không gỡ được liên kết nguồn: {err}"),
            });
            continue;
        }

        // Step B: strictly delete the offloaded target tree.
        if let Err(err) = remove_dir_all_strict(&rec.target_path) {
            rec.status = RelocationStatus::NeedsReview;
            rec.health_status = RelocationHealthStatus::LinkBroken;
            rec.detail = Some(format!(
                "Đã gỡ liên kết nhưng không xóa hết thư mục đích {} ({err}) — cần kiểm tra thủ công",
                rec.target_path.display()
            ));
            let _ = db.save_relocation(&rec);
            report.skipped_with_reason.push(SkippedRetirement {
                record_id: rec_id,
                app_id: rec.app_id,
                app_name: rec.app_name,
                source_path: rec.source_path,
                target_path: rec.target_path,
                kind: RetirementSkipKind::DeleteFailedNeedsReview,
                reason: format!("Đã gỡ liên kết nhưng xóa đích thất bại (needs_review): {err}"),
            });
            continue;
        }

        // Step C: mark row `retired` and record savings event (`source_kind = "retire"`).
        rec.status = RelocationStatus::Retired;
        rec.health_status = RelocationHealthStatus::Healthy;
        rec.detail = Some(match heat {
            CacheHeat::Cold => {
                format!("Đã thu hồi cache nguội ({idle_days} ngày không dùng)")
            }
            _ => {
                format!("Đã thu hồi cache ấm do ổ phụ đầy > 90% ({idle_days} ngày không dùng)")
            }
        });
        let _ = db.save_relocation(&rec);

        if bytes > 0 {
            let now_utc = Utc::now();
            let _ = db.record_savings_event(&SavingsEventInput {
                timestamp: now_utc.to_rfc3339(),
                event_date: now_utc.format("%Y-%m-%d").to_string(),
                source_kind: "retire".to_string(),
                source_ref: rec_id.to_string(),
                app_name: rec.app_name.clone(),
                category: "cache_retire".to_string(),
                bytes_freed: bytes,
                drive_letter: drive_letter_for_savings(&rec.target_path),
            });
        }

        report.total_reclaimed_bytes = report.total_reclaimed_bytes.saturating_add(bytes);
        report.retired.push(RetiredCacheItem {
            record_id: rec_id,
            app_id: rec.app_id,
            app_name: rec.app_name,
            source_path: rec.source_path,
            target_path: rec.target_path,
            bytes_freed: bytes,
            idle_days,
            heat,
            dry_run: false,
        });
    }

    report
}
