//! Unit and integration tests for Phase 2 T1: Warm-cache catalog and discovery.

use greenc_core::cache_heat::{CacheHeat, CacheHeatPolicy, WARM_CACHE_OFFLOAD_MIN_BYTES};
use greenc_core::config::{is_protected_browser_user_data_path, is_windows_apps_or_packages_path};
use greenc_core::models::{RelocationStatus, RelocationStrategyKind};
use greenc_core::task::TaskControl;
use greenc_platform::dev_tools::{DevTool, MockDevToolProbe};
use greenc_platform::traits::{
    MockFileLockProbe, MockProcessServiceProbe, MockReparsePointApi, MockShellFolderApi,
    MockVolumeApi, ReparsePointApi,
};
use greenc_relocate::autopilot::{GoalBudget, SweepMode};
use greenc_relocate::candidate::RelocationCandidate;
use greenc_relocate::warm_cache::{
    discover_warm_cache_candidates, discover_warm_cache_entries, execute_warm_cache_offload,
    parse_windows_drive_letter, validate_warm_cache_target_drive, warm_cache_app_id,
    warm_cache_catalog, warm_cache_target_path, SkippedWarmCache, WarmCacheCandidate,
    WarmCacheEntry, WarmCacheEnv, WarmCacheKind, WarmCacheScan, WarmCacheSkipKind,
};
use greenc_storage::db::GreenCDb;
use greenc_vault::DirHeat;
use std::collections::HashSet;
use std::fs::{self, File, FileTimes};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

const DAY: u64 = 86_400;

fn create_cache_file(dir: &Path, filename: &str, size_bytes: u64, mtime: SystemTime) -> PathBuf {
    fs::create_dir_all(dir).unwrap();
    let file_path = dir.join(filename);
    let file = File::create(&file_path).unwrap();
    file.set_len(size_bytes).unwrap();
    let times = FileTimes::new().set_modified(mtime).set_accessed(mtime);
    file.set_times(times).unwrap();
    file_path
}

fn temp_env(tmp: &TempDir) -> WarmCacheEnv {
    let local = tmp.path().join("AppData").join("Local");
    let roaming = tmp.path().join("AppData").join("Roaming");
    let profile = tmp.path().join("UserProfile");
    fs::create_dir_all(&local).unwrap();
    fs::create_dir_all(&roaming).unwrap();
    fs::create_dir_all(&profile).unwrap();
    WarmCacheEnv {
        local_app_data: Some(local),
        roaming_app_data: Some(roaming),
        user_profile: Some(profile),
        ..Default::default()
    }
}

#[test]
fn catalog_never_yields_protected_browser_or_forbidden_dev_paths() {
    let win_env = WarmCacheEnv {
        local_app_data: Some(PathBuf::from(r"C:\Users\Alice\AppData\Local")),
        roaming_app_data: Some(PathBuf::from(r"C:\Users\Alice\AppData\Roaming")),
        user_profile: Some(PathBuf::from(r"C:\Users\Alice")),
        ..Default::default()
    };
    let tmp = TempDir::new().unwrap();
    let unix_env = temp_env(&tmp);

    for env in [&win_env, &unix_env] {
        let catalog = warm_cache_catalog(env);
        assert!(!catalog.is_empty(), "catalog must not be empty");

        let mut slugs = HashSet::new();
        for entry in &catalog {
            assert!(
                slugs.insert(entry.slug),
                "duplicate slug in catalog: {}",
                entry.slug
            );
            assert!(
                !is_protected_browser_user_data_path(&entry.path),
                "catalog entry '{}' must NEVER be a protected browser path: {}",
                entry.slug,
                entry.path.display()
            );
            assert!(
                !is_windows_apps_or_packages_path(&entry.path),
                "catalog entry '{}' must NEVER be inside WindowsApps/Packages: {}",
                entry.slug,
                entry.path.display()
            );

            let norm = entry
                .path
                .to_string_lossy()
                .replace('\\', "/")
                .to_lowercase();
            assert!(
                !norm.contains("zalo"),
                "catalog must NEVER include Zalo: {norm}"
            );
            assert!(
                !norm.contains(".ollama"),
                "catalog must NEVER include .ollama/models: {norm}"
            );
            assert!(
                !norm.ends_with("/.cargo") && !norm.ends_with("/.cargo/bin"),
                "catalog must NEVER include .cargo root or .cargo/bin: {norm}"
            );
            assert!(
                !norm.contains("credentials.toml"),
                "catalog must NEVER include credentials.toml: {norm}"
            );
        }

        // Verify key allowlisted entries are present
        for required_slug in [
            "chrome_cache",
            "chrome_code_cache",
            "chrome_gpu_cache",
            "edge_cache",
            "edge_code_cache",
            "edge_gpu_cache",
            "brave_cache",
            "coccoc_cache",
            "discord_cache",
            "discord_code_cache",
            "discord_gpu_cache",
            "slack_cache",
            "slack_code_cache",
            "slack_gpu_cache",
            "teams_cache",
            "teams_code_cache",
            "teams_gpu_cache",
            "telegram_cache",
            "telegram_media_cache",
            "dingtalk_cache",
            "line_cache",
            "cargo_registry_cache",
            "gradle_caches",
            "npm_cacache",
            "pip_cache",
            "uv_cache",
            "pnpm_store",
        ] {
            assert!(
                slugs.contains(required_slug),
                "expected allowlisted slug '{required_slug}' in catalog"
            );
        }
    }
}

