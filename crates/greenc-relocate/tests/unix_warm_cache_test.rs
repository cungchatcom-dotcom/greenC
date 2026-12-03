//! T6 tests: Linux & macOS Warm-cache catalogs, safety invariants, and full end-to-end
//! fake-HOME/XDG lifecycle on Linux (discover -> real symlink offload -> Undo -> re-offload -> Cold retire).
//!
//! The fixtures lay files out in the Linux XDG layout, so this file only compiles on Linux (on macOS
//! the catalog resolves `~/Library/Caches`, on Windows the imports would be unused).
#![cfg(target_os = "linux")]

use greenc_core::cache_heat::{CacheHeatPolicy, WARM_CACHE_OFFLOAD_MIN_BYTES};
use greenc_core::config::is_protected_browser_user_data_path;
use greenc_core::models::{DriveInfo, RelocationStatus};
use greenc_core::task::TaskControl;
use greenc_platform::dev_tools::{DevTool, MockDevToolProbe};
use greenc_platform::traits::{
    MockFileLockProbe, MockProcessServiceProbe, MockShellFolderApi, MockVolumeApi,
    NativeReparsePointApi, ReparsePointApi,
};
use greenc_relocate::mover::TransactionalMover;
use greenc_relocate::warm_cache::{
    discover_warm_cache_candidates_for_root, execute_warm_cache_offload_to_root,
    is_relocated_warm_cache_target_path, retire_cold_offloaded_caches,
    validate_warm_cache_target_root, warm_cache_catalog_linux, warm_cache_catalog_macos,
    warm_cache_dev_tool_for_app_id, warm_cache_processes_for_app_id, WarmCacheEnv,
    WarmCacheSkipKind,
};
use greenc_storage::db::GreenCDb;
use std::collections::HashSet;
use std::fs::{self, File, FileTimes};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

const SECS_PER_DAY: u64 = 86_400;
const GIB: u64 = 1024 * 1024 * 1024;

fn write_aged_file(dir: &Path, name: &str, size_bytes: usize, mtime: SystemTime) -> PathBuf {
    fs::create_dir_all(dir).unwrap();
    let file_path = dir.join(name);
    let mut file = File::create(&file_path).unwrap();
    let chunk = vec![0x5Au8; size_bytes.min(64 * 1024)];
    let mut remaining = size_bytes;
    while remaining > 0 {
        let to_write = remaining.min(chunk.len());
        file.write_all(&chunk[..to_write]).unwrap();
        remaining -= to_write;
    }
    file.sync_all().unwrap();
    let times = FileTimes::new().set_modified(mtime).set_accessed(mtime);
    file.set_times(times).unwrap();
    file_path
}

fn age_tree(dir: &Path, mtime: SystemTime) {
    let times = FileTimes::new().set_modified(mtime).set_accessed(mtime);
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            age_tree(&path, mtime);
        } else if let Ok(file) = fs::OpenOptions::new().write(true).open(&path) {
            let _ = file.set_times(times);
        }
    }
}

