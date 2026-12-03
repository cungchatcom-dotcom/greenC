//! Unit and integration tests for Phase 3 T2: Cold retirement of offloaded Warm caches.
#![cfg_attr(not(unix), allow(unused_imports, dead_code, unused_variables))]

use chrono::Utc;
use greenc_core::cache_heat::{CacheHeat, CacheHeatPolicy};
use greenc_core::models::{
    RelocationHealthStatus, RelocationRecord, RelocationStatus, RelocationStrategyKind,
};
use greenc_core::task::TaskControl;
use greenc_platform::dev_tools::{DevTool, MockDevToolProbe};
use greenc_platform::traits::{
    MockFileLockProbe, MockProcessServiceProbe, MockReparsePointApi, NativeReparsePointApi,
    ReparsePointApi,
};
use greenc_relocate::warm_cache::{
    is_relocated_warm_cache_target_path, retire_cold_offloaded_caches, RetirementSkipKind,
};
use greenc_storage::db::GreenCDb;
use std::fs::{self, File, FileTimes};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

const DAY: u64 = 86_400;

fn create_file_with_age(dir: &Path, name: &str, bytes: u64, mtime: SystemTime) -> PathBuf {
    fs::create_dir_all(dir).unwrap();
    let path = dir.join(name);
    let file = File::create(&path).unwrap();
    file.set_len(bytes).unwrap();
    let times = FileTimes::new().set_modified(mtime).set_accessed(mtime);
    file.set_times(times).unwrap();
    path
}

fn save_warm_record(
    db: &GreenCDb,
    app_id: &str,
    app_name: &str,
    source: &Path,
    target: &Path,
    size_bytes: u64,
    processes: &[&str],
) -> i64 {
    db.save_relocation(&RelocationRecord {
        id: None,
        app_id: app_id.to_string(),
        app_name: app_name.to_string(),
        strategy: RelocationStrategyKind::Junction,
        source_path: source.to_path_buf(),
        target_path: target.to_path_buf(),
        size_bytes,
        status: RelocationStatus::Done,
        health_status: RelocationHealthStatus::Healthy,
        process_names: processes.iter().map(|s| (*s).to_string()).collect(),
        created_at: Utc::now(),
        detail: None,
    })
    .unwrap()
}

fn reload(db: &GreenCDb, id: i64) -> RelocationRecord {
    db.list_relocations(None)
        .unwrap()
        .into_iter()
        .find(|r| r.id == Some(id))
        .unwrap()
}

#[test]
fn target_path_guard_only_accepts_greenc_relocated_cache_tree() {
    assert!(is_relocated_warm_cache_target_path(Path::new(
        r"D:\GreenC\Relocated\cache_chrome_cache"
    )));
    assert!(is_relocated_warm_cache_target_path(Path::new(
        "/mnt/data/GreenC/Relocated/cache_discord_cache"
    )));
    assert!(!is_relocated_warm_cache_target_path(Path::new(
        r"D:\GreenC\Relocated\discord"
    )));
    assert!(!is_relocated_warm_cache_target_path(Path::new(
        r"D:\GreenC\Relocated\cache_"
    )));
    assert!(!is_relocated_warm_cache_target_path(Path::new(
        "/mnt/data/GreenC/Relocated/cache_foo/../other"
    )));
    assert!(!is_relocated_warm_cache_target_path(Path::new(
        "/home/user/Documents"
    )));
}