#[test]
fn discovery_skips_missing_paths() {
    let tmp = TempDir::new().unwrap();
    let env = temp_env(&tmp);
    let now = SystemTime::now();
    let scan = discover_warm_cache_candidates(
        &env,
        'D',
        &CacheHeatPolicy::default(),
        now,
        &TaskControl::new(),
        &MockReparsePointApi::new(),
        &MockFileLockProbe::new(),
        &MockProcessServiceProbe::new(),
        &MockDevToolProbe::idle(),
    );

    assert!(scan.candidates.is_empty());
    assert!(!scan.skipped.is_empty());
    assert!(
        scan.skipped
            .iter()
            .all(|s| s.kind == WarmCacheSkipKind::Missing),
        "all absent entries should be skipped as Missing"
    );
}

#[test]
fn discovery_skips_symlink_and_mock_junction() {
    let tmp = TempDir::new().unwrap();
    let env = temp_env(&tmp);
    let now = SystemTime::now();
    let warm_time = now - Duration::from_secs(15 * DAY);
    let reparse = MockReparsePointApi::new();

    // 1. Mock NTFS junction on Chrome Cache
    let chrome_cache = env
        .local_app_data
        .as_ref()
        .unwrap()
        .join("Google")
        .join("Chrome")
        .join("User Data")
        .join("Default")
        .join("Cache");
    create_cache_file(
        &chrome_cache,
        "f_0001",
        WARM_CACHE_OFFLOAD_MIN_BYTES,
        warm_time,
    );
    reparse
        .create_junction(&chrome_cache, &tmp.path().join("D_target_chrome"))
        .unwrap();

    // 2. Real Unix symlink on Discord Cache
    #[cfg(unix)]
    let discord_cache = {
        let target = tmp.path().join("real_discord_cache");
        create_cache_file(&target, "data_0", WARM_CACHE_OFFLOAD_MIN_BYTES, warm_time);
        let link = env
            .roaming_app_data
            .as_ref()
            .unwrap()
            .join("discord")
            .join("Cache");
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        link
    };

    let scan = discover_warm_cache_candidates(
        &env,
        'D',
        &CacheHeatPolicy::default(),
        now,
        &TaskControl::new(),
        &reparse,
        &MockFileLockProbe::new(),
        &MockProcessServiceProbe::new(),
        &MockDevToolProbe::idle(),
    );

    assert!(scan.candidates.is_empty());
    let chrome_skip = scan
        .skipped
        .iter()
        .find(|s| s.path == chrome_cache)
        .expect("chrome cache should appear in skipped");
    assert_eq!(chrome_skip.kind, WarmCacheSkipKind::AlreadyLinked);

    #[cfg(unix)]
    {
        let discord_skip = scan
            .skipped
            .iter()
            .find(|s| s.path == discord_cache)
            .expect("symlinked discord cache should appear in skipped");
        assert_eq!(discord_skip.kind, WarmCacheSkipKind::AlreadyLinked);
    }
}

