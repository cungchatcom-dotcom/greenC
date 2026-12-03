//! Pure cache heat classification types, constants, and recency helpers.
//!
//! Filesystem directory scanning (`measure_cache_dir_heat`) lives in `greenc-vault`
//! because it requires platform atime-reliability detection from `greenc-platform`.

use serde::{Deserialize, Serialize};
use std::time::{Duration, SystemTime};

/// Default maximum idle age (exclusive) for a cache to be classified as [`CacheHeat::Hot`]: 7 days.
pub const DEFAULT_HOT_CACHE_MAX_DAYS: u64 = 7;

/// Default minimum idle age (inclusive) for a cache to be classified as [`CacheHeat::Cold`]: 30 days.
pub const DEFAULT_COLD_CACHE_MIN_DAYS: u64 = 30;

/// Minimum size (20 MiB) required before a Warm cache is eligible for offloading (used in Phase 2).
pub const WARM_CACHE_OFFLOAD_MIN_BYTES: u64 = 20 * 1024 * 1024;

/// Primary drive usage ratio above which emergency cleanup may escalate (used in Phase 3).
pub const EMERGENCY_PRIMARY_DRIVE_RATIO: f64 = 0.90;

const SECS_PER_DAY: u64 = 86_400;
const MAX_FUTURE_ATIME_SKEW_SECS: u64 = 300;
const MIN_HOT_DAYS: u64 = 1;
const MAX_COLD_DAYS: u64 = 365;

/// Heat tier of a cache directory or cache unit based on how long it has been idle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheHeat {
    /// Used recently (`idle < hot_max_days`). Preserved on the primary drive in normal operation.
    Hot,
    /// Used within recent weeks (`hot_max_days <= idle < cold_min_days`). Opt-in cleanup only in Phase 1.
    Warm,
    /// Unused for at least `cold_min_days`. Eligible for automatic Cold cleanup.
    Cold,
}

/// Controls which cache heat tiers cleanup and analysis scanners include.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheCleanAgeMode {
    /// Clean only Cold caches (`>= 30 days` idle). Default for automatic and manual cleanup.
    #[default]
    ColdOnly,
    /// Clean both Cold and Warm caches (`>= 7 days` idle). Explicit user opt-in or `max_space`.
    IncludeWarm,
    /// Emergency escalation mode (declared for Phase 3; unused in Phase 1).
    EmergencyAll,
}

/// Threshold policy mapping idle durations to [`CacheHeat`] tiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheHeatPolicy {
    /// Exclusive upper bound in days for [`CacheHeat::Hot`] (`1 <= hot_max_days < cold_min_days`).
    pub hot_max_days: u64,
    /// Inclusive lower bound in days for [`CacheHeat::Cold`] (`hot_max_days < cold_min_days <= 365`).
    pub cold_min_days: u64,
}

impl Default for CacheHeatPolicy {
    fn default() -> Self {
        Self {
            hot_max_days: DEFAULT_HOT_CACHE_MAX_DAYS,
            cold_min_days: DEFAULT_COLD_CACHE_MIN_DAYS,
        }
    }
}

impl CacheHeatPolicy {
    /// Creates a policy with clamped bounds satisfying `1 <= hot_max_days < cold_min_days <= 365`.
    pub fn new(hot_max_days: u64, cold_min_days: u64) -> Self {
        let hot = hot_max_days.clamp(MIN_HOT_DAYS, MAX_COLD_DAYS - 1);
        let cold = cold_min_days.clamp(hot + 1, MAX_COLD_DAYS);
        Self {
            hot_max_days: hot,
            cold_min_days: cold,
        }
    }

    /// Classifies an idle duration into [`CacheHeat::Hot`], [`CacheHeat::Warm`], or [`CacheHeat::Cold`].
    pub fn classify_age(&self, idle: Duration) -> CacheHeat {
        let hot_limit = Duration::from_secs(self.hot_max_days.saturating_mul(SECS_PER_DAY));
        if idle < hot_limit {
            return CacheHeat::Hot;
        }
        let cold_limit = Duration::from_secs(self.cold_min_days.saturating_mul(SECS_PER_DAY));
        if idle < cold_limit {
            CacheHeat::Warm
        } else {
            CacheHeat::Cold
        }
    }
}

