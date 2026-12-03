//! Unit tests for pure cache heat classification types and `effective_last_used`.

use greenc_core::cache_heat::{
    effective_last_used, effective_last_used_from_times, evaluate_emergency_pressure,
    is_drive_over_pressure_threshold, plan_pressure_escalation, CacheCleanAgeMode, CacheHeat,
    CacheHeatPolicy, PressureCaller, PressureEscalationInput, PressureStageKind,
    DEFAULT_COLD_CACHE_MIN_DAYS, DEFAULT_HOT_CACHE_MAX_DAYS, EMERGENCY_PRIMARY_DRIVE_RATIO,
    WARM_CACHE_OFFLOAD_MIN_BYTES,
};
use std::fs::FileTimes;
use std::time::{Duration, SystemTime};
use tempfile::tempdir;

const HOUR: u64 = 3_600;
const DAY: u64 = 86_400;

#[test]
fn constants_match_spec() {
    assert_eq!(DEFAULT_HOT_CACHE_MAX_DAYS, 7);
    assert_eq!(DEFAULT_COLD_CACHE_MIN_DAYS, 30);
    assert_eq!(WARM_CACHE_OFFLOAD_MIN_BYTES, 20 * 1024 * 1024);
    assert!((EMERGENCY_PRIMARY_DRIVE_RATIO - 0.90).abs() < f64::EPSILON);
}

#[test]
fn cache_clean_age_mode_default_and_serde() {
    assert_eq!(CacheCleanAgeMode::default(), CacheCleanAgeMode::ColdOnly);

    assert_eq!(
        serde_json::to_string(&CacheCleanAgeMode::ColdOnly).unwrap(),
        "\"cold_only\""
    );
    assert_eq!(
        serde_json::to_string(&CacheCleanAgeMode::IncludeWarm).unwrap(),
        "\"include_warm\""
    );
    assert_eq!(
        serde_json::to_string(&CacheCleanAgeMode::EmergencyAll).unwrap(),
        "\"emergency_all\""
    );

    let parsed: CacheCleanAgeMode = serde_json::from_str("\"include_warm\"").unwrap();
    assert_eq!(parsed, CacheCleanAgeMode::IncludeWarm);

    assert_eq!(serde_json::to_string(&CacheHeat::Hot).unwrap(), "\"hot\"");
    assert_eq!(serde_json::to_string(&CacheHeat::Warm).unwrap(), "\"warm\"");
    assert_eq!(serde_json::to_string(&CacheHeat::Cold).unwrap(), "\"cold\"");
}

#[test]
fn classify_age_default_boundaries() {
    let policy = CacheHeatPolicy::default();
    assert_eq!(policy.hot_max_days, 7);
    assert_eq!(policy.cold_min_days, 30);

    // Hot: < 7d
    assert_eq!(policy.classify_age(Duration::from_secs(0)), CacheHeat::Hot);
    assert_eq!(
        policy.classify_age(Duration::from_secs(6 * DAY + 23 * HOUR)),
        CacheHeat::Hot
    );

    // Warm: 7d .. < 30d
    assert_eq!(
        policy.classify_age(Duration::from_secs(7 * DAY)),
        CacheHeat::Warm
    );
    assert_eq!(
        policy.classify_age(Duration::from_secs(15 * DAY)),
        CacheHeat::Warm
    );
    assert_eq!(
        policy.classify_age(Duration::from_secs(29 * DAY + 23 * HOUR)),
        CacheHeat::Warm
    );

    // Cold: >= 30d
    assert_eq!(
        policy.classify_age(Duration::from_secs(30 * DAY)),
        CacheHeat::Cold
    );
    assert_eq!(
        policy.classify_age(Duration::from_secs(90 * DAY)),
        CacheHeat::Cold
    );
}