#[test]
fn discovery_skips_protected_browser_user_data_path() {
    let tmp = TempDir::new().unwrap();
    let now = SystemTime::now();
    let warm_time = now - Duration::from_secs(15 * DAY);
    let profile_dir = tmp
        .path()
        .join("Google")
        .join("Chrome")
        .join("User Data")
        .join("Default");
    create_cache_file(
        &profile_dir,
        "Cookies",
        WARM_CACHE_OFFLOAD_MIN_BYTES,
        warm_time,
    );

    let entries = vec![WarmCacheEntry {
        slug: "bad_chrome_profile",
        label: "Chrome Profile".to_string(),
        kind: WarmCacheKind::Browser,
        path: profile_dir.clone(),
        processes: &["chrome.exe"],
    }];

    let scan = discover_warm_cache_entries(
        &entries,
        'D',
        &CacheHeatPolicy::default(),
        now,
        &TaskControl::new(),
        &MockReparsePointApi::new(),
        &MockFileLockProbe::new(),
        &MockProcessServiceProbe::new(),
        &MockDevToolProbe::idle(),
    );

    assert!(scan.candidates.is_empty());
    assert_eq!(scan.skipped.len(), 1);
    assert_eq!(scan.skipped[0].kind, WarmCacheSkipKind::ProtectedPath);
    assert_eq!(scan.skipped[0].path, profile_dir);
}

#[test]
fn discovery_skips_hot_and_cold_and_accepts_warm() {
    let tmp = TempDir::new().unwrap();
    let env = temp_env(&tmp);
    let now = SystemTime::now();
    let hot_time = now - Duration::from_secs(2 * DAY);
    let warm_time = now - Duration::from_secs(15 * DAY);
    let cold_time = now - Duration::from_secs(45 * DAY);

    let lad = env.local_app_data.as_ref().unwrap();
    let chrome_cache = lad
        .join("Google")
        .join("Chrome")
        .join("User Data")
        .join("Default")
        .join("Cache");
    let edge_cache = lad
        .join("Microsoft")
        .join("Edge")
        .join("User Data")
        .join("Default")
        .join("Cache");
    let brave_cache = lad
        .join("BraveSoftware")
        .join("Brave-Browser")
        .join("User Data")
        .join("Default")
        .join("Cache");

    create_cache_file(
        &chrome_cache,
        "warm.bin",
        WARM_CACHE_OFFLOAD_MIN_BYTES + 1024,
        warm_time,
    );
    create_cache_file(
        &edge_cache,
        "hot.bin",
        WARM_CACHE_OFFLOAD_MIN_BYTES + 1024,
        hot_time,
    );
    create_cache_file(
        &brave_cache,
        "cold.bin",
        WARM_CACHE_OFFLOAD_MIN_BYTES + 1024,
        cold_time,
    );

    let scan = discover_warm_cache_candidates(
        &env,
        'D',
        &CacheHeatPolicy::default(),
        now,
        &TaskControl::new(),
        &MockReparsePointApi::new(),
        &MockFileLockProbe::new(),
        &MockProcessServiceProbe::new(),
        &MockDevToolProbe::idle(),
    );

    assert_eq!(scan.candidates.len(), 1);
    let item = &scan.candidates[0];
    assert_eq!(item.candidate.id, "warm_cache_chrome_cache");
    assert_eq!(item.candidate.strategy, RelocationStrategyKind::Junction);
    assert!(item.candidate.is_eligible);
    assert_eq!(
        item.candidate.default_target_path,
        warm_cache_target_path('D', "chrome_cache")
    );
    assert_eq!(
        item.candidate.default_target_path,
        PathBuf::from(r"D:\GreenC\Relocated\cache_chrome_cache")
    );
    assert_eq!(item.heat.heat, CacheHeat::Warm);
    assert_eq!(item.idle_days, 15);
    assert_eq!(item.processes, vec!["chrome.exe".to_string()]);

    let edge_skip = scan.skipped.iter().find(|s| s.path == edge_cache).unwrap();
    assert_eq!(edge_skip.kind, WarmCacheSkipKind::HotInUse);
    assert!(
        edge_skip.reason.to_lowercase().contains("đang dùng"),
        "Hot skip reason should mention 'đang dùng': {}",
        edge_skip.reason
    );

    let brave_skip = scan.skipped.iter().find(|s| s.path == brave_cache).unwrap();
    assert_eq!(brave_skip.kind, WarmCacheSkipKind::ColdForCleanup);
}