/// Computes `max(mtime, reliable_atime)` from optional timestamps.
///
/// `atime` is considered reliable only when present, strictly after [`SystemTime::UNIX_EPOCH`],
/// and not implausibly far in the future (`<= now + 300s`). When `mtime` is unavailable,
/// falls back conservatively to `now`.
pub fn effective_last_used_from_times(
    mtime: Option<SystemTime>,
    atime: Option<SystemTime>,
    now: SystemTime,
) -> SystemTime {
    let mtime = mtime.unwrap_or(now);
    let max_reasonable = now + Duration::from_secs(MAX_FUTURE_ATIME_SKEW_SECS);
    match atime {
        Some(at) if at > SystemTime::UNIX_EPOCH && at <= max_reasonable => {
            if at > mtime {
                at
            } else {
                mtime
            }
        }
        _ => mtime,
    }
}

/// Computes `max(mtime, reliable_atime)` for a filesystem metadata record.
///
/// `atime` is considered reliable only when `accessed()` succeeds, is strictly after `UNIX_EPOCH`,
/// and is not implausibly far in the future (`<= now + 300s`). Under Linux `relatime`, reads bump
/// `atime > mtime`, preventing premature deletion of recently read caches. Under `noatime`,
/// `atime <= mtime` so this safely falls back to `mtime`.
pub fn effective_last_used(meta: &std::fs::Metadata, now: SystemTime) -> SystemTime {
    effective_last_used_from_times(meta.modified().ok(), meta.accessed().ok(), now)
}

// ==========================================
// Phase 3: Disk-Pressure Escalation Planner (spec §1a #2, #7; §4.5)
// ==========================================

/// Canonical i18n source key for Stage 1 (Cold clean + Cold retirement).
pub const STAGE_COLD_REASON_KEY: &str =
    "Giai đoạn 1: Dọn cache nguội (≥ 30 ngày) và thu hồi cache nguội đã chuyển sang ổ phụ.";

/// Canonical i18n source key for Stage 2 (Primary > 90% & no offload space -> Warm clean LRU).
pub const STAGE_PRIMARY_WARM_REASON_KEY: &str = "Ổ chính đầy > 90% và không còn ổ phụ để chuyển cache ấm — đã dọn cache ấm trên ổ chính (ít dùng nhất trước) để tránh đầy ổ.";

/// Canonical i18n source key for Stage 3 (Secondary > 90% -> retire offloaded Warm caches LRU).
pub const STAGE_SECONDARY_WARM_RETIRE_REASON_KEY: &str = "Ổ phụ đầy > 90% — đã thu hồi bớt cache ấm đã chuyển (ít dùng nhất trước); ứng dụng sẽ tự tạo lại khi cần.";

/// Canonical i18n source key for Stage 4 (Explicit user emergency -> Hot regenerable caches).
pub const STAGE_EMERGENCY_HOT_REASON_KEY: &str = "Dọn khẩn cấp theo xác nhận người dùng — đã dọn cache nóng có thể tái tạo (luôn giữ nguyên hồ sơ và cookie trình duyệt).";

/// Returns `true` when `used_bytes / total_bytes` is strictly greater than
/// [`EMERGENCY_PRIMARY_DRIVE_RATIO`] (`0.90`), using exact integer cross-multiplication so
/// `90.0%` exactly returns `false` and even 1 byte above `90.0%` returns `true`.
pub fn is_drive_over_pressure_threshold(used_bytes: u64, total_bytes: u64) -> bool {
    if total_bytes == 0 {
        return false;
    }
    let threshold_pct = (EMERGENCY_PRIMARY_DRIVE_RATIO * 100.0).round() as u128;
    u128::from(used_bytes) * 100 > u128::from(total_bytes) * threshold_pct
}

/// Pure predicate returning `true` when the primary drive exceeds [`EMERGENCY_PRIMARY_DRIVE_RATIO`]
/// (`> 90%`) AND no secondary drive/mount has offload space available (spec §1a #7, §4.5).
pub fn evaluate_emergency_pressure(
    used_bytes: u64,
    total_bytes: u64,
    has_offload_space: bool,
) -> bool {
    !has_offload_space && is_drive_over_pressure_threshold(used_bytes, total_bytes)
}