#[test]
fn linux_and_macos_catalogs_cover_allowlisted_caches_and_never_yield_protected_paths() {
    let linux_env = WarmCacheEnv {
        home: Some(PathBuf::from("/home/alice")),
        xdg_cache_home: Some(PathBuf::from("/home/alice/.cache")),
        xdg_config_home: Some(PathBuf::from("/home/alice/.config")),
        xdg_data_home: Some(PathBuf::from("/home/alice/.local/share")),
        ..Default::default()
    };
    let mac_env = WarmCacheEnv {
        home: Some(PathBuf::from("/Users/alice")),
        ..Default::default()
    };

    let linux_catalog = warm_cache_catalog_linux(&linux_env);
    let mac_catalog = warm_cache_catalog_macos(&mac_env);

    assert!(!linux_catalog.is_empty());
    assert!(!mac_catalog.is_empty());

    // Expected key Linux entries
    let linux_paths: HashSet<PathBuf> = linux_catalog.iter().map(|e| e.path.clone()).collect();
    for expected in [
        "/home/alice/.cache/google-chrome/Default/Cache",
        "/home/alice/.cache/google-chrome/Default/Code Cache",
        "/home/alice/.cache/chromium/Default/Cache",
        "/home/alice/.cache/BraveSoftware/Brave-Browser/Default/Cache",
        "/home/alice/.config/discord/Cache",
        "/home/alice/.config/Slack/Cache",
        "/home/alice/.cargo/registry/cache",
        "/home/alice/.gradle/caches",
        "/home/alice/.npm/_cacache",
        "/home/alice/.cache/pip",
        "/home/alice/.cache/uv",
        "/home/alice/.local/share/pnpm/store",
    ] {
        assert!(
            linux_paths.contains(Path::new(expected)),
            "Linux catalog missing expected allowlisted cache: {expected}"
        );
    }

    // Expected key macOS entries
    let mac_paths: HashSet<PathBuf> = mac_catalog.iter().map(|e| e.path.clone()).collect();
    for expected in [
        "/Users/alice/Library/Caches/Google/Chrome/Default/Cache",
        "/Users/alice/Library/Caches/Google/Chrome/Default/Code Cache",
        "/Users/alice/Library/Caches/Microsoft Edge/Default/Cache",
        "/Users/alice/Library/Caches/BraveSoftware/Brave-Browser/Default/Cache",
        "/Users/alice/Library/Application Support/discord/Cache",
        "/Users/alice/Library/Application Support/Slack/Cache",
        "/Users/alice/.cargo/registry/cache",
        "/Users/alice/.gradle/caches",
        "/Users/alice/.npm/_cacache",
        "/Users/alice/Library/Caches/pip",
        "/Users/alice/Library/Caches/uv",
        "/Users/alice/Library/pnpm/store",
    ] {
        assert!(
            mac_paths.contains(Path::new(expected)),
            "macOS catalog missing expected allowlisted cache: {expected}"
        );
    }

    // Strict safety invariants across BOTH Linux and macOS catalogs
    for catalog in [&linux_catalog, &mac_catalog] {
        let mut slugs = HashSet::new();
        for entry in catalog {
            assert!(
                slugs.insert(entry.slug),
                "duplicate slug in Unix catalog: {}",
                entry.slug
            );
            assert!(
                !is_protected_browser_user_data_path(&entry.path),
                "Unix catalog entry must never hit protected browser path: {}",
                entry.path.display()
            );
            let low = entry.path.to_string_lossy().to_ascii_lowercase();
            assert!(!low.contains("cookies"), "must never target cookies: {low}");
            assert!(
                !low.contains("login data"),
                "must never target login data: {low}"
            );
            assert!(!low.contains("zalo"), "must never target Zalo: {low}");
            assert!(
                !low.ends_with("/.cargo") && !low.contains(".cargo/bin"),
                "must never target ~/.cargo root or bin: {low}"
            );
            assert!(
                !low.contains("credentials.toml"),
                "must never target credentials.toml: {low}"
            );
            assert!(
                !low.contains(".ollama"),
                "must never target ~/.ollama/models: {low}"
            );
            assert!(
                !entry.processes.is_empty(),
                "every catalog entry must specify owning process names: {}",
                entry.slug
            );
        }
    }

    // Verify helper lookups include Unix slugs & process names
    let chrome_procs = warm_cache_processes_for_app_id("warm_cache_chrome_cache");
    assert!(chrome_procs
        .iter()
        .any(|p| p == "google-chrome" || p == "chrome"));
    let chromium_procs = warm_cache_processes_for_app_id("warm_cache_chromium_cache");
    assert!(chromium_procs.iter().any(|p| p == "chromium"));
    assert_eq!(
        warm_cache_dev_tool_for_app_id("warm_cache_cargo_registry_cache"),
        Some(DevTool::Cargo)
    );
}