#[test]
fn policy_clamping_enforces_valid_bounds() {
    let p_zero_hot = CacheHeatPolicy::new(0, 30);
    assert_eq!(p_zero_hot.hot_max_days, 1);
    assert_eq!(p_zero_hot.cold_min_days, 30);

    let p_equal = CacheHeatPolicy::new(30, 30);
    assert_eq!(p_equal.hot_max_days, 30);
    assert_eq!(p_equal.cold_min_days, 31);

    let p_inverted = CacheHeatPolicy::new(40, 10);
    assert_eq!(p_inverted.hot_max_days, 40);
    assert_eq!(p_inverted.cold_min_days, 41);

    let p_cold_over_max = CacheHeatPolicy::new(7, 500);
    assert_eq!(p_cold_over_max.hot_max_days, 7);
    assert_eq!(p_cold_over_max.cold_min_days, 365);

    let p_both_over_max = CacheHeatPolicy::new(500, 600);
    assert_eq!(p_both_over_max.hot_max_days, 364);
    assert_eq!(p_both_over_max.cold_min_days, 365);

    let p_both_zero = CacheHeatPolicy::new(0, 0);
    assert_eq!(p_both_zero.hot_max_days, 1);
    assert_eq!(p_both_zero.cold_min_days, 2);
}

#[test]
fn effective_last_used_prefers_reliable_newer_atime() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("sample.bin");
    std::fs::write(&path, b"hello").unwrap();

    let now = SystemTime::now();
    let mtime = now - Duration::from_secs(20 * DAY);
    let atime = now - Duration::from_secs(2 * DAY);

    let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    f.set_times(FileTimes::new().set_modified(mtime).set_accessed(atime))
        .unwrap();

    let meta = std::fs::metadata(&path).unwrap();
    let used = effective_last_used(&meta, now);
    let diff = used
        .duration_since(atime)
        .or_else(|_| atime.duration_since(used))
        .unwrap();
    assert!(
        diff <= Duration::from_secs(2),
        "expected atime, got {used:?}"
    );
}

#[test]
fn effective_last_used_ignores_future_atime() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("future.bin");
    std::fs::write(&path, b"hello").unwrap();

    let now = SystemTime::now();
    let mtime = now - Duration::from_secs(40 * DAY);
    let future_atime = now + Duration::from_secs(3_600); // > now + 300s

    let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    f.set_times(
        FileTimes::new()
            .set_modified(mtime)
            .set_accessed(future_atime),
    )
    .unwrap();

    let meta = std::fs::metadata(&path).unwrap();
    let used = effective_last_used(&meta, now);
    let diff = used
        .duration_since(mtime)
        .or_else(|_| mtime.duration_since(used))
        .unwrap();
    assert!(
        diff <= Duration::from_secs(2),
        "future atime should be ignored and fall back to mtime, got {used:?}"
    );
}

#[test]
fn effective_last_used_falls_back_when_atime_unavailable() {
    let now = SystemTime::now();
    let mtime = now - Duration::from_secs(12 * DAY);

    // Direct None case (simulates OS/filesystem where Metadata::accessed() returns Err)
    assert_eq!(
        effective_last_used_from_times(Some(mtime), None, now),
        mtime
    );

    // UNIX_EPOCH sentinel case on a real file
    let dir = tempdir().unwrap();
    let path = dir.path().join("epoch_atime.bin");
    std::fs::write(&path, b"hello").unwrap();

    let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    f.set_times(
        FileTimes::new()
            .set_modified(mtime)
            .set_accessed(SystemTime::UNIX_EPOCH),
    )
    .unwrap();

    let meta = std::fs::metadata(&path).unwrap();
    let used = effective_last_used(&meta, now);
    let diff = used
        .duration_since(mtime)
        .or_else(|_| mtime.duration_since(used))
        .unwrap();
    assert!(
        diff <= Duration::from_secs(2),
        "epoch atime should fall back to mtime, got {used:?}"
    );
}

#[test]
fn evaluate_emergency_pressure_respects_strict_90_percent_boundary_and_offload_space() {
    // 0 total is never emergency
    assert!(!evaluate_emergency_pressure(0, 0, false));
    assert!(!is_drive_over_pressure_threshold(0, 0));

    // Exactly 90.0% is NOT emergency (must be strictly > 0.90)
    assert!(!evaluate_emergency_pressure(90, 100, false));
    assert!(!evaluate_emergency_pressure(
        900_000_000_000,
        1_000_000_000_000,
        false
    ));
    assert!(!is_drive_over_pressure_threshold(
        900_000_000_000,
        1_000_000_000_000
    ));

    // Just above 90.0% without offload space IS emergency
    assert!(evaluate_emergency_pressure(91, 100, false));
    assert!(evaluate_emergency_pressure(
        900_000_000_001,
        1_000_000_000_000,
        false
    ));
    assert!(is_drive_over_pressure_threshold(
        900_000_000_001,
        1_000_000_000_000
    ));

    // Above 90.0% WITH offload space is NOT emergency (Warm offload can relieve primary)
    assert!(!evaluate_emergency_pressure(95, 100, true));
}