/// Identifies the caller requesting disk-pressure escalation.
///
/// Spec §1a #2 & #7: `BackgroundGuard` (`BackgroundGuardian`, `greenc-cli guard run`) can NEVER
/// escalate to Stage 4 (Hot caches).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PressureCaller {
    BackgroundGuard,
    InteractiveUser,
}

/// Inputs for [`plan_pressure_escalation`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PressureEscalationInput {
    pub primary_used_bytes: u64,
    pub primary_total_bytes: u64,
    pub has_offload_space: bool,
    pub secondary_used_bytes: Option<u64>,
    pub secondary_total_bytes: Option<u64>,
    pub caller: PressureCaller,
    /// Must be `true` (CLI `--emergency` or confirmed UI dialog) AND `caller == InteractiveUser`
    /// before Stage 4 (`CacheCleanAgeMode::EmergencyAll`) is planned.
    pub explicit_user_emergency: bool,
}

/// Ordered escalation stages per spec §1a #7.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PressureStageKind {
    /// Stage 1: Clean Cold caches (>= 30d) + retire Cold offloaded caches.
    ColdCleanAndRetire,
    /// Stage 2: Primary > 90% and no offload space -> clean Warm caches on primary (LRU-first).
    PrimaryWarmCleanLru,
    /// Stage 3: Secondary drive > 90% -> retire offloaded Warm caches (LRU-first).
    SecondaryWarmRetireLru,
    /// Stage 4: Explicit user emergency ONLY -> clean Hot regenerable caches (`EmergencyAll`).
    EmergencyHotClean,
}

/// A single planned pressure-escalation stage with its age mode and localized i18n reason key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PressureStage {
    pub kind: PressureStageKind,
    pub age_mode: CacheCleanAgeMode,
    /// Source Vietnamese i18n key (translated via `greenc-i18n` for vi/en/all 50 locales).
    pub reason_key: &'static str,
}

/// Plans ordered disk-pressure escalation stages per spec §1a #7:
/// 1. Cold clean + Cold retirement (always first)
/// 2. Primary Warm clean (LRU-first) if primary > 90% and no offload space (allowed in background)
/// 3. Secondary Warm retirement (LRU-first) if secondary drive > 90% (allowed in background)
/// 4. Hot cache clean (`CacheCleanAgeMode::EmergencyAll`) ONLY when `caller == InteractiveUser`
///    AND `explicit_user_emergency == true` AND primary is in emergency pressure.
pub fn plan_pressure_escalation(input: &PressureEscalationInput) -> Vec<PressureStage> {
    let mut stages = vec![PressureStage {
        kind: PressureStageKind::ColdCleanAndRetire,
        age_mode: CacheCleanAgeMode::ColdOnly,
        reason_key: STAGE_COLD_REASON_KEY,
    }];

    let primary_emergency = evaluate_emergency_pressure(
        input.primary_used_bytes,
        input.primary_total_bytes,
        input.has_offload_space,
    );

    if primary_emergency {
        stages.push(PressureStage {
            kind: PressureStageKind::PrimaryWarmCleanLru,
            age_mode: CacheCleanAgeMode::IncludeWarm,
            reason_key: STAGE_PRIMARY_WARM_REASON_KEY,
        });
    }

    if let (Some(sec_used), Some(sec_total)) =
        (input.secondary_used_bytes, input.secondary_total_bytes)
    {
        if is_drive_over_pressure_threshold(sec_used, sec_total) {
            stages.push(PressureStage {
                kind: PressureStageKind::SecondaryWarmRetireLru,
                age_mode: CacheCleanAgeMode::IncludeWarm,
                reason_key: STAGE_SECONDARY_WARM_RETIRE_REASON_KEY,
            });
        }
    }

    if primary_emergency
        && input.caller == PressureCaller::InteractiveUser
        && input.explicit_user_emergency
    {
        stages.push(PressureStage {
            kind: PressureStageKind::EmergencyHotClean,
            age_mode: CacheCleanAgeMode::EmergencyAll,
            reason_key: STAGE_EMERGENCY_HOT_REASON_KEY,
        });
    }

    stages
}