#[test]
fn retire_keeps_hot_and_warm_offloaded_caches() {
    let tmp = TempDir::new().unwrap();
    let db = GreenCDb::open(tmp.path().join("greenc.db")).unwrap();
    let reparse = MockReparsePointApi::new();
    let now = SystemTime::now();

    let hot_src = tmp.path().join("src/hot_cache");
    let hot_tgt = tmp.path().join("disk2/GreenC/Relocated/cache_chrome_cache");
    create_file_with_age(&hot_tgt, "f1.bin", 4096, now - Duration::from_secs(2 * DAY));
    reparse.create_junction(&hot_src, &hot_tgt).unwrap();
    let hot_id = save_warm_record(
        &db,
        "warm_cache_chrome_cache",
        "Google Chrome Cache",
        &hot_src,
        &hot_tgt,
        4096,
        &["chrome.exe"],
    );

    let warm_src = tmp.path().join("src/warm_cache");
    let warm_tgt = tmp.path().join("disk2/GreenC/Relocated/cache_edge_cache");
    create_file_with_age(
        &warm_tgt,
        "f2.bin",
        8192,
        now - Duration::from_secs(15 * DAY),
    );
    reparse.create_junction(&warm_src, &warm_tgt).unwrap();
    let warm_id = save_warm_record(
        &db,
        "warm_cache_edge_cache",
        "Microsoft Edge Cache",
        &warm_src,
        &warm_tgt,
        8192,
        &["msedge.exe"],
    );

    let report = retire_cold_offloaded_caches(
        &db,
        &reparse,
        &MockProcessServiceProbe::new(),
        &MockDevToolProbe::idle(),
        &MockFileLockProbe::new(),
        &CacheHeatPolicy::default(),
        now,
        &TaskControl::new(),
        false,
    );

    assert!(report.retired.is_empty());
    assert!(report.skipped_with_reason.is_empty());
    assert_eq!(report.kept.len(), 2);
    assert!(report
        .kept
        .iter()
        .any(|k| k.record_id == hot_id && k.heat == CacheHeat::Hot));
    assert!(report
        .kept
        .iter()
        .any(|k| k.record_id == warm_id && k.heat == CacheHeat::Warm));
    assert_eq!(reload(&db, hot_id).status, RelocationStatus::Done);
    assert_eq!(reload(&db, warm_id).status, RelocationStatus::Done);
    assert!(hot_tgt.exists());
    assert!(warm_tgt.exists());
    assert!(reparse.is_reparse_point(&hot_src));
    assert!(reparse.is_reparse_point(&warm_src));
}

#[cfg(unix)]
#[test]
fn retire_cold_offloaded_cache_removes_real_symlink_deletes_target_marks_retired_and_records_savings(
) {
    let tmp = TempDir::new().unwrap();
    let db = GreenCDb::open(tmp.path().join("greenc.db")).unwrap();
    let reparse = NativeReparsePointApi;
    let now = SystemTime::now();

    let src_parent = tmp.path().join("home/.cache/google-chrome/Default");
    fs::create_dir_all(&src_parent).unwrap();
    let src = src_parent.join("Cache");
    let tgt = tmp
        .path()
        .join("mnt/data/GreenC/Relocated/cache_chrome_cache");
    create_file_with_age(&tgt, "data_0", 16_384, now - Duration::from_secs(45 * DAY));
    reparse.create_junction(&src, &tgt).unwrap();

    let rec_id = save_warm_record(
        &db,
        "warm_cache_chrome_cache",
        "Google Chrome Cache",
        &src,
        &tgt,
        16_384,
        &["chrome"],
    );

    let report = retire_cold_offloaded_caches(
        &db,
        &reparse,
        &MockProcessServiceProbe::new(),
        &MockDevToolProbe::idle(),
        &MockFileLockProbe::new(),
        &CacheHeatPolicy::default(),
        now,
        &TaskControl::new(),
        false,
    );

    assert_eq!(report.retired.len(), 1);
    assert_eq!(report.retired[0].record_id, rec_id);
    assert_eq!(report.retired[0].bytes_freed, 16_384);
    assert_eq!(report.total_reclaimed_bytes, 16_384);
    assert!(report.kept.is_empty());
    assert!(report.skipped_with_reason.is_empty());

    assert!(
        fs::symlink_metadata(&src).is_err(),
        "symlink must be removed"
    );
    assert!(!tgt.exists(), "offloaded target directory must be deleted");
    assert_eq!(reload(&db, rec_id).status, RelocationStatus::Retired);
    assert!(db.list_relocations(Some("done")).unwrap().is_empty());

    // Savings event with source_kind = "retire" recorded.
    let events = db.query_savings_events().unwrap();
    assert!(
        events
            .iter()
            .any(|e| e.source_kind == "retire" && e.bytes_freed == 16_384),
        "expected savings event with source_kind='retire': {events:?}"
    );
}

