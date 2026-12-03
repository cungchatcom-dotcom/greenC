//! Allowlisted Warm-cache catalog and discovery for Windows NTFS Junction offloading (Phase 2).
//!
//! All decision logic (catalog construction, heat gating, threshold filtering, lock/process/dev-tool
//! checks, and LRU-first ordering) is pure/injectable so it compiles and is unit-tested on all OSes.

use crate::autopilot::{overlaps_active_relocation, GoalBudget, LockedAppSummary};
use crate::candidate::{CandidateQualificationEngine, RelocationCandidate};
use crate::mover::{MoveOptions, TransactionalMover};
use greenc_core::cache_heat::{CacheHeat, CacheHeatPolicy, WARM_CACHE_OFFLOAD_MIN_BYTES};
use greenc_core::config::{is_protected_browser_user_data_path, is_windows_apps_or_packages_path};
use greenc_core::error::GreenCError;
use greenc_core::models::{RelocationRecord, RelocationStrategyKind};
use greenc_core::task::TaskControl;
use greenc_platform::dev_tools::{BusyToolsStatus, DevTool, DevToolProbe};
use greenc_platform::traits::{
    FileLockProbe, ProcessServiceProbe, ReparsePointApi, ShellFolderApi, Win32VolumeApi,
};
use greenc_storage::db::GreenCDb;
use greenc_vault::{measure_cache_dir_heat, DirHeat};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

/// Prefix for `RelocationCandidate::id` and `RelocationRecord::app_id` of Warm-cache offloads.
pub const WARM_CACHE_APP_ID_PREFIX: &str = "warm_cache_";

const SECS_PER_DAY: u64 = 86_400;

/// Environment root directories used to construct the Windows Warm-cache catalog.
///
/// Production code calls [`WarmCacheEnv::from_process_env`]; tests inject temporary directories.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WarmCacheEnv {
    pub local_app_data: Option<PathBuf>,
    pub roaming_app_data: Option<PathBuf>,
    pub user_profile: Option<PathBuf>,
}

impl WarmCacheEnv {
    /// Builds [`WarmCacheEnv`] from standard Windows environment variables
    /// (`LOCALAPPDATA`, `APPDATA`, `USERPROFILE`). Empty/blank values map to `None`.
    pub fn from_process_env() -> Self {
        let non_empty_env = |key: &str| {
            std::env::var(key)
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        Self {
            local_app_data: non_empty_env("LOCALAPPDATA"),
            roaming_app_data: non_empty_env("APPDATA"),
            user_profile: non_empty_env("USERPROFILE"),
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

/// Looks up the owning process names for a `warm_cache_<slug>` record (useful during Undo).
pub fn warm_cache_processes_for_app_id(app_id: &str) -> Vec<String> {
    let Some(slug) = app_id.strip_prefix(WARM_CACHE_APP_ID_PREFIX) else {
        return Vec::new();
    };
    let env = WarmCacheEnv {
        local_app_data: Some(PathBuf::from("L")),
        roaming_app_data: Some(PathBuf::from("R")),
        user_profile: Some(PathBuf::from("U")),
    };
    warm_cache_catalog(&env)
        .into_iter()
        .find(|e| e.slug == slug)
        .map(|e| e.processes.iter().map(|p| (*p).to_string()).collect())
        .unwrap_or_default()
}

fn join_segments(base: &std::path::Path, segments: &[&str]) -> PathBuf {
    let mut path = base.to_path_buf();
    for seg in segments {
        path.push(seg);
    }
    path
}

/// Returns the strict Windows Warm-cache allowlist for `env`.
///
/// Safety invariants:
/// - Browser entries point ONLY to regenerable cache leaves (`Cache`, `Code Cache`, `GPUCache`),
///   never to `User Data`, `Default`, cookies, or login databases.
/// - Chat entries exclude Zalo and Windows MSIX `Packages\*`.
/// - Dev entries point ONLY to cache subtrees, never `~/.cargo`, `~/.cargo/bin`,
///   `credentials.toml`, or `~/.ollama/models`.
pub fn warm_cache_catalog(env: &WarmCacheEnv) -> Vec<WarmCacheEntry> {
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

/// Discovers eligible Warm cache directories from the standard Windows allowlist catalog.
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

/// Discovers eligible Warm cache directories from an explicit slice of [`WarmCacheEntry`] items.
///
/// Results are sorted LRU-first (oldest `newest_last_used` first, largest `total_bytes` first on ties).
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
        let candidate = RelocationCandidate {
            id: warm_cache_app_id(entry.slug),
            name: entry.label.clone(),
            strategy: RelocationStrategyKind::Junction,
            source_path: entry.path.clone(),
            default_target_path: warm_cache_target_path(target_drive, entry.slug),
            size_bytes: heat.total_bytes,
            file_count: heat.file_count,
            is_locked: false,
            locked_processes: processes.clone(),
            how_description:
                "Chuyển cache ấm sang ổ phụ bằng liên kết NTFS Junction (hoàn tác 1 chạm)"
                    .to_string(),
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