#[test]
fn unix_warm_cache_target_validation_rejects_same_volume_and_disallowed_fs() {
    let vol = MockVolumeApi::new(vec![
        DriveInfo {
            root: PathBuf::from("/"),
            drive_letter: '/',
            label: "Root".to_string(),
            filesystem: "EXT4".to_string(),
            total_bytes: 100 * GIB,
            free_bytes: 20 * GIB,
            is_system: true,
            is_eligible: true,
            ineligible_reason: None,
        },
        DriveInfo {
            root: PathBuf::from("/mnt/data"),
            drive_letter: 'D',
            label: "Data".to_string(),
            filesystem: "EXT4".to_string(),
            total_bytes: 500 * GIB,
            free_bytes: 200 * GIB,
            is_system: false,
            is_eligible: true,
            ineligible_reason: None,
        },
        DriveInfo {
            root: PathBuf::from("/mnt/usb"),
            drive_letter: 'U',
            label: "USB".to_string(),
            filesystem: "VFAT".to_string(),
            total_bytes: 64 * GIB,
            free_bytes: 50 * GIB,
            is_system: false,
            is_eligible: false,
            ineligible_reason: None,
        },
    ]);

    assert!(validate_warm_cache_target_root(Path::new("/mnt/data"), Path::new("/"), &vol).is_ok());
    assert!(
        validate_warm_cache_target_root(Path::new("/"), Path::new("/"), &vol).is_err(),
        "same volume must be rejected"
    );
    assert!(
        validate_warm_cache_target_root(Path::new("/mnt/usb"), Path::new("/"), &vol).is_err(),
        "vfat must be rejected"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn real_unix_fake_home_warm_cache_discover_offload_undo_and_retire_lifecycle() {
    let src_mount = TempDir::new().unwrap();
    let dst_mount = TempDir::new().unwrap();
    let db_dir = TempDir::new().unwrap();

    let fake_home = src_mount.path().join("home/alice");
    let xdg_cache = fake_home.join(".cache");
    let xdg_config = fake_home.join(".config");
    let xdg_data = fake_home.join(".local/share");

    let now = SystemTime::now();
    let warm_time = now - Duration::from_secs(15 * SECS_PER_DAY);
    let hot_time = now - Duration::from_secs(SECS_PER_DAY);
    let cold_time = now - Duration::from_secs(45 * SECS_PER_DAY);

    let min_bytes = (WARM_CACHE_OFFLOAD_MIN_BYTES as usize) + 64 * 1024;

    // 1. Warm Google Chrome Cache (>= 20 MiB, 15 days idle) -> SHOULD BE OFFLOADED
    let chrome_cache = xdg_cache.join("google-chrome/Default/Cache");
    write_aged_file(&chrome_cache, "data_0", min_bytes, warm_time);

    // 2. Hot Chromium Cache (1 day idle) -> MUST BE SKIPPED (HotInUse)
    let chromium_cache = xdg_cache.join("chromium/Default/Cache");
    write_aged_file(&chromium_cache, "hot_0", min_bytes, hot_time);

    // 3. Cold Cargo Registry Cache (45 days idle) -> MUST BE SKIPPED (ColdForCleanup)
    let cargo_cache = fake_home.join(".cargo/registry/cache");
    write_aged_file(&cargo_cache, "old.crate", min_bytes, cold_time);

    // 4. Protected Chrome Cookies file -> MUST NEVER BE TOUCHED
    let cookies_path = xdg_config.join("google-chrome/Default/Network/Cookies");
    fs::create_dir_all(cookies_path.parent().unwrap()).unwrap();
    fs::write(&cookies_path, b"sqlite-cookies-keep-me").unwrap();

    let env = WarmCacheEnv {
        home: Some(fake_home.clone()),
        xdg_cache_home: Some(xdg_cache.clone()),
        xdg_config_home: Some(xdg_config.clone()),
        xdg_data_home: Some(xdg_data.clone()),
        ..Default::default()
    };

    let vol_api = MockVolumeApi::new(vec![
        DriveInfo {
            root: src_mount.path().to_path_buf(),
            drive_letter: '/',
            label: "Root".to_string(),
            filesystem: "EXT4".to_string(),
            total_bytes: 100 * GIB,
            free_bytes: 20 * GIB,
            is_system: true,
            is_eligible: true,
            ineligible_reason: None,
        },
        DriveInfo {
            root: dst_mount.path().to_path_buf(),
            drive_letter: 'D',
            label: "Data".to_string(),
            filesystem: "EXT4".to_string(),
            total_bytes: 500 * GIB,
            free_bytes: 200 * GIB,
            is_system: false,
            is_eligible: true,
            ineligible_reason: None,
        },
    ]);

    let db = GreenCDb::open(db_dir.path().join("greenc.db")).unwrap();
    let reparse = NativeReparsePointApi;
    let lock_probe = MockFileLockProbe::new();
    let proc_probe = MockProcessServiceProbe::new();
    let shell_api = MockShellFolderApi::new();
    let dev_probe = MockDevToolProbe::idle();
    let ctrl = TaskControl::new();
    let policy = CacheHeatPolicy::default();

    // Step A: Discover Warm caches targeting dst_mount
    let scan = discover_warm_cache_candidates_for_root(
        &env,
        dst_mount.path(),
        &policy,
        now,
        &ctrl,
        &reparse,
        &lock_probe,
        &proc_probe,
        &dev_probe,
    );

    assert_eq!(
        scan.candidates.len(),
        1,
        "only Warm Chrome cache should match"
    );
    let cand = &scan.candidates[0];
    assert_eq!(cand.candidate.id, "warm_cache_chrome_cache");
    assert!(is_relocated_warm_cache_target_path(
        &cand.candidate.default_target_path
    ));
    assert!(
        scan.skipped
            .iter()
            .any(|s| s.slug == "chromium_cache" && s.kind == WarmCacheSkipKind::HotInUse),
        "Hot Chromium cache must be skipped as HotInUse"
    );
    assert!(
        scan.skipped.iter().any(
            |s| s.slug == "cargo_registry_cache" && s.kind == WarmCacheSkipKind::ColdForCleanup
        ),
        "Cold Cargo cache must be skipped as ColdForCleanup"
    );

    // Step B: Real symlink offload to dst_mount
    let offload = execute_warm_cache_offload_to_root(
        scan,
        &[],
        dst_mount.path(),
        None,
        0,
        &db,
        &vol_api,
        &reparse,
        &proc_probe,
        &shell_api,
        &ctrl,
        |_, _, _, _, _, _| {},
    );
    assert_eq!(offload.moved.len(), 1);
    assert!(
        offload.warnings.is_empty(),
        "warnings: {:?}",
        offload.warnings
    );
    let moved_rec = &offload.moved[0].record;
    assert_eq!(moved_rec.status, RelocationStatus::Done);
    assert!(reparse.is_reparse_point(&chrome_cache));
    assert_eq!(
        reparse.get_junction_target(&chrome_cache).unwrap(),
        moved_rec.target_path
    );
    assert_eq!(fs::read(&cookies_path).unwrap(), b"sqlite-cookies-keep-me");

    // Step C: 1-click Undo restores real directory
    let undone = TransactionalMover::undo_relocation(
        moved_rec.id.unwrap(),
        &db,
        &vol_api,
        &reparse,
        &shell_api,
        &proc_probe,
        &ctrl,
    )
    .expect("1-click Undo should restore Unix warm cache");
    assert_eq!(undone.status, RelocationStatus::Undone);
    assert!(!reparse.is_reparse_point(&chrome_cache));
    assert!(chrome_cache.join("data_0").exists());
    assert!(!moved_rec.target_path.exists());

    // Step D: Re-offload, age to Cold (>= 30 days), and retire
    age_tree(&chrome_cache, warm_time);
    let scan2 = discover_warm_cache_candidates_for_root(
        &env,
        dst_mount.path(),
        &policy,
        now,
        &ctrl,
        &reparse,
        &lock_probe,
        &proc_probe,
        &dev_probe,
    );
    let offload2 = execute_warm_cache_offload_to_root(
        scan2,
        &[],
        dst_mount.path(),
        None,
        0,
        &db,
        &vol_api,
        &reparse,
        &proc_probe,
        &shell_api,
        &ctrl,
        |_, _, _, _, _, _| {},
    );
    assert_eq!(offload2.moved.len(), 1);
    let moved_target = offload2.moved[0].target_path.clone();
    let moved_id = offload2.moved[0].record.id.unwrap();

    // Age target tree so it becomes Cold (45 days idle)
    age_tree(&moved_target, cold_time);

    let retire = retire_cold_offloaded_caches(
        &db,
        &reparse,
        &proc_probe,
        &dev_probe,
        &lock_probe,
        &policy,
        now,
        &ctrl,
        false,
    );
    assert_eq!(
        retire.retired.len(),
        1,
        "Cold offloaded cache should be retired"
    );
    assert_eq!(retire.retired[0].record_id, moved_id);
    assert!(!reparse.is_reparse_point(&chrome_cache));
    assert!(!chrome_cache.exists());
    assert!(!moved_target.exists());
    let rows = db.list_relocations(None).unwrap();
    let retired_row = rows.iter().find(|r| r.id == Some(moved_id)).unwrap();
    assert_eq!(retired_row.status, RelocationStatus::Retired);
    assert_eq!(fs::read(&cookies_path).unwrap(), b"sqlite-cookies-keep-me");
}