#[test]
fn discovery_skips_warm_cache_below_min_bytes() {
    let tmp = TempDir::new().unwrap();
    let env = temp_env(&tmp);
    let now = SystemTime::now();
    let warm_time = now - Duration::from_secs(12 * DAY);

    let chrome_cache = env
        .local_app_data
        .as_ref()
        .unwrap()
        .join("Google")
        .join("Chrome")
        .join("User Data")
        .join("Default")
        .join("Cache");
    create_cache_file(
        &chrome_cache,
        "small.bin",
        WARM_CACHE_OFFLOAD_MIN_BYTES - 1,
        warm_time,
    );

    let scan = discover_warm_cache_candidates(
        &env,
        'D',
        &CacheHeatPolicy::default(),
        now,
        &TaskControl::new(),
        &MockReparsePointApi::new(),
        &MockFileLockProbe::new(),
        &MockProcessServiceProbe::new(),
        &MockDevToolProbe::idle(),
    );

    assert!(scan.candidates.is_empty());
    let skip = scan
        .skipped
        .iter()
        .find(|s| s.path == chrome_cache)
        .unwrap();
    assert_eq!(skip.kind, WarmCacheSkipKind::TooSmall);
}

#[test]
fn discovery_reports_running_process_and_locked_dir_as_locked() {
    let tmp = TempDir::new().unwrap();
    let env = temp_env(&tmp);
    let now = SystemTime::now();
    let warm_time = now - Duration::from_secs(14 * DAY);

    let chrome_cache = env
        .local_app_data
        .as_ref()
        .unwrap()
        .join("Google")
        .join("Chrome")
        .join("User Data")
        .join("Default")
        .join("Cache");
    let discord_cache = env
        .roaming_app_data
        .as_ref()
        .unwrap()
        .join("discord")
        .join("Cache");

    create_cache_file(
        &chrome_cache,
        "c.bin",
        WARM_CACHE_OFFLOAD_MIN_BYTES,
        warm_time,
    );
    let locked_file = create_cache_file(
        &discord_cache,
        "d.bin",
        WARM_CACHE_OFFLOAD_MIN_BYTES,
        warm_time,
    );

    let proc_probe = MockProcessServiceProbe::new();
    proc_probe.set_process_running("chrome.exe", true);

    let lock_probe = MockFileLockProbe::new();
    lock_probe.lock(&locked_file);

    let scan = discover_warm_cache_candidates(
        &env,
        'D',
        &CacheHeatPolicy::default(),
        now,
        &TaskControl::new(),
        &MockReparsePointApi::new(),
        &lock_probe,
        &proc_probe,
        &MockDevToolProbe::idle(),
    );

    assert!(scan.candidates.is_empty());
    let chrome_skip = scan
        .skipped
        .iter()
        .find(|s| s.path == chrome_cache)
        .unwrap();
    assert_eq!(chrome_skip.kind, WarmCacheSkipKind::Locked);
    assert!(chrome_skip.processes.contains(&"chrome.exe".to_string()));

    let discord_skip = scan
        .skipped
        .iter()
        .find(|s| s.path == discord_cache)
        .unwrap();
    assert_eq!(discord_skip.kind, WarmCacheSkipKind::Locked);
}