#[test]
fn retire_skips_running_app_and_busy_dev_tool() {
    let tmp = TempDir::new().unwrap();
    let db = GreenCDb::open(tmp.path().join("greenc.db")).unwrap();
    let reparse = MockReparsePointApi::new();
    let now = SystemTime::now();

    let app_src = tmp.path().join("src/discord_cache");
    let app_tgt = tmp
        .path()
        .join("disk2/GreenC/Relocated/cache_discord_cache");
    create_file_with_age(&app_tgt, "f.bin", 4096, now - Duration::from_secs(40 * DAY));
    reparse.create_junction(&app_src, &app_tgt).unwrap();
    let app_id = save_warm_record(
        &db,
        "warm_cache_discord_cache",
        "Discord Cache",
        &app_src,
        &app_tgt,
        4096,
        &["discord.exe"],
    );

    let dev_src = tmp.path().join("src/cargo_cache");
    let dev_tgt = tmp
        .path()
        .join("disk2/GreenC/Relocated/cache_cargo_registry_cache");
    create_file_with_age(
        &dev_tgt,
        "c.crate",
        4096,
        now - Duration::from_secs(40 * DAY),
    );
    reparse.create_junction(&dev_src, &dev_tgt).unwrap();
    let dev_id = save_warm_record(
        &db,
        "warm_cache_cargo_registry_cache",
        "Cargo Registry Cache",
        &dev_src,
        &dev_tgt,
        4096,
        &["cargo.exe"],
    );

    let proc_probe = MockProcessServiceProbe::new();
    proc_probe.set_process_running("discord.exe", true);
    let dev_probe = MockDevToolProbe::with_busy([DevTool::Cargo]);

    let report = retire_cold_offloaded_caches(
        &db,
        &reparse,
        &proc_probe,
        &dev_probe,
        &MockFileLockProbe::new(),
        &CacheHeatPolicy::default(),
        now,
        &TaskControl::new(),
        false,
    );

    assert!(report.retired.is_empty());
    assert_eq!(report.skipped_with_reason.len(), 2);
    assert!(report
        .skipped_with_reason
        .iter()
        .any(|s| s.record_id == app_id && s.kind == RetirementSkipKind::ProcessRunning));
    assert!(report
        .skipped_with_reason
        .iter()
        .any(|s| s.record_id == dev_id && s.kind == RetirementSkipKind::DevToolBusy));
    assert_eq!(reload(&db, app_id).status, RelocationStatus::Done);
    assert_eq!(reload(&db, dev_id).status, RelocationStatus::Done);
    assert!(app_tgt.exists() && dev_tgt.exists());
}

#[test]
fn retire_skips_when_file_is_locked() {
    let tmp = TempDir::new().unwrap();
    let db = GreenCDb::open(tmp.path().join("greenc.db")).unwrap();
    let reparse = MockReparsePointApi::new();
    let now = SystemTime::now();

    let src = tmp.path().join("src/slack_cache");
    let tgt = tmp.path().join("disk2/GreenC/Relocated/cache_slack_cache");
    let locked_file =
        create_file_with_age(&tgt, "index", 2048, now - Duration::from_secs(50 * DAY));
    reparse.create_junction(&src, &tgt).unwrap();
    let id = save_warm_record(
        &db,
        "warm_cache_slack_cache",
        "Slack Cache",
        &src,
        &tgt,
        2048,
        &["slack.exe"],
    );

    let lock_probe = MockFileLockProbe::new();
    lock_probe.lock(&locked_file);

    let report = retire_cold_offloaded_caches(
        &db,
        &reparse,
        &MockProcessServiceProbe::new(),
        &MockDevToolProbe::idle(),
        &lock_probe,
        &CacheHeatPolicy::default(),
        now,
        &TaskControl::new(),
        false,
    );

    assert!(report.retired.is_empty());
    assert_eq!(report.skipped_with_reason.len(), 1);
    assert_eq!(
        report.skipped_with_reason[0].kind,
        RetirementSkipKind::FileLocked
    );
    assert_eq!(reload(&db, id).status, RelocationStatus::Done);
    assert!(tgt.exists());
}

