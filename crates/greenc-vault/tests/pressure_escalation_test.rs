//! Tests for Phase 3 T3: Disk-pressure escalation (`EmergencyAll` Hot cache scanning + browser profile protection).
#![cfg_attr(not(unix), allow(unused_imports, dead_code, unused_variables))]

use greenc_core::cache_heat::CacheCleanAgeMode;
use greenc_core::config::is_protected_browser_user_data_path;
use greenc_core::task::TaskControl;
use greenc_platform::dev_tools::BusyToolsStatus;
use greenc_platform::traits::MockFileLockProbe;
use greenc_vault::profiles::PresetProfiles;
use std::fs::{self, File, FileTimes};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

const DAY: u64 = 86_400;

fn write_file_with_age(dir: &Path, name: &str, size: u64, ts: SystemTime) -> PathBuf {
    fs::create_dir_all(dir).unwrap();
    let p = dir.join(name);
    let f = File::create(&p).unwrap();
    f.set_len(size).unwrap();
    f.set_times(FileTimes::new().set_modified(ts).set_accessed(ts))
        .unwrap();
    p
}

#[test]
fn emergency_all_scans_hot_regenerable_cache_while_protecting_browser_profiles_and_cookies() {
    let tmp = TempDir::new().unwrap();
    let now = SystemTime::now();
    let hot_ts = now - Duration::from_secs(DAY);

    let profile_root = tmp
        .path()
        .join("AppData/Local/Google/Chrome/User Data/Default");
    let hot_cache_dir = profile_root.join("Cache");
    let hot_cache_file = write_file_with_age(&hot_cache_dir, "data_0", 4096, hot_ts);

    // Sensitive browser profile/cookie files right next to Cache (and even inside a misconfigured target)
    let cookies = write_file_with_age(&profile_root, "Cookies", 2048, hot_ts);
    let login_data = write_file_with_age(&profile_root, "Login Data", 2048, hot_ts);
    let prefs = write_file_with_age(&profile_root, "Preferences", 2048, hot_ts);
    assert!(is_protected_browser_user_data_path(&profile_root));
    assert!(is_protected_browser_user_data_path(&cookies));
    assert!(is_protected_browser_user_data_path(&login_data));
    assert!(is_protected_browser_user_data_path(&prefs));

    let profile = PresetProfiles::get_by_id("browser_cache").unwrap();
    let target_dirs = vec![profile_root.clone(), hot_cache_dir.clone()];
    let ctrl = TaskControl::new();
    let locks = MockFileLockProbe::new();
    let busy = BusyToolsStatus::idle();

    // ColdOnly and IncludeWarm skip Hot cache AND skip protected profile root.
    let cold_units = PresetProfiles::scan_profile_dirs_as_units_with_mode(
        &profile,
        &target_dirs,
        now,
        CacheCleanAgeMode::ColdOnly,
        &ctrl,
        &locks,
        &busy,
    );
    assert!(cold_units.is_empty(), "ColdOnly must skip Hot cache");

    let warm_units = PresetProfiles::scan_profile_dirs_as_units_with_mode(
        &profile,
        &target_dirs,
        now,
        CacheCleanAgeMode::IncludeWarm,
        &ctrl,
        &locks,
        &busy,
    );
    assert!(warm_units.is_empty(), "IncludeWarm must skip Hot cache");

    // Stage 4 (EmergencyAll) includes Hot regenerable cache files, NEVER profile/cookies!
    let emergency_units = PresetProfiles::scan_profile_dirs_as_units_with_mode(
        &profile,
        &target_dirs,
        now,
        CacheCleanAgeMode::EmergencyAll,
        &ctrl,
        &locks,
        &busy,
    );
    assert_eq!(emergency_units.len(), 1);
    assert_eq!(emergency_units[0].root_path, hot_cache_file);
    assert!(emergency_units
        .iter()
        .all(|u| !is_protected_browser_user_data_path(&u.root_path)));
}

#[cfg(unix)]
#[test]
fn emergency_all_still_skips_symlinked_cache_roots() {
    let tmp = TempDir::new().unwrap();
    let now = SystemTime::now();
    let hot_ts = now - Duration::from_secs(DAY);

    let offloaded_target = tmp.path().join("disk2/GreenC/Relocated/cache_chrome_cache");
    write_file_with_age(&offloaded_target, "data_0", 4096, hot_ts);

    let link_parent = tmp.path().join("home/.cache/google-chrome/Default");
    fs::create_dir_all(&link_parent).unwrap();
    let link_cache = link_parent.join("Cache");
    std::os::unix::fs::symlink(&offloaded_target, &link_cache).unwrap();

    let profile = PresetProfiles::get_by_id("browser_cache").unwrap();
    let units = PresetProfiles::scan_profile_dirs_as_units_with_mode(
        &profile,
        &[link_cache],
        now,
        CacheCleanAgeMode::EmergencyAll,
        &TaskControl::new(),
        &MockFileLockProbe::new(),
        &BusyToolsStatus::idle(),
    );
    assert!(
        units.is_empty(),
        "EmergencyAll must still skip symlinked/junctioned cache roots"
    );
}
