//! Integration tests for Phase 1 heat gating in `PresetProfiles`.

use greenc_core::cache_heat::CacheCleanAgeMode;
use greenc_core::task::TaskControl;
use greenc_platform::dev_tools::BusyToolsStatus;
use greenc_platform::traits::FileLockProbe;
use greenc_vault::cache_units::{DEFAULT_DEV_CACHE_MIN_AGE_SECS, WARM_DEV_CACHE_MIN_AGE_SECS};
use greenc_vault::profiles::PresetProfiles;
use std::collections::HashSet;
use std::fs::FileTimes;
use std::path::Path;
use std::time::{Duration, SystemTime};
use tempfile::tempdir;

const DAY: u64 = 86_400;

struct NeverLockedProbe;
impl FileLockProbe for NeverLockedProbe {
    fn is_file_locked(&self, _path: &Path) -> bool {
        false
    }
}

fn idle_tools() -> BusyToolsStatus {
    BusyToolsStatus::idle()
}

fn write_aged_file(path: &Path, contents: &[u8], age_secs: u64, now: SystemTime) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, contents).unwrap();
    let ts = now - Duration::from_secs(age_secs);
    let f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    f.set_times(FileTimes::new().set_modified(ts).set_accessed(ts))
        .unwrap();
}

#[test]
fn dev_cache_constants_and_profile_metadata_updated() {
    assert_eq!(DEFAULT_DEV_CACHE_MIN_AGE_SECS, 30 * DAY);
    assert_eq!(WARM_DEV_CACHE_MIN_AGE_SECS, 7 * DAY);
    assert_eq!(greenc_scanner::zalo::ZALO_CACHE_MIN_AGE_SECS, 300);

    let pkg = PresetProfiles::get_by_id("package_managers").unwrap();
    assert_eq!(pkg.min_file_age_seconds, 30 * DAY);
    assert!(
        pkg.description.contains("30 ngày"),
        "package_managers description should mention 30 ngày, got: {}",
        pkg.description
    );

    // Non-cache profiles keep their original file-age thresholds unchanged.
    assert_eq!(
        PresetProfiles::get_by_id("windows_temp")
            .unwrap()
            .min_file_age_seconds,
        60
    );
    assert_eq!(
        PresetProfiles::get_by_id("crash_dumps")
            .unwrap()
            .min_file_age_seconds,
        60
    );
    assert_eq!(
        PresetProfiles::get_by_id("app_logs")
            .unwrap()
            .min_file_age_seconds,
        86_400
    );
    assert_eq!(
        PresetProfiles::get_by_id("old_versions")
            .unwrap()
            .min_file_age_seconds,
        86_400
    );
}

#[test]
fn browser_cache_hot_and_warm_skipped_under_cold_only_warm_cleaned_under_include_warm() {
    let dir = tempdir().unwrap();
    let now = SystemTime::now();
    let ctrl = TaskControl::new();
    let lock = NeverLockedProbe;
    let busy = idle_tools();
    let profile = PresetProfiles::get_by_id("browser_cache").unwrap();

    let hot_root = dir.path().join("chrome_hot/Cache");
    let warm_root = dir.path().join("edge_warm/Cache");
    let cold_root = dir.path().join("brave_cold/Cache");

    write_aged_file(&hot_root.join("f_hot.bin"), b"hot", 2 * DAY, now);
    // Mix an old file into hot_root: whole-directory gating must still classify hot_root as Hot.
    write_aged_file(&hot_root.join("f_old_in_hot.bin"), b"old", 60 * DAY, now);
    write_aged_file(&warm_root.join("f_warm.bin"), b"warm", 15 * DAY, now);
    write_aged_file(&cold_root.join("f_cold.bin"), b"cold", 45 * DAY, now);

    let roots = vec![hot_root.clone(), warm_root.clone(), cold_root.clone()];

    // ColdOnly (and default scan_profile_dirs_as_units): ONLY cold_root yields units.
    let cold_units = PresetProfiles::scan_profile_dirs_as_units_with_mode(
        &profile,
        &roots,
        now,
        CacheCleanAgeMode::ColdOnly,
        &ctrl,
        &lock,
        &busy,
    );
    assert_eq!(cold_units.len(), 1);
    assert_eq!(cold_units[0].root_path, cold_root.join("f_cold.bin"));

    let default_units =
        PresetProfiles::scan_profile_dirs_as_units(&profile, &roots, now, &ctrl, &lock, &busy);
    assert_eq!(default_units.len(), 1);
    assert_eq!(default_units[0].root_path, cold_root.join("f_cold.bin"));

    // IncludeWarm: warm_root + cold_root yield units; hot_root (even its 60d file!) stays untouched.
    let warm_units = PresetProfiles::scan_profile_dirs_as_units_with_mode(
        &profile,
        &roots,
        now,
        CacheCleanAgeMode::IncludeWarm,
        &ctrl,
        &lock,
        &busy,
    );
    assert_eq!(warm_units.len(), 2);
    let paths: HashSet<_> = warm_units.iter().map(|u| u.root_path.clone()).collect();
    assert!(paths.contains(&warm_root.join("f_warm.bin")));
    assert!(paths.contains(&cold_root.join("f_cold.bin")));
    assert!(!paths.contains(&hot_root.join("f_old_in_hot.bin")));
}

