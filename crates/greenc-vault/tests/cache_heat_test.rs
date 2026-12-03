//! Integration tests for `measure_cache_dir_heat` in `greenc-vault`.

use greenc_core::cache_heat::{CacheHeat, CacheHeatPolicy};
use greenc_core::task::TaskControl;
use greenc_vault::cache_heat::{measure_cache_dir_heat, measure_cache_dir_heat_with_limits};
use std::fs::FileTimes;
use std::path::Path;
use std::time::{Duration, SystemTime};
use tempfile::tempdir;

const DAY: u64 = 86_400;

fn write_aged_file(path: &Path, contents: &[u8], age_secs: u64, now: SystemTime) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, contents).unwrap();
    let ts = now - Duration::from_secs(age_secs);
    let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_times(FileTimes::new().set_modified(ts).set_accessed(ts))
        .unwrap();
}

#[test]
fn old_tree_is_classified_cold() {
    let dir = tempdir().unwrap();
    let now = SystemTime::now();
    let policy = CacheHeatPolicy::default();
    let control = TaskControl::new();

    write_aged_file(&dir.path().join("a.bin"), b"12345", 45 * DAY, now);
    write_aged_file(&dir.path().join("sub/b.bin"), b"6789012345", 31 * DAY, now);

    let result = measure_cache_dir_heat(dir.path(), &policy, now, &control);
    assert!(!result.is_link);
    assert!(!result.truncated);
    assert_eq!(result.heat, CacheHeat::Cold);
    assert_eq!(result.file_count, 2);
    assert_eq!(result.total_bytes, 15);
    assert!(result.newest_last_used.is_some());
}

#[test]
fn single_fresh_file_among_old_ones_makes_dir_hot() {
    let dir = tempdir().unwrap();
    let now = SystemTime::now();
    let policy = CacheHeatPolicy::default();
    let control = TaskControl::new();

    write_aged_file(&dir.path().join("old1.bin"), b"old-data", 60 * DAY, now);
    write_aged_file(
        &dir.path().join("nested/old2.bin"),
        b"more-old",
        40 * DAY,
        now,
    );
    write_aged_file(&dir.path().join("nested/fresh.bin"), b"new", 2 * DAY, now);

    let result = measure_cache_dir_heat(dir.path(), &policy, now, &control);
    assert!(!result.is_link);
    assert!(!result.truncated);
    assert_eq!(result.heat, CacheHeat::Hot);
    assert_eq!(result.file_count, 3);
}

#[test]
fn ten_day_old_dir_is_warm() {
    let dir = tempdir().unwrap();
    let now = SystemTime::now();
    let policy = CacheHeatPolicy::default();
    let control = TaskControl::new();

    write_aged_file(&dir.path().join("entry1.dat"), b"abcdef", 10 * DAY, now);
    write_aged_file(&dir.path().join("entry2.dat"), b"ghij", 45 * DAY, now);

    let result = measure_cache_dir_heat(dir.path(), &policy, now, &control);
    assert!(!result.is_link);
    assert!(!result.truncated);
    assert_eq!(result.heat, CacheHeat::Warm);
    assert_eq!(result.file_count, 2);
    assert_eq!(result.total_bytes, 10);
}

#[test]
fn empty_dir_is_conservatively_hot() {
    let dir = tempdir().unwrap();
    let now = SystemTime::now();
    let policy = CacheHeatPolicy::default();
    let control = TaskControl::new();

    let result = measure_cache_dir_heat(dir.path(), &policy, now, &control);
    assert!(!result.is_link);
    assert_eq!(result.heat, CacheHeat::Hot);
    assert_eq!(result.file_count, 0);
    assert_eq!(result.total_bytes, 0);
    assert!(result.newest_last_used.is_none());
}

#[test]
fn nonexistent_dir_is_conservatively_hot() {
    let dir = tempdir().unwrap();
    let missing = dir.path().join("does_not_exist");
    let now = SystemTime::now();
    let policy = CacheHeatPolicy::default();
    let control = TaskControl::new();

    let result = measure_cache_dir_heat(&missing, &policy, now, &control);
    assert!(!result.is_link);
    assert_eq!(result.heat, CacheHeat::Hot);
    assert_eq!(result.file_count, 0);
}