#[test]
fn discovery_skips_dev_entries_when_tool_busy_or_unknown() {
    let tmp = TempDir::new().unwrap();
    let env = temp_env(&tmp);
    let now = SystemTime::now();
    let warm_time = now - Duration::from_secs(16 * DAY);

    let cargo_cache = env
        .user_profile
        .as_ref()
        .unwrap()
        .join(".cargo")
        .join("registry")
        .join("cache");
    let gradle_cache = env
        .user_profile
        .as_ref()
        .unwrap()
        .join(".gradle")
        .join("caches");
    let chrome_cache = env
        .local_app_data
        .as_ref()
        .unwrap()
        .join("Google")
        .join("Chrome")
        .join("User Data")
        .join("Default")
        .join("Cache");

    create_cache_file(
        &cargo_cache,
        "crate.tar",
        WARM_CACHE_OFFLOAD_MIN_BYTES,
        warm_time,
    );
    create_cache_file(
        &gradle_cache,
        "jar.bin",
        WARM_CACHE_OFFLOAD_MIN_BYTES,
        warm_time,
    );
    create_cache_file(
        &chrome_cache,
        "c.bin",
        WARM_CACHE_OFFLOAD_MIN_BYTES,
        warm_time,
    );

    // 1. Cargo busy -> Cargo skipped, Gradle and Chrome accepted
    let scan_cargo_busy = discover_warm_cache_candidates(
        &env,
        'D',
        &CacheHeatPolicy::default(),
        now,
        &TaskControl::new(),
        &MockReparsePointApi::new(),
        &MockFileLockProbe::new(),
        &MockProcessServiceProbe::new(),
        &MockDevToolProbe::with_busy([DevTool::Cargo]),
    );

    let ids: Vec<&str> = scan_cargo_busy
        .candidates
        .iter()
        .map(|c| c.candidate.id.as_str())
        .collect();
    assert!(!ids.contains(&"warm_cache_cargo_registry_cache"));
    assert!(ids.contains(&"warm_cache_gradle_caches"));
    assert!(ids.contains(&"warm_cache_chrome_cache"));

    let cargo_skip = scan_cargo_busy
        .skipped
        .iter()
        .find(|s| s.path == cargo_cache)
        .unwrap();
    assert_eq!(cargo_skip.kind, WarmCacheSkipKind::DevToolBusy);

    // 2. BusyToolsStatus::Unknown -> ALL dev caches skipped, Chrome still accepted
    let scan_unknown = discover_warm_cache_candidates(
        &env,
        'D',
        &CacheHeatPolicy::default(),
        now,
        &TaskControl::new(),
        &MockReparsePointApi::new(),
        &MockFileLockProbe::new(),
        &MockProcessServiceProbe::new(),
        &MockDevToolProbe::unknown("simulated probe failure"),
    );

    let ids_unknown: Vec<&str> = scan_unknown
        .candidates
        .iter()
        .map(|c| c.candidate.id.as_str())
        .collect();
    assert_eq!(ids_unknown, vec!["warm_cache_chrome_cache"]);
    for dev_path in [&cargo_cache, &gradle_cache] {
        let skip = scan_unknown
            .skipped
            .iter()
            .find(|s| &s.path == dev_path)
            .unwrap();
        assert_eq!(skip.kind, WarmCacheSkipKind::DevToolBusy);
    }
}