#[test]
fn chat_media_respects_heat_gating_modes() {
    let dir = tempdir().unwrap();
    let now = SystemTime::now();
    let ctrl = TaskControl::new();
    let lock = NeverLockedProbe;
    let busy = idle_tools();
    let profile = PresetProfiles::get_by_id("chat_media").unwrap();

    let warm_root = dir.path().join("discord/Cache");
    let cold_root = dir.path().join("Slack/Cache");

    write_aged_file(&warm_root.join("media.cache"), b"warm", 12 * DAY, now);
    write_aged_file(&cold_root.join("stale.cache"), b"cold", 40 * DAY, now);

    let roots = vec![warm_root.clone(), cold_root.clone()];

    let cold_units = PresetProfiles::scan_profile_dirs_as_units_with_mode(
        &profile,
        &roots,
        now,
        CacheCleanAgeMode::ColdOnly,
        &ctrl,
        &lock,
        &busy,
    );
    assert_eq!(cold_units.len(), 1);
    assert_eq!(cold_units[0].root_path, cold_root.join("stale.cache"));

    let include_warm_units = PresetProfiles::scan_profile_dirs_as_units_with_mode(
        &profile,
        &roots,
        now,
        CacheCleanAgeMode::IncludeWarm,
        &ctrl,
        &lock,
        &busy,
    );
    assert_eq!(include_warm_units.len(), 2);
}

#[cfg(unix)]
#[test]
fn symlinked_cache_root_is_skipped_in_all_modes() {
    let dir = tempdir().unwrap();
    let now = SystemTime::now();
    let ctrl = TaskControl::new();
    let lock = NeverLockedProbe;
    let busy = idle_tools();
    let profile = PresetProfiles::get_by_id("browser_cache").unwrap();

    let relocated_target = dir.path().join("secondary_drive/cache_chrome");
    let link_root = dir.path().join("chrome_linked/Cache");
    write_aged_file(&relocated_target.join("old.bin"), b"cold", 60 * DAY, now);
    std::fs::create_dir_all(link_root.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&relocated_target, &link_root).unwrap();

    for mode in [CacheCleanAgeMode::ColdOnly, CacheCleanAgeMode::IncludeWarm] {
        let units = PresetProfiles::scan_profile_dirs_as_units_with_mode(
            &profile,
            std::slice::from_ref(&link_root),
            now,
            mode,
            &ctrl,
            &lock,
            &busy,
        );
        assert!(
            units.is_empty(),
            "symlinked cache root must never be scanned in mode {mode:?}"
        );
    }
}