#[cfg(unix)]
#[test]
fn symlinked_root_sets_is_link_and_does_not_traverse() {
    let dir = tempdir().unwrap();
    let real_target = dir.path().join("real_cold_cache");
    let link_root = dir.path().join("linked_cache");
    let now = SystemTime::now();
    let policy = CacheHeatPolicy::default();
    let control = TaskControl::new();

    write_aged_file(&real_target.join("old.bin"), b"1234567890", 60 * DAY, now);
    std::os::unix::fs::symlink(&real_target, &link_root).unwrap();

    let result = measure_cache_dir_heat(&link_root, &policy, now, &control);
    assert!(
        result.is_link,
        "symlinked root must be flagged with is_link=true"
    );
    assert_eq!(result.heat, CacheHeat::Hot);
    assert_eq!(result.file_count, 0);
    assert_eq!(result.total_bytes, 0);
}

#[cfg(unix)]
#[test]
fn inner_symlink_inside_cold_dir_is_not_followed() {
    let dir = tempdir().unwrap();
    let cache_dir = dir.path().join("cache");
    let external_hot_dir = dir.path().join("external_hot");
    let now = SystemTime::now();
    let policy = CacheHeatPolicy::default();
    let control = TaskControl::new();

    write_aged_file(&cache_dir.join("cold.bin"), b"cold", 50 * DAY, now);
    write_aged_file(&external_hot_dir.join("fresh.bin"), b"hot", 10, now);
    std::os::unix::fs::symlink(&external_hot_dir, cache_dir.join("link_to_hot")).unwrap();

    let result = measure_cache_dir_heat(&cache_dir, &policy, now, &control);
    assert!(!result.is_link);
    assert_eq!(result.heat, CacheHeat::Cold);
    assert_eq!(result.file_count, 1);
    assert_eq!(result.total_bytes, 4);
}

#[test]
fn depth_truncation_returns_hot_and_truncated() {
    let dir = tempdir().unwrap();
    let now = SystemTime::now();
    let policy = CacheHeatPolicy::default();
    let control = TaskControl::new();

    write_aged_file(&dir.path().join("top.bin"), b"old", 60 * DAY, now);
    // 9 nested subdirectories exceed the default max depth of 8.
    let deep = dir.path().join("d1/d2/d3/d4/d5/d6/d7/d8/d9/deep_old.bin");
    write_aged_file(&deep, b"deep", 60 * DAY, now);

    let result = measure_cache_dir_heat(dir.path(), &policy, now, &control);
    assert!(
        result.truncated,
        "exceeding max depth must set truncated=true"
    );
    assert_eq!(
        result.heat,
        CacheHeat::Hot,
        "truncated walk must be conservatively Hot"
    );
}

#[test]
fn entry_limit_truncation_returns_hot_and_truncated() {
    let dir = tempdir().unwrap();
    let now = SystemTime::now();
    let policy = CacheHeatPolicy::default();
    let control = TaskControl::new();

    for i in 0..10 {
        write_aged_file(&dir.path().join(format!("f{i}.bin")), b"abc", 60 * DAY, now);
    }

    let result = measure_cache_dir_heat_with_limits(dir.path(), &policy, now, &control, 8, 5);
    assert!(
        result.truncated,
        "exceeding max_entries must set truncated=true"
    );
    assert_eq!(result.heat, CacheHeat::Hot);
}

#[test]
fn cancelled_control_returns_hot_and_truncated() {
    let dir = tempdir().unwrap();
    let now = SystemTime::now();
    let policy = CacheHeatPolicy::default();
    let control = TaskControl::new();
    control.cancel();

    write_aged_file(&dir.path().join("old.bin"), b"old", 60 * DAY, now);

    let result = measure_cache_dir_heat(dir.path(), &policy, now, &control);
    assert!(result.truncated);
    assert_eq!(result.heat, CacheHeat::Hot);
}