#[test]
fn discovery_sorts_lru_first_then_largest_on_ties() {
    let tmp = TempDir::new().unwrap();
    let env = temp_env(&tmp);
    let now = SystemTime::now();
    let older = now - Duration::from_secs(20 * DAY);
    let newer = now - Duration::from_secs(10 * DAY);

    let lad = env.local_app_data.as_ref().unwrap();
    let chrome_cache = lad
        .join("Google")
        .join("Chrome")
        .join("User Data")
        .join("Default")
        .join("Cache");
    let edge_cache = lad
        .join("Microsoft")
        .join("Edge")
        .join("User Data")
        .join("Default")
        .join("Cache");
    let brave_cache = lad
        .join("BraveSoftware")
        .join("Brave-Browser")
        .join("User Data")
        .join("Default")
        .join("Cache");

    // Newer but biggest (10d, 50 MiB) -> should be LAST
    create_cache_file(&chrome_cache, "a.bin", 50 * 1024 * 1024, newer);
    // Older smaller (20d, 25 MiB) -> should be SECOND
    create_cache_file(&edge_cache, "b.bin", 25 * 1024 * 1024, older);
    // Older larger (20d, 40 MiB) -> should be FIRST
    create_cache_file(&brave_cache, "c.bin", 40 * 1024 * 1024, older);

    let scan = discover_warm_cache_candidates(
        &env,
        'D',
        &CacheHeatPolicy::default(),
        now,
        &TaskControl::new(),
        &MockReparsePointApi::new(),
        &MockFileLockProbe::new(),
        &MockProcessServiceProbe::new(),
        &MockDevToolProbe::idle(),
    );

    let ordered_ids: Vec<&str> = scan
        .candidates
        .iter()
        .map(|c| c.candidate.id.as_str())
        .collect();
    assert_eq!(
        ordered_ids,
        vec![
            "warm_cache_brave_cache",
            "warm_cache_edge_cache",
            "warm_cache_chrome_cache",
        ]
    );
}

fn mock_volumes_cd() -> MockVolumeApi {
    let drive = |letter: char, is_system: bool| greenc_core::models::DriveInfo {
        root: PathBuf::from(format!("{letter}:\\")),
        drive_letter: letter,
        label: String::new(),
        filesystem: "NTFS".to_string(),
        total_bytes: 500 << 30,
        free_bytes: 200 << 30,
        is_system,
        is_eligible: !is_system,
        ineligible_reason: None,
    };
    MockVolumeApi::new(vec![drive('C', true), drive('D', false)])
}

fn mk_warm_cand(
    tmp: &TempDir,
    slug: &str,
    label: &str,
    source: PathBuf,
    bytes: u64,
    idle_days: u64,
    processes: &[&str],
) -> WarmCacheCandidate {
    let target = tmp
        .path()
        .join("D_drive")
        .join("GreenC")
        .join("Relocated")
        .join(format!("cache_{slug}"));
    let proc_vec: Vec<String> = processes.iter().map(|s| (*s).to_string()).collect();
    WarmCacheCandidate {
        candidate: RelocationCandidate {
            id: warm_cache_app_id(slug),
            name: label.to_string(),
            strategy: RelocationStrategyKind::Junction,
            source_path: source,
            default_target_path: target,
            size_bytes: bytes,
            file_count: 1,
            is_locked: false,
            locked_processes: proc_vec.clone(),
            how_description: String::new(),
            is_advanced: false,
            is_eligible: true,
            ineligible_reason: None,
        },
        heat: DirHeat {
            heat: CacheHeat::Warm,
            total_bytes: bytes,
            file_count: 1,
            newest_last_used: Some(SystemTime::now() - Duration::from_secs(idle_days * DAY)),
            truncated: false,
            is_link: false,
        },
        processes: proc_vec,
        idle_days,
    }
}