#[test]
fn browser_profile_and_cookie_paths_remain_strictly_protected() {
    let dir = tempdir().unwrap();
    let now = SystemTime::now();
    let ctrl = TaskControl::new();
    let lock = NeverLockedProbe;
    let busy = idle_tools();
    let profile = PresetProfiles::get_by_id("browser_cache").unwrap();

    // Even if a Chrome User Data/Default profile dir is 90 days old, it must NEVER be scanned.
    let profile_root = dir.path().join("Google/Chrome/User Data/Default");
    write_aged_file(
        &profile_root.join("Cookies"),
        b"secret-cookie",
        90 * DAY,
        now,
    );
    write_aged_file(
        &profile_root.join("Login Data"),
        b"secret-login",
        90 * DAY,
        now,
    );
    write_aged_file(
        &profile_root.join("History"),
        b"secret-history",
        90 * DAY,
        now,
    );

    // Even inside a Cold cache directory, protected filenames (Cookies, Login Data) must be skipped.
    let cold_cache = dir.path().join("Google/Chrome/User Data/Default/Cache");
    write_aged_file(&cold_cache.join("Cookies"), b"do-not-delete", 90 * DAY, now);
    write_aged_file(&cold_cache.join("data_1"), b"safe-cache", 90 * DAY, now);

    for mode in [CacheCleanAgeMode::ColdOnly, CacheCleanAgeMode::IncludeWarm] {
        let profile_units = PresetProfiles::scan_profile_dirs_as_units_with_mode(
            &profile,
            std::slice::from_ref(&profile_root),
            now,
            mode,
            &ctrl,
            &lock,
            &busy,
        );
        assert!(
            profile_units.is_empty(),
            "protected browser profile dir must never yield units in {mode:?}"
        );

        let cache_units = PresetProfiles::scan_profile_dirs_as_units_with_mode(
            &profile,
            std::slice::from_ref(&cold_cache),
            now,
            mode,
            &ctrl,
            &lock,
            &busy,
        );
        assert_eq!(cache_units.len(), 1);
        assert_eq!(cache_units[0].root_path, cold_cache.join("data_1"));
    }
}

#[test]
fn package_managers_20_day_unit_skipped_in_cold_only_cleaned_in_include_warm() {
    let dir = tempdir().unwrap();
    let now = SystemTime::now();
    let ctrl = TaskControl::new();
    let lock = NeverLockedProbe;
    let busy = idle_tools();
    let profile = PresetProfiles::get_by_id("package_managers").unwrap();

    let cargo_cache = dir.path().join(".cargo/registry/cache");
    let index_dir = cargo_cache.join("index.crates.io-test");
    let hot_crate = index_dir.join("hot-0.1.0.crate");
    let warm_crate = index_dir.join("warm-0.1.0.crate");
    let cold_crate = index_dir.join("cold-0.1.0.crate");

    write_aged_file(&hot_crate, b"hot-crate", 3 * DAY, now);
    write_aged_file(&warm_crate, b"warm-crate", 20 * DAY, now);
    write_aged_file(&cold_crate, b"cold-crate", 40 * DAY, now);

    let cold_units = PresetProfiles::scan_profile_dirs_as_units_with_mode(
        &profile,
        std::slice::from_ref(&cargo_cache),
        now,
        CacheCleanAgeMode::ColdOnly,
        &ctrl,
        &lock,
        &busy,
    );
    let cold_paths: HashSet<_> = cold_units.iter().map(|u| u.root_path.clone()).collect();
    assert!(cold_paths.contains(&cold_crate));
    assert!(!cold_paths.contains(&warm_crate));
    assert!(!cold_paths.contains(&hot_crate));

    let warm_units = PresetProfiles::scan_profile_dirs_as_units_with_mode(
        &profile,
        &[cargo_cache],
        now,
        CacheCleanAgeMode::IncludeWarm,
        &ctrl,
        &lock,
        &busy,
    );
    let warm_paths: HashSet<_> = warm_units.iter().map(|u| u.root_path.clone()).collect();
    assert!(warm_paths.contains(&cold_crate));
    assert!(warm_paths.contains(&warm_crate));
    assert!(!warm_paths.contains(&hot_crate));
}

#[test]
fn windows_temp_still_uses_60s_age_without_30_day_heat_gate() {
    let dir = tempdir().unwrap();
    let now = SystemTime::now();
    let ctrl = TaskControl::new();
    let lock = NeverLockedProbe;
    let busy = idle_tools();
    let profile = PresetProfiles::get_by_id("windows_temp").unwrap();

    let temp_dir = dir.path().join("Temp");
    let old_temp = temp_dir.join("scratch.tmp");
    write_aged_file(&old_temp, b"temp", 300, now);

    let units = PresetProfiles::scan_profile_dirs_as_units_with_mode(
        &profile,
        &[temp_dir],
        now,
        CacheCleanAgeMode::ColdOnly,
        &ctrl,
        &lock,
        &busy,
    );
    assert_eq!(units.len(), 1);
    assert_eq!(units[0].root_path, old_temp);
}