#[test]
fn retire_refuses_protected_browser_profile_and_outside_tree_paths() {
    let tmp = TempDir::new().unwrap();
    let db = GreenCDb::open(tmp.path().join("greenc.db")).unwrap();
    let reparse = MockReparsePointApi::new();
    let now = SystemTime::now();

    // Protected browser User Data path as source
    let prot_src = tmp
        .path()
        .join("AppData/Local/Google/Chrome/User Data/Default");
    let prot_tgt = tmp
        .path()
        .join("disk2/GreenC/Relocated/cache_chrome_profile");
    create_file_with_age(
        &prot_tgt,
        "Cookies",
        1024,
        now - Duration::from_secs(60 * DAY),
    );
    reparse.create_junction(&prot_src, &prot_tgt).unwrap();
    let prot_id = save_warm_record(
        &db,
        "warm_cache_chrome_profile",
        "Chrome Profile",
        &prot_src,
        &prot_tgt,
        1024,
        &[],
    );

    // Target path outside GreenC/Relocated/cache_*
    let out_src = tmp.path().join("src/random_cache");
    let out_tgt = tmp.path().join("disk2/ImportantUserDocs");
    create_file_with_age(
        &out_tgt,
        "doc.txt",
        1024,
        now - Duration::from_secs(60 * DAY),
    );
    reparse.create_junction(&out_src, &out_tgt).unwrap();
    let out_id = save_warm_record(
        &db,
        "warm_cache_random_cache",
        "Random",
        &out_src,
        &out_tgt,
        1024,
        &[],
    );

    let report = retire_cold_offloaded_caches(
        &db,
        &reparse,
        &MockProcessServiceProbe::new(),
        &MockDevToolProbe::idle(),
        &MockFileLockProbe::new(),
        &CacheHeatPolicy::default(),
        now,
        &TaskControl::new(),
        false,
    );

    assert!(report.retired.is_empty());
    assert_eq!(report.skipped_with_reason.len(), 2);
    assert!(report
        .skipped_with_reason
        .iter()
        .any(|s| s.record_id == prot_id && s.kind == RetirementSkipKind::ProtectedPath));
    assert!(report
        .skipped_with_reason
        .iter()
        .any(|s| s.record_id == out_id && s.kind == RetirementSkipKind::OutsideRelocatedTree));
    assert!(prot_tgt.exists() && out_tgt.exists());
    assert!(reparse.is_reparse_point(&prot_src));
    assert!(reparse.is_reparse_point(&out_src));
}

#[test]
fn retire_dry_run_changes_nothing() {
    let tmp = TempDir::new().unwrap();
    let db = GreenCDb::open(tmp.path().join("greenc.db")).unwrap();
    let reparse = MockReparsePointApi::new();
    let now = SystemTime::now();

    let src = tmp.path().join("src/brave_cache");
    let tgt = tmp.path().join("disk2/GreenC/Relocated/cache_brave_cache");
    create_file_with_age(&tgt, "f.bin", 4096, now - Duration::from_secs(35 * DAY));
    reparse.create_junction(&src, &tgt).unwrap();
    let id = save_warm_record(
        &db,
        "warm_cache_brave_cache",
        "Brave Cache",
        &src,
        &tgt,
        4096,
        &[],
    );

    let report = retire_cold_offloaded_caches(
        &db,
        &reparse,
        &MockProcessServiceProbe::new(),
        &MockDevToolProbe::idle(),
        &MockFileLockProbe::new(),
        &CacheHeatPolicy::default(),
        now,
        &TaskControl::new(),
        true,
    );

    assert_eq!(report.retired.len(), 1);
    assert!(report.retired[0].dry_run);
    assert_eq!(reload(&db, id).status, RelocationStatus::Done);
    assert!(tgt.exists());
    assert!(reparse.is_reparse_point(&src));
    assert!(db.query_savings_events().unwrap().is_empty());
}