#[test]
fn plan_pressure_escalation_orders_stages_and_blocks_background_from_stage4() {
    // Normal disk (< 90%): only stage 1 (Cold clean + Cold retire)
    let normal = plan_pressure_escalation(&PressureEscalationInput {
        primary_used_bytes: 70,
        primary_total_bytes: 100,
        has_offload_space: false,
        secondary_used_bytes: Some(50),
        secondary_total_bytes: Some(100),
        caller: PressureCaller::BackgroundGuard,
        explicit_user_emergency: false,
    });
    assert_eq!(normal.len(), 1);
    assert_eq!(normal[0].kind, PressureStageKind::ColdCleanAndRetire);
    assert_eq!(normal[0].age_mode, CacheCleanAgeMode::ColdOnly);
    assert!(!normal[0].reason_key.is_empty());

    // Primary > 90% no offload space + Secondary > 90% + BackgroundGuard even with explicit flag = true:
    // MUST plan stages 1 -> 2 -> 3 and NEVER stage 4!
    let bg_pressure = plan_pressure_escalation(&PressureEscalationInput {
        primary_used_bytes: 95,
        primary_total_bytes: 100,
        has_offload_space: false,
        secondary_used_bytes: Some(92),
        secondary_total_bytes: Some(100),
        caller: PressureCaller::BackgroundGuard,
        explicit_user_emergency: true,
    });
    let bg_kinds: Vec<_> = bg_pressure.iter().map(|s| s.kind).collect();
    assert_eq!(
        bg_kinds,
        vec![
            PressureStageKind::ColdCleanAndRetire,
            PressureStageKind::PrimaryWarmCleanLru,
            PressureStageKind::SecondaryWarmRetireLru,
        ]
    );
    assert!(bg_pressure
        .iter()
        .all(|s| s.age_mode != CacheCleanAgeMode::EmergencyAll));

    // Interactive user WITHOUT explicit_user_emergency: stops at stages 1 -> 2 -> 3 (no stage 4)
    let user_no_confirm = plan_pressure_escalation(&PressureEscalationInput {
        primary_used_bytes: 95,
        primary_total_bytes: 100,
        has_offload_space: false,
        secondary_used_bytes: Some(92),
        secondary_total_bytes: Some(100),
        caller: PressureCaller::InteractiveUser,
        explicit_user_emergency: false,
    });
    assert_eq!(user_no_confirm.len(), 3);
    assert!(user_no_confirm
        .iter()
        .all(|s| s.kind != PressureStageKind::EmergencyHotClean));

    // Interactive user WITH explicit_user_emergency: stages 1 -> 2 -> 3 -> 4 (EmergencyAll only for stage 4)
    let user_emergency = plan_pressure_escalation(&PressureEscalationInput {
        primary_used_bytes: 95,
        primary_total_bytes: 100,
        has_offload_space: false,
        secondary_used_bytes: Some(92),
        secondary_total_bytes: Some(100),
        caller: PressureCaller::InteractiveUser,
        explicit_user_emergency: true,
    });
    let kinds: Vec<_> = user_emergency.iter().map(|s| s.kind).collect();
    assert_eq!(
        kinds,
        vec![
            PressureStageKind::ColdCleanAndRetire,
            PressureStageKind::PrimaryWarmCleanLru,
            PressureStageKind::SecondaryWarmRetireLru,
            PressureStageKind::EmergencyHotClean,
        ]
    );
    assert_eq!(user_emergency[0].age_mode, CacheCleanAgeMode::ColdOnly);
    assert_eq!(user_emergency[1].age_mode, CacheCleanAgeMode::IncludeWarm);
    assert_eq!(user_emergency[2].age_mode, CacheCleanAgeMode::IncludeWarm);
    assert_eq!(user_emergency[3].age_mode, CacheCleanAgeMode::EmergencyAll);
    for stage in &user_emergency {
        assert!(!stage.reason_key.is_empty());
    }
}