#[test]
fn offload_warm_caches_stops_when_goal_budget_reached_and_runs_all_in_max_space() {
    // 1. Goal mode stops after first candidate satisfies bytes_needed
    {
        let tmp = TempDir::new().unwrap();
        let db = GreenCDb::open(tmp.path().join("greenc.db")).unwrap();
        let reparse = MockReparsePointApi::new();
        let s1 = tmp.path().join("C/discord/Cache");
        let s2 = tmp.path().join("C/Slack/Cache");
        fs::create_dir_all(&s1).unwrap();
        fs::create_dir_all(&s2).unwrap();
        fs::write(s1.join("a.bin"), vec![1u8; 4096]).unwrap();
        fs::write(s2.join("b.bin"), vec![2u8; 4096]).unwrap();

        let scan = WarmCacheScan {
            candidates: vec![
                mk_warm_cand(
                    &tmp,
                    "discord_cache",
                    "Discord Cache",
                    s1.clone(),
                    4096,
                    20,
                    &["discord.exe"],
                ),
                mk_warm_cand(
                    &tmp,
                    "slack_cache",
                    "Slack Cache",
                    s2.clone(),
                    4096,
                    12,
                    &["slack.exe"],
                ),
            ],
            skipped: vec![],
        };
        let budget = GoalBudget {
            mode: SweepMode::Goal,
            clean_ratio: 0.80,
            target_ratio: 0.75,
            bytes_needed: 4096,
        };

        let report = execute_warm_cache_offload(
            scan,
            &[],
            'D',
            Some(&budget),
            0,
            &db,
            &mock_volumes_cd(),
            &reparse,
            &MockProcessServiceProbe::new(),
            &MockShellFolderApi::new(),
            &TaskControl::new(),
            |_, _, _, _, _, _| {},
        );

        assert_eq!(
            report.moved.len(),
            1,
            "Goal mode must stop once budget reached"
        );
        assert_eq!(report.moved[0].candidate_id, "warm_cache_discord_cache");
        assert_eq!(report.moved[0].record.status, RelocationStatus::Done);
        assert!(reparse.is_reparse_point(&s1));
        assert!(!reparse.is_reparse_point(&s2));
    }

    // 2. MaxSpace mode moves all eligible candidates
    {
        let tmp = TempDir::new().unwrap();
        let db = GreenCDb::open(tmp.path().join("greenc.db")).unwrap();
        let reparse = MockReparsePointApi::new();
        let s1 = tmp.path().join("C/discord/Cache");
        let s2 = tmp.path().join("C/Slack/Cache");
        fs::create_dir_all(&s1).unwrap();
        fs::create_dir_all(&s2).unwrap();
        fs::write(s1.join("a.bin"), vec![1u8; 4096]).unwrap();
        fs::write(s2.join("b.bin"), vec![2u8; 4096]).unwrap();

        let scan = WarmCacheScan {
            candidates: vec![
                mk_warm_cand(
                    &tmp,
                    "discord_cache",
                    "Discord Cache",
                    s1.clone(),
                    4096,
                    20,
                    &["discord.exe"],
                ),
                mk_warm_cand(
                    &tmp,
                    "slack_cache",
                    "Slack Cache",
                    s2.clone(),
                    4096,
                    12,
                    &["slack.exe"],
                ),
            ],
            skipped: vec![],
        };
        let budget = GoalBudget {
            mode: SweepMode::MaxSpace,
            clean_ratio: 0.80,
            target_ratio: 0.75,
            bytes_needed: 4096,
        };

        let report = execute_warm_cache_offload(
            scan,
            &[],
            'D',
            Some(&budget),
            0,
            &db,
            &mock_volumes_cd(),
            &reparse,
            &MockProcessServiceProbe::new(),
            &MockShellFolderApi::new(),
            &TaskControl::new(),
            |_, _, _, _, _, _| {},
        );

        assert_eq!(
            report.moved.len(),
            2,
            "MaxSpace mode must offload all candidates"
        );
        assert_eq!(report.total_moved_bytes, 8192);
        assert!(reparse.is_reparse_point(&s1));
        assert!(reparse.is_reparse_point(&s2));
    }
}

