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