#[cfg(unix)]
#[test]
fn retire_partial_failure_marks_needs_review_and_leaves_no_dangling_link() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new().unwrap();
    let db = GreenCDb::open(tmp.path().join("greenc.db")).unwrap();
    let reparse = NativeReparsePointApi;
    let now = SystemTime::now();

    let src_parent = tmp.path().join("src");
    fs::create_dir_all(&src_parent).unwrap();
    let src = src_parent.join("Cache");
    let tgt = tmp.path().join("disk2/GreenC/Relocated/cache_coccoc_cache");
    let nested = tgt.join("sub");
    create_file_with_age(
        &nested,
        "locked.bin",
        2048,
        now - Duration::from_secs(40 * DAY),
    );
    reparse.create_junction(&src, &tgt).unwrap();

    let id = save_warm_record(
        &db,
        "warm_cache_coccoc_cache",
        "Cốc Cốc Cache",
        &src,
        &tgt,
        2048,
        &[],
    );

    // Make `nested` read-only so unlinking `locked.bin` fails with PermissionDenied
    // after the symlink has already been removed.
    fs::set_permissions(&nested, fs::Permissions::from_mode(0o555)).unwrap();

    let report = retire_cold_offloaded_caches(
        &db,
        &reparse,
        &MockProcessServiceProbe::new(),
        &MockDevToolProbe::idle(),
        &MockFileLockProbe::new(),
        &CacheHeatPolicy::default(),
        now,
        &TaskControl::new(),
        false,
    );

    // Restore permissions before asserting so TempDir cleanup always succeeds.
    let _ = fs::set_permissions(&nested, fs::Permissions::from_mode(0o755));

    assert!(report.retired.is_empty());
    assert_eq!(report.skipped_with_reason.len(), 1);
    assert_eq!(
        report.skipped_with_reason[0].kind,
        RetirementSkipKind::DeleteFailedNeedsReview
    );
    assert!(
        fs::symlink_metadata(&src).is_err(),
        "must not leave a dangling link after link removal"
    );
    assert_eq!(reload(&db, id).status, RelocationStatus::NeedsReview);
}

#[test]
fn retire_missing_target_reports_offline_and_never_deletes_link() {
    let tmp = TempDir::new().unwrap();
    let db = GreenCDb::open(tmp.path().join("greenc.db")).unwrap();
    let reparse = MockReparsePointApi::new();
    let now = SystemTime::now();

    let src = tmp.path().join("src/offline_cache");
    let tgt = tmp
        .path()
        .join("missing_drive/GreenC/Relocated/cache_edge_cache");
    reparse.create_junction(&src, &tgt).unwrap();
    let id = save_warm_record(
        &db,
        "warm_cache_edge_cache",
        "Microsoft Edge Cache",
        &src,
        &tgt,
        4096,
        &[],
    );

    let report = retire_cold_offloaded_caches(
        &db,
        &reparse,
        &MockProcessServiceProbe::new(),
        &MockDevToolProbe::idle(),
        &MockFileLockProbe::new(),
        &CacheHeatPolicy::default(),
        now,
        &TaskControl::new(),
        false,
    );

    assert!(report.retired.is_empty());
    assert_eq!(report.skipped_with_reason.len(), 1);
    assert_eq!(
        report.skipped_with_reason[0].kind,
        RetirementSkipKind::TargetMissing
    );
    assert!(
        report.skipped_with_reason[0]
            .reason
            .to_lowercase()
            .contains("ổ đích mất"),
        "expected 'ổ đích mất' in reason, got: {}",
        report.skipped_with_reason[0].reason
    );
    assert_eq!(reload(&db, id).status, RelocationStatus::Done);
    assert!(
        reparse.is_reparse_point(&src),
        "must NEVER silently delete the link when target drive is missing"
    );
}