#[test]
fn offload_warm_caches_filters_overlaps_and_records_locked_apps() {
    let tmp = TempDir::new().unwrap();
    let db = GreenCDb::open(tmp.path().join("greenc.db")).unwrap();
    let reparse = MockReparsePointApi::new();
    let s1 = tmp.path().join("C/discord/Cache");
    let s2 = tmp.path().join("C/Slack/Cache");
    fs::create_dir_all(&s1).unwrap();
    fs::create_dir_all(&s2).unwrap();
    fs::write(s1.join("a.bin"), vec![1u8; 1024]).unwrap();
    fs::write(s2.join("b.bin"), vec![2u8; 1024]).unwrap();

    // s1 overlaps an already-relocated parent `C/discord`; s2's app starts running TOCTOU.
    let active_relocs = vec![tmp.path().join("C/discord")];
    let proc_probe = MockProcessServiceProbe::new();
    proc_probe.set_process_running("slack.exe", true);

    let scan = WarmCacheScan {
        candidates: vec![
            mk_warm_cand(
                &tmp,
                "discord_cache",
                "Discord Cache",
                s1.clone(),
                1024,
                20,
                &["discord.exe"],
            ),
            mk_warm_cand(
                &tmp,
                "slack_cache",
                "Slack Cache",
                s2.clone(),
                1024,
                15,
                &["slack.exe"],
            ),
        ],
        skipped: vec![SkippedWarmCache {
            slug: "chrome_cache".to_string(),
            label: "Google Chrome Cache".to_string(),
            path: tmp.path().join("C/Chrome/Cache"),
            bytes: 30 * 1024 * 1024,
            idle_days: Some(14),
            kind: WarmCacheSkipKind::Locked,
            processes: vec!["chrome.exe".to_string()],
            reason: "Cần đóng chrome.exe trước khi chuyển cache".to_string(),
        }],
    };

    let report = execute_warm_cache_offload(
        scan,
        &active_relocs,
        'D',
        None,
        0,
        &db,
        &mock_volumes_cd(),
        &reparse,
        &proc_probe,
        &MockShellFolderApi::new(),
        &TaskControl::new(),
        |_, _, _, _, _, _| {},
    );

    assert!(report.moved.is_empty());
    assert!(!reparse.is_reparse_point(&s1));
    assert!(!reparse.is_reparse_point(&s2));
    assert_eq!(report.skipped_locked.len(), 2);
    assert!(report
        .skipped_locked
        .iter()
        .any(|l| l.app_id == "warm_cache_chrome_cache"));
    assert!(report
        .skipped_locked
        .iter()
        .any(|l| l.app_id == "warm_cache_slack_cache"));
}

#[test]
fn validate_warm_cache_target_drive_enforces_fixed_ntfs_and_distinct_drive() {
    use greenc_platform::traits::Win32VolumeApi;

    assert_eq!(parse_windows_drive_letter("d"), Some('D'));
    assert_eq!(parse_windows_drive_letter("D:"), Some('D'));
    assert_eq!(parse_windows_drive_letter(r"D:\"), Some('D'));
    assert_eq!(parse_windows_drive_letter("D:/"), Some('D'));
    assert_eq!(parse_windows_drive_letter(""), None);
    assert_eq!(parse_windows_drive_letter("DE"), None);
    assert_eq!(parse_windows_drive_letter(r"D:\folder"), None);
    assert_eq!(parse_windows_drive_letter("/mnt/data"), None);

    struct CustomVolApi;
    impl Win32VolumeApi for CustomVolApi {
        fn list_drives(&self) -> greenc_core::error::Result<Vec<greenc_core::models::DriveInfo>> {
            Ok(vec![])
        }
        fn get_disk_free_space(&self, _root: &Path) -> greenc_core::error::Result<(u64, u64)> {
            Ok((500 << 30, 200 << 30))
        }
        fn get_volume_info(
            &self,
            root: &Path,
        ) -> greenc_core::error::Result<(String, String, u32)> {
            let s = root.to_string_lossy().to_uppercase();
            if s.starts_with("D:") {
                Ok(("Data".to_string(), "NTFS".to_string(), 3)) // DRIVE_FIXED
            } else if s.starts_with("E:") {
                Ok(("USB".to_string(), "exFAT".to_string(), 3)) // non-NTFS
            } else if s.starts_with("F:") {
                Ok(("Removable".to_string(), "NTFS".to_string(), 2)) // DRIVE_REMOVABLE
            } else {
                Ok(("System".to_string(), "NTFS".to_string(), 3))
            }
        }
    }

    let api = CustomVolApi;
    assert_eq!(
        validate_warm_cache_target_drive('d', 'C', &api).unwrap(),
        'D'
    );
    assert!(
        validate_warm_cache_target_drive('C', 'C', &api).is_err(),
        "same drive as source must be rejected"
    );
    assert!(
        validate_warm_cache_target_drive('E', 'C', &api).is_err(),
        "non-NTFS target must be rejected"
    );
    assert!(
        validate_warm_cache_target_drive('F', 'C', &api).is_err(),
        "removable target must be rejected"
    );
}
