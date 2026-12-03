//! Bounded directory-level cache heat measurement (`measure_cache_dir_heat`).
//!
//! Walks a cache root directory iteratively without following symlinks or NTFS reparse points
//! and classifies the whole directory by its newest regular file timestamp.

use greenc_core::cache_heat::{effective_last_used, CacheHeat, CacheHeatPolicy};
use greenc_core::task::TaskControl;
use greenc_platform::detect_atime_reliability;
use greenc_platform::traits::{NativeReparsePointApi, ReparsePointApi};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Default maximum subdirectory recursion depth for [`measure_cache_dir_heat`].
pub const DEFAULT_CACHE_HEAT_MAX_DEPTH: usize = 8;

/// Default maximum directory entries visited by [`measure_cache_dir_heat`] before truncating.
pub const DEFAULT_CACHE_HEAT_MAX_ENTRIES: usize = 20_000;

/// Measured heat and summary metrics for a single cache root directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirHeat {
    /// Classified heat tier for the whole directory.
    pub heat: CacheHeat,
    /// Total logical bytes across regular files visited.
    pub total_bytes: u64,
    /// Number of regular files visited.
    pub file_count: u64,
    /// Most recent effective timestamp among visited regular files, if any.
    pub newest_last_used: Option<SystemTime>,
    /// `true` if traversal hit the depth cap, entry cap, or cancellation.
    pub truncated: bool,
    /// `true` if the cache root itself is a symlink or NTFS reparse point/junction.
    pub is_link: bool,
}

impl DirHeat {
    fn conservative_hot(is_link: bool, truncated: bool) -> Self {
        Self {
            heat: CacheHeat::Hot,
            total_bytes: 0,
            file_count: 0,
            newest_last_used: None,
            truncated,
            is_link,
        }
    }
}

/// Measures directory-level cache heat using default safety bounds (depth 8, 20 000 entries).
///
/// Conservative behavior:
/// - If `dir` itself is a symlink or NTFS junction/reparse point, returns `is_link = true` and `Hot`
///   without traversing it.
/// - Empty, unreadable, cancelled, or truncated walks return `CacheHeat::Hot`.
/// - Inner symlinks and reparse points are never followed.
/// - `atime` is consulted via [`effective_last_used`] only when
///   [`detect_atime_reliability`] reports `Reliable`; otherwise `mtime` is used.
pub fn measure_cache_dir_heat(
    dir: &Path,
    policy: &CacheHeatPolicy,
    now: SystemTime,
    control: &TaskControl,
) -> DirHeat {
    measure_cache_dir_heat_with_limits(
        dir,
        policy,
        now,
        control,
        DEFAULT_CACHE_HEAT_MAX_DEPTH,
        DEFAULT_CACHE_HEAT_MAX_ENTRIES,
    )
}

/// Measures directory-level cache heat with explicit depth and entry caps.
pub fn measure_cache_dir_heat_with_limits(
    dir: &Path,
    policy: &CacheHeatPolicy,
    now: SystemTime,
    control: &TaskControl,
    max_depth: usize,
    max_entries: usize,
) -> DirHeat {
    let reparse = NativeReparsePointApi;

    let root_meta = match std::fs::symlink_metadata(dir) {
        Ok(m) => m,
        Err(_) => {
            let is_link = reparse.is_reparse_point(dir);
            return DirHeat::conservative_hot(is_link, false);
        }
    };

    if root_meta.file_type().is_symlink() || reparse.is_reparse_point(dir) {
        return DirHeat::conservative_hot(true, false);
    }

    if !root_meta.is_dir() {
        return DirHeat::conservative_hot(false, false);
    }

    if control.is_cancelled() {
        return DirHeat::conservative_hot(false, true);
    }

    let atime_reliable = detect_atime_reliability(dir).is_reliable();

    let mut stack: Vec<(PathBuf, usize)> = vec![(dir.to_path_buf(), 0)];
    let mut entries_visited: usize = 0;
    let mut total_bytes: u64 = 0;
    let mut file_count: u64 = 0;
    let mut newest_last_used: Option<SystemTime> = None;
    let mut truncated = false;
    let mut unreadable = false;

    while let Some((current_dir, depth)) = stack.pop() {
        if control.is_cancelled() {
            truncated = true;
            break;
        }

        let read_dir = match std::fs::read_dir(&current_dir) {
            Ok(rd) => rd,
            Err(_) => {
                unreadable = true;
                continue;
            }
        };

        for entry_res in read_dir {
            if control.is_cancelled() {
                truncated = true;
                break;
            }

            entries_visited = entries_visited.saturating_add(1);
            if entries_visited > max_entries {
                truncated = true;
                break;
            }

            let entry = match entry_res {
                Ok(e) => e,
                Err(_) => {
                    unreadable = true;
                    continue;
                }
            };

            let path = entry.path();
            let meta = match std::fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(_) => {
                    unreadable = true;
                    continue;
                }
            };

            // Never traverse symlinks or NTFS junctions/reparse points.
            if meta.file_type().is_symlink() || reparse.is_reparse_point(&path) {
                continue;
            }

            if meta.is_dir() {
                if depth < max_depth {
                    stack.push((path, depth + 1));
                } else {
                    truncated = true;
                    break;
                }
            } else if meta.is_file() {
                file_count = file_count.saturating_add(1);
                total_bytes = total_bytes.saturating_add(meta.len());

                let used = if atime_reliable {
                    effective_last_used(&meta, now)
                } else {
                    meta.modified().unwrap_or(now)
                };

                newest_last_used = Some(match newest_last_used {
                    Some(prev) if prev >= used => prev,
                    _ => used,
                });
            }
        }

        if truncated {
            break;
        }
    }

    let heat = if truncated || unreadable || file_count == 0 {
        CacheHeat::Hot
    } else {
        let idle = newest_last_used
            .and_then(|ts| now.duration_since(ts).ok())
            .unwrap_or(Duration::ZERO);
        policy.classify_age(idle)
    };

    DirHeat {
        heat,
        total_bytes,
        file_count,
        newest_last_used,
        truncated,
        is_link: false,
    }
}
