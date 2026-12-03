#![deny(unsafe_code)]
//! Multi-strategy data relocation off C:, NTFS junctions, crash recovery, and in-place compaction.

pub mod autopilot;
pub mod candidate;
pub mod catalog;
pub mod compress;
pub mod known_folders;
pub mod mover;
pub mod recovery;
pub mod verified_copy;
pub mod vhdx;
pub mod warm_cache;
pub mod wsl;
pub mod zalo_move;

pub use candidate::{
    is_eligible_unix_relocation_fs, CandidateQualificationEngine, CandidateScanner,
    RelocationCandidate, FREE_SPACE_RESERVE_BYTES,
};
pub use catalog::{
    get_app_catalog, get_tool_catalog, AppCatalogProfile, ToolConfigProfile, ADVANCED_SKIP_LIST,
    ADVANCED_THRESHOLD_BYTES,
};
pub use compress::{
    CompactionCandidate, InPlaceCompactor, COLD_AGE_THRESHOLD_DAYS, MIN_COMPACTION_FILE_SIZE,
};
pub use known_folders::{KnownFolderInfo, KnownFolderService};
pub use mover::{MoveOptions, TransactionalMover};
pub use recovery::RecoveryService;
pub use verified_copy::{remove_dir_all_safe, verified_copy_tree, CopyStats};
pub use vhdx::{VhdxCompactor, VhdxImageCandidate};
pub use warm_cache::{
    decide_offloaded_cache_retirement, discover_warm_cache_candidates,
    discover_warm_cache_candidates_for_root, discover_warm_cache_entries,
    discover_warm_cache_entries_for_root, execute_warm_cache_offload,
    execute_warm_cache_offload_to_root, is_relocated_warm_cache_target_path, parse_target_root,
    parse_windows_drive_letter, retire_cold_offloaded_caches, retire_offloaded_caches_with_filter,
    validate_warm_cache_target_drive, validate_warm_cache_target_root, warm_cache_app_id,
    warm_cache_catalog, warm_cache_catalog_linux, warm_cache_catalog_macos,
    warm_cache_catalog_windows, warm_cache_dev_tool_for_app_id, warm_cache_processes_for_app_id,
    warm_cache_target_path, warm_cache_target_path_for_root, KeptOffloadedCache, RetiredCacheItem,
    RetirementDecision, RetirementHeatFilter, RetirementReport, RetirementSkipKind,
    SkippedRetirement, SkippedWarmCache, WarmCacheCandidate, WarmCacheEntry, WarmCacheEnv,
    WarmCacheKind, WarmCacheMovedItem, WarmCacheOffloadReport, WarmCacheScan, WarmCacheSkipKind,
    WARM_CACHE_APP_ID_PREFIX,
};
pub use zalo_move::{
    format_zalo_move_confirmation, is_zalo_auto_move_supported, verify_junction_write_probe,
    verify_zalo_copy_integrity, zalo_auto_move_unsupported_reason, ZaloCopyVerification,
    ZaloMoveOptions, ZaloMovePhase, ZaloMoveProgress, ZaloMoveReport, ZaloRelocator,
    DEFAULT_POST_REOPEN_POLL, DEFAULT_POST_REOPEN_WATCH,
};