#[cfg(unix)]
#[test]
fn retire_refuses_target_containing_nested_symlink() {
    let tmp = TempDir::new().unwrap();
    let db = GreenCDb::open(tmp.path().join("greenc.db")).unwrap();
    let reparse = NativeReparsePointApi;
    let now = SystemTime::now();

    let outside = tmp.path().join("outside_secret");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("secret.txt"), b"keep-me").unwrap();

    let src_parent = tmp.path().join("src");
    fs::create_dir_all(&src_parent).unwrap();
    let src = src_parent.join("Cache");
    let tgt = tmp.path().join("disk2/GreenC/Relocated/cache_chrome_cache");
    create_file_with_age(&tgt, "data_0", 4096, now - Duration::from_secs(45 * DAY));
    std::os::unix::fs::symlink(&outside, tgt.join("escape")).unwrap();
    reparse.create_junction(&src, &tgt).unwrap();

    let id = save_warm_record(
        &db,
        "warm_cache_chrome_cache",
        "Chrome Cache",
        &src,
        &tgt,
        4096,
        &[],
    );

    let report = retire_cold_offloaded_caches(
        &db,
        &reparse,
        &MockProcessServiceProbe::new(),
        &MockDevToolProbe::idle(),
        &MockFileLockProbe::new(),
        &CacheHeatPolicy::default(),
        now,
        &TaskControl::new(),
        false,
    );

    assert!(report.retired.is_empty());
    assert_eq!(report.skipped_with_reason.len(), 1);
    assert_eq!(
        report.skipped_with_reason[0].kind,
        RetirementSkipKind::ContainsNestedLink
    );
    assert_eq!(reload(&db, id).status, RelocationStatus::Done);
    assert!(outside.join("secret.txt").exists());
}

#[test]
fn retire_warm_lru_orders_oldest_first_and_never_retires_hot() {
    use greenc_relocate::warm_cache::{retire_offloaded_caches_with_filter, RetirementHeatFilter};

    let tmp = TempDir::new().unwrap();
    let db = GreenCDb::open(tmp.path().join("greenc.db")).unwrap();
    let reparse = MockReparsePointApi::new();
    let now = SystemTime::now();

    let older_src = tmp.path().join("src/older");
    let older_tgt = tmp.path().join("disk2/GreenC/Relocated/cache_edge_cache");
    create_file_with_age(
        &older_tgt,
        "f.bin",
        4096,
        now - Duration::from_secs(20 * DAY),
    );
    reparse.create_junction(&older_src, &older_tgt).unwrap();
    let older_id = save_warm_record(
        &db,
        "warm_cache_edge_cache",
        "Edge Cache",
        &older_src,
        &older_tgt,
        4096,
        &[],
    );

    let newer_src = tmp.path().join("src/newer");
    let newer_tgt = tmp.path().join("disk2/GreenC/Relocated/cache_brave_cache");
    create_file_with_age(
        &newer_tgt,
        "f.bin",
        4096,
        now - Duration::from_secs(10 * DAY),
    );
    reparse.create_junction(&newer_src, &newer_tgt).unwrap();
    let newer_id = save_warm_record(
        &db,
        "warm_cache_brave_cache",
        "Brave Cache",
        &newer_src,
        &newer_tgt,
        4096,
        &[],
    );

    let hot_src = tmp.path().join("src/hot");
    let hot_tgt = tmp.path().join("disk2/GreenC/Relocated/cache_chrome_cache");
    create_file_with_age(&hot_tgt, "f.bin", 4096, now - Duration::from_secs(2 * DAY));
    reparse.create_junction(&hot_src, &hot_tgt).unwrap();
    let hot_id = save_warm_record(
        &db,
        "warm_cache_chrome_cache",
        "Chrome Cache",
        &hot_src,
        &hot_tgt,
        4096,
        &[],
    );

    // Ask to reclaim only 4096 bytes -> retires older Warm first, stops before newer Warm, never retires Hot.
    let report = retire_offloaded_caches_with_filter(
        &db,
        &reparse,
        &MockProcessServiceProbe::new(),
        &MockDevToolProbe::idle(),
        &MockFileLockProbe::new(),
        &CacheHeatPolicy::default(),
        RetirementHeatFilter::WarmAndColdLru,
        None,
        Some(4096),
        now,
        &TaskControl::new(),
        false,
    );

    assert_eq!(report.retired.len(), 1);
    assert_eq!(report.retired[0].record_id, older_id);
    assert_eq!(reload(&db, older_id).status, RelocationStatus::Retired);
    assert_eq!(reload(&db, newer_id).status, RelocationStatus::Done);
    assert_eq!(reload(&db, hot_id).status, RelocationStatus::Done);
    assert_eq!(report.kept.len(), 1);
    assert_eq!(report.kept[0].record_id, hot_id);
}
