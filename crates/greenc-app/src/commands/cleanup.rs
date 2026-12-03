//! Safe cleanup commands and candidate evaluation (Tasks T030, T036).

use crate::state::{AppState, TaskProgressEvent};
use greenc_core::cache_heat::{CacheCleanAgeMode, CacheHeatPolicy, STAGE_EMERGENCY_HOT_REASON_KEY};
use greenc_core::config::{
    default_vault_dir, is_protected_browser_user_data_path, sandbox_demo_dir,
    MIN_VAULT_RESERVE_BYTES,
};
use greenc_core::task::TaskControl;
use greenc_platform::dev_tools::{DevToolProbe, NativeDevToolProbe};
use greenc_platform::handle::NativeFileLockProbe;
use greenc_platform::traits::{
    NativeProcessServiceProbe, NativeReparsePointApi, NativeShellFolderApi, Win32VolumeApi,
};
use greenc_platform::volume::{list_drives_native, recommend_drive_info, NativeWin32VolumeApi};
use greenc_relocate::autopilot::overlaps_active_relocation;
use greenc_relocate::warm_cache::{
    discover_warm_cache_candidates_for_root, execute_warm_cache_offload_to_root, parse_target_root,
    parse_windows_drive_letter, validate_warm_cache_target_root, warm_cache_app_id, WarmCacheEnv,
    WarmCacheSkipKind,
};
use greenc_vault::archiver::{ArchiveOptions, ArchiverPipeline};
use greenc_vault::cache_units::is_forbidden_dev_cache_path;
use greenc_vault::canary::CanaryVerifier;
use greenc_vault::cleanup::{CleanupOptions, DeletionMethod, SafeCleaner};
use greenc_vault::profiles::{group_candidates_by_app, PresetProfiles};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};
use tauri::State;

/// Discovered cleanup candidate proposal presented to the user.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CleanupCandidateDto {
    pub id: String,
    pub profile_id: String,
    pub app_name: String,
    pub category: String,
    pub path: String,
    pub target_paths: Vec<String>,
    pub total_physical_bytes: u64,
    pub reclaimable_bytes: u64,
    pub file_count: u64,
    pub is_locked: bool,
    pub locked_file_count: u64,
    pub canary_probe_passed: bool,
    pub canary_probe_detail: String,
    pub is_orphan: bool,
    pub selected: bool,
}

/// Diagnostic item skipped during safe deletion.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkippedItemDto {
    pub path: String,
    pub reason: String,
}

/// Final summary report returned upon completion of cleanup execution.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CleanupReportDto {
    pub task_id: String,
    pub success: bool,
    pub total_candidates: u32,
    pub processed_candidates: u32,
    pub total_reclaimed_bytes: u64,
    pub total_files_deleted: u64,
    pub vault_archive_id: Option<String>,
    pub vault_archive_path: Option<String>,
    pub compressed_vault_bytes: u64,
    pub skipped_locked_files_count: u64,
    pub skipped_items: Vec<SkippedItemDto>,
    pub error_message: Option<String>,
}

/// Scans the system for cleanup candidates matching the given profile IDs.
///
/// Semantics:
/// - `None`: Parameter omitted -> defaults to the 7 safe preset profiles (excluding opt-in `orphan_radar`).
/// - `Some(vec)` if `vec.is_empty()`: Explicitly empty filter -> returns empty candidates immediately without scanning.
/// - `Some(vec)`: Scans exclusively the specified profile IDs.
#[tauri::command]
pub async fn scan_cleanup_candidates(
    profile_ids: Option<Vec<String>>,
    include_warm: Option<bool>,
    state: State<'_, AppState>,
) -> std::result::Result<Vec<CleanupCandidateDto>, String> {
    let age_mode = if include_warm.unwrap_or(false) {
        CacheCleanAgeMode::IncludeWarm
    } else {
        CacheCleanAgeMode::ColdOnly
    };
    // Fast-path: Explicit empty profile selection returns empty result immediately
    let active_profiles = match profile_ids {
        None => vec![
            "windows_temp".to_string(),
            "browser_cache".to_string(),
            "chat_media".to_string(),
            "crash_dumps".to_string(),
            "package_managers".to_string(),
            "app_logs".to_string(),
            "old_versions".to_string(),
        ],
        Some(ids) if ids.is_empty() => {
            return Ok(Vec::new());
        }
        Some(ids) => ids,
    };

    let task_id = format!("cleanup-scan-{}", chrono::Utc::now().timestamp_millis());
    let task_ctrl = Arc::new(TaskControl::new());
    state.register_task(task_id.clone(), task_ctrl.clone());

    let state_inner = state.inner().clone();
    let task_id_worker = task_id.clone();
    let result = tokio::task::spawn_blocking(move || {
        let mut candidate_dtos = Vec::new();
        let total_profiles = active_profiles.len();
        let lock_probe = NativeFileLockProbe;

        for (idx, pid) in active_profiles.iter().enumerate() {
            if task_ctrl.is_cancelled() {
                break;
            }

            let percent = ((idx as f32 / total_profiles as f32) * 90.0) as u32;
            state_inner.emit_progress(&TaskProgressEvent {
                task_id: task_id_worker.clone(),
                kind: "cleanup_scan".to_string(),
                state: "running".to_string(),
                percent,
                phase: "scan".to_string(),
                title: format!(
                    "Đang quét nhóm dữ liệu {} ({}/{})",
                    pid,
                    idx + 1,
                    total_profiles
                ),
                detail: format!("Phân tích hồ sơ {}...", pid),
                done_files: idx as u64,
                total_files: total_profiles as u64,
                done_bytes: 0,
                total_bytes: 0,
                throughput_bps: 0,
                eta_seconds: 0,
            });

            let candidates = PresetProfiles::scan_profile_candidates_with_mode(
                pid,
                age_mode,
                &task_ctrl,
                &lock_probe,
            );
            let profile_meta = PresetProfiles::get_by_id(pid);

            if !candidates.is_empty() {
                let total_bytes: u64 = candidates.iter().map(|c| c.size_bytes).sum();
                let file_count = candidates.len() as u64;
                let locked_count = candidates.iter().filter(|c| c.is_locked).count() as u64;
                let reclaimable_bytes: u64 = candidates
                    .iter()
                    .filter(|c| !c.is_locked)
                    .map(|c| c.size_bytes)
                    .sum();

                // Run 1-cycle canary probe on first unlocked candidate <= 15 MiB
                let sandbox_dir = sandbox_demo_dir();
                let canary_candidate = candidates
                    .iter()
                    .find(|c| !c.is_locked && c.size_bytes <= 15 * 1024 * 1024);
                let (canary_passed, canary_detail) = if let Some(cand) = canary_candidate {
                    match CanaryVerifier::run_sandbox_probe(cand, &sandbox_dir) {
                        Ok(res) => (
                            res.passed,
                            if res.passed {
                                "Thử nghiệm Canary thành công, dữ liệu an toàn".to_string()
                            } else {
                                res.error_detail
                                    .unwrap_or_else(|| "Thử nghiệm Canary không đạt".to_string())
                            },
                        ),
                        Err(e) => (false, format!("Canary probe error: {}", e)),
                    }
                } else {
                    (
                        true,
                        "Không cần chạy Canary (tập tin nhỏ hoặc rỗng)".to_string(),
                    )
                };

                let primary_path = candidates[0]
                    .path
                    .parent()
                    .unwrap_or(&candidates[0].path)
                    .to_string_lossy()
                    .to_string();

                let target_paths = candidates
                    .iter()
                    .take(10)
                    .map(|c| c.path.to_string_lossy().to_string())
                    .collect();

                let app_name = profile_meta
                    .as_ref()
                    .map(|p| p.name.clone())
                    .unwrap_or_else(|| pid.clone());

                let category = format!(
                    "{:?}",
                    profile_meta
                        .map(|p| p.category)
                        .unwrap_or(greenc_vault::profiles::ProfileCategory::System)
                );

                candidate_dtos.push(CleanupCandidateDto {
                    id: format!("cand_{}", pid),
                    profile_id: pid.clone(),
                    app_name,
                    category,
                    path: primary_path,
                    target_paths,
                    total_physical_bytes: total_bytes,
                    reclaimable_bytes,
                    file_count,
                    is_locked: locked_count > 0,
                    locked_file_count: locked_count,
                    canary_probe_passed: canary_passed,
                    canary_probe_detail: canary_detail,
                    is_orphan: pid == "orphan_radar",
                    selected: true,
                });
            }
        }

        state_inner.emit_progress(&TaskProgressEvent {
            task_id: task_id_worker,
            kind: "cleanup_scan".to_string(),
            state: "completed".to_string(),
            percent: 100,
            phase: "completed".to_string(),
            title: "Hoàn tất quét dọn dẹp".to_string(),
            detail: format!(
                "Tìm thấy {} nhóm ứng dụng có thể giải phóng",
                candidate_dtos.len()
            ),
            done_files: candidate_dtos.len() as u64,
            total_files: candidate_dtos.len() as u64,
            done_bytes: 0,
            total_bytes: 0,
            throughput_bps: 0,
            eta_seconds: 0,
        });

        candidate_dtos
    })
    .await
    .map_err(|e| format!("Task failed: {}", e))?;

    state.unregister_task(&task_id);
    Ok(result)
}

/// Executes safe cleanup for the selected candidate groups.
#[tauri::command]
pub async fn execute_cleanup(
    candidate_ids: Vec<String>,
    enable_vault: bool,
    permanent: bool,
    include_warm: Option<bool>,
    state: State<'_, AppState>,
) -> std::result::Result<CleanupReportDto, String> {
    if candidate_ids.is_empty() {
        return Err("Không có mục nào được chọn để dọn dẹp".to_string());
    }
    let age_mode = if include_warm.unwrap_or(false) {
        CacheCleanAgeMode::IncludeWarm
    } else {
        CacheCleanAgeMode::ColdOnly
    };

    let task_id = format!("cleanup-exec-{}", chrono::Utc::now().timestamp_millis());
    let task_ctrl = Arc::new(TaskControl::new());
    state.register_task(task_id.clone(), task_ctrl.clone());

    let state_inner = state.inner().clone();
    let task_id_worker = task_id.clone();
    let result = tokio::task::spawn_blocking(move || {
        let lock_probe = NativeFileLockProbe;
        let volume_api = NativeWin32VolumeApi;

        // Resolve vault dir
        let data_root = state_inner.settings().get_data_root().ok().flatten();
        let vault_dir = data_root
            .map(|d| d.join("Vault"))
            .unwrap_or_else(default_vault_dir);

        // Gather all clean candidates for selected profile IDs
        // Re-checking each group can take a while (it walks the folders again and probes locks).
        // Report it as a "prepare" phase so the UI shows 0/N instead of a stale finished state.
        let total_groups = candidate_ids.len() as u64;
        let emit_prepare = |done: u64, detail: String| {
            state_inner.emit_progress(&TaskProgressEvent {
                task_id: task_id_worker.clone(),
                kind: "cleanup_execute".to_string(),
                state: "running".to_string(),
                percent: (done * 10 / total_groups.max(1)) as u32,
                phase: "prepare".to_string(),
                title: "Đang chuẩn bị dọn dẹp...".to_string(),
                detail,
                done_files: done,
                total_files: total_groups,
                done_bytes: 0,
                total_bytes: 0,
                throughput_bps: 0,
                eta_seconds: 0,
            });
        };

        let mut candidates_to_clean = Vec::new();
        for (i, cid) in candidate_ids.iter().enumerate() {
            let pid = cid.trim_start_matches("cand_");
            emit_prepare(
                i as u64,
                format!("Kiểm tra lại nhóm {} ({}/{})", pid, i + 1, total_groups),
            );
            let cands = PresetProfiles::scan_profile_candidates_with_mode(
                pid,
                age_mode,
                &task_ctrl,
                &lock_probe,
            );
            candidates_to_clean.extend(cands);
        }
        emit_prepare(
            total_groups,
            format!(
                "Ghi nhận trạng thái {} tệp trước khi dọn...",
                candidates_to_clean.len()
            ),
        );

        if candidates_to_clean.is_empty() {
            return Ok(CleanupReportDto {
                task_id: task_id_worker.clone(),
                success: true,
                total_candidates: candidate_ids.len() as u32,
                processed_candidates: 0,
                total_reclaimed_bytes: 0,
                total_files_deleted: 0,
                vault_archive_id: None,
                vault_archive_path: None,
                compressed_vault_bytes: 0,
                skipped_locked_files_count: 0,
                skipped_items: vec![],
                error_message: None,
            });
        }

        let total_files = candidates_to_clean.len() as u64;
        let total_bytes: u64 = candidates_to_clean.iter().map(|c| c.size_bytes).sum();

        // Step 0: Capture pre-archive metadata snapshot BEFORE archiving commences.
        // This baseline snapshot captures (len, mtime) at T0.
        // If any file is modified, written to, or touched while ArchiverPipeline is streaming
        // or during the deletion prep window, its metadata at unlinking time will mismatch this T0 snapshot,
        // and SafeCleaner will skip unlinking the file, strictly protecting against mid-flight data loss.
        let mut snapshots = HashMap::with_capacity(candidates_to_clean.len());
        for c in &candidates_to_clean {
            let snap = match std::fs::metadata(&c.path) {
                Ok(m) => (m.len(), m.modified().unwrap_or(SystemTime::UNIX_EPOCH)),
                Err(_) => (c.size_bytes, c.mtime),
            };
            snapshots.insert(c.path.clone(), snap);
            // Defensively cover hardlink siblings under the same snapshot
            for sib in &c.hardlink_siblings {
                snapshots.entry(sib.clone()).or_insert(snap);
            }
        }

        // Step 1: Per-app Canary Vault Archiving (if enabled)
        let mut vault_archive_id = None;
        let mut vault_archive_path = None;
        let mut compressed_vault_bytes = 0u64;
        let mut archived_refs: Vec<(String, String, String, u64)> = Vec::new(); // (archive_id, app_name, category, bytes)
        let mut candidates_ready_for_unlink: Vec<greenc_core::models::CleanCandidate> = Vec::new();

        let grouped = greenc_vault::profiles::group_candidates_by_app(&candidates_to_clean);

        if enable_vault {
            state_inner.emit_progress(&TaskProgressEvent {
                task_id: task_id_worker.clone(),
                kind: "cleanup_execute".to_string(),
                state: "running".to_string(),
                percent: 10,
                phase: "archive".to_string(),
                title: "Đang lưu trữ vào Kho dự phòng...".to_string(),
                detail: format!("Nén {} tệp tin...", total_files),
                done_files: 0,
                total_files,
                done_bytes: 0,
                total_bytes,
                throughput_bps: 0,
                eta_seconds: 0,
            });

            let arch_options = ArchiveOptions {
                vault_dir: vault_dir.clone(),
                min_vault_reserve_bytes: MIN_VAULT_RESERVE_BYTES,
                ..Default::default()
            };

            let pipeline = ArchiverPipeline::new(arch_options);
            let mut cumulative_done_bytes = 0u64;

            for (app_name, category, group_items) in &grouped {
                if task_ctrl.is_cancelled() {
                    break;
                }
                let state_clone_for_progress = state_inner.clone();
                let task_id_clone = task_id_worker.clone();
                let base_bytes = cumulative_done_bytes;
                let app_label = app_name.clone();

                let manifest = pipeline
                    .archive_candidates(
                        0,
                        app_name,
                        group_items,
                        &volume_api,
                        &task_ctrl,
                        move |p| {
                            let done_now = base_bytes.saturating_add(p.done_bytes);
                            state_clone_for_progress.emit_progress(&TaskProgressEvent {
                                task_id: task_id_clone.clone(),
                                kind: "cleanup_execute".to_string(),
                                state: "running".to_string(),
                                percent: 10
                                    + ((done_now as f64 / total_bytes.max(1) as f64) * 55.0) as u32,
                                phase: "archive".to_string(),
                                title: format!("Đang sao lưu {}...", app_label),
                                detail: p.current_file,
                                done_files: p.done_files,
                                total_files,
                                done_bytes: done_now,
                                total_bytes,
                                throughput_bps: p.throughput_bps,
                                eta_seconds: p.eta_seconds,
                            });
                        },
                    )
                    .map_err(|e| format!("Lỗi tạo kho dự phòng: {}", e))?;

                let zip_p = vault_dir.join(format!("{}.zip", manifest.archive_id));
                let man_p = vault_dir.join(format!("{}.manifest.json", manifest.archive_id));
                let _ = manifest.persist_to_db(&state_inner.db, &zip_p, &man_p);

                if vault_archive_id.is_none() {
                    vault_archive_id = Some(manifest.archive_id.clone());
                    vault_archive_path = Some(zip_p.to_string_lossy().to_string());
                }
                compressed_vault_bytes =
                    compressed_vault_bytes.saturating_add(manifest.compressed_size);
                cumulative_done_bytes = cumulative_done_bytes.saturating_add(manifest.total_size);
                archived_refs.push((
                    manifest.archive_id.clone(),
                    app_name.clone(),
                    category.clone(),
                    manifest.total_size,
                ));
                // Only items from successfully archived groups are eligible for unlinking.
                candidates_ready_for_unlink.extend(group_items.iter().cloned());
            }
        } else {
            candidates_ready_for_unlink = candidates_to_clean.clone();
        }

        // Step 2: Two-Phase Safe Deletion
        state_inner.emit_progress(&TaskProgressEvent {
            task_id: task_id_worker.clone(),
            kind: "cleanup_execute".to_string(),
            state: "running".to_string(),
            percent: 70,
            phase: "delete".to_string(),
            title: "Đang xóa an toàn các tệp đã lưu trữ...".to_string(),
            detail: "Kiểm tra khóa và phiên bản tệp tin trước khi giải phóng...".to_string(),
            done_files: 0,
            total_files,
            done_bytes: 0,
            total_bytes,
            throughput_bps: 0,
            eta_seconds: 0,
        });

        // (Snapshot was already captured in Step 0 prior to archiving)

        let deletion_method = if permanent {
            DeletionMethod::Permanent
        } else {
            DeletionMethod::RecycleBin
        };

        let cleaner = SafeCleaner::new(
            &lock_probe,
            &volume_api,
            None,
            CleanupOptions {
                deletion_method,
                min_reserve_bytes: MIN_VAULT_RESERVE_BYTES,
                prune_empty_directories: true,
            },
        );

        let manifest_items: Vec<greenc_core::models::FileManifestItem> =
            candidates_ready_for_unlink
                .iter()
                .enumerate()
                .map(|(i, c)| greenc_core::models::FileManifestItem {
                    id: None,
                    archive_id: None,
                    original_path: c.path.clone(),
                    rel_arcname: format!("item_{:05}", i + 1),
                    size_bytes: c.size_bytes,
                    sha256: String::new(),
                    mtime: 0.0,
                    atime: 0.0,
                    hardlink_paths: c.hardlink_siblings.clone(),
                    restored_individually: false,
                })
                .collect();

        let clean_res = cleaner
            .unlink_archived_items(&manifest_items, &snapshots)
            .map_err(|e| format!("Lỗi xóa tệp tin: {}", e))?;

        // Record actual freed bytes (excluding skipped files) per app group for analytics scorecard
        if clean_res.bytes_freed > 0 {
            let skipped_paths: std::collections::HashSet<std::path::PathBuf> = clean_res
                .skipped_items
                .iter()
                .map(|(p, _)| p.clone())
                .collect();
            let now = chrono::Utc::now();
            let ts = now.to_rfc3339();
            let date = now.format("%Y-%m-%d").to_string();

            let archive_id_by_app: HashMap<&str, &str> = archived_refs
                .iter()
                .map(|(aid, app, _, _)| (app.as_str(), aid.as_str()))
                .collect();

            for (app_name, category, items) in &grouped {
                if enable_vault && !archive_id_by_app.contains_key(app_name.as_str()) {
                    continue;
                }
                let actual_group_bytes: u64 = items
                    .iter()
                    .filter(|c| !skipped_paths.contains(&c.path))
                    .map(|c| c.size_bytes)
                    .fold(0u64, u64::saturating_add);
                if actual_group_bytes > 0 {
                    let (source_kind, source_ref) = if enable_vault {
                        (
                            "cleanup_vault",
                            archive_id_by_app
                                .get(app_name.as_str())
                                .copied()
                                .unwrap_or(task_id_worker.as_str())
                                .to_string(),
                        )
                    } else {
                        ("cleanup_direct", task_id_worker.clone())
                    };
                    let _ =
                        state_inner
                            .db
                            .record_savings_event(&greenc_storage::SavingsEventInput {
                                timestamp: ts.clone(),
                                event_date: date.clone(),
                                source_kind: source_kind.to_string(),
                                source_ref,
                                app_name: app_name.clone(),
                                category: category.clone(),
                                bytes_freed: actual_group_bytes,
                                drive_letter: "C".to_string(),
                            });
                }
            }
        }

        let skipped_dtos = clean_res
            .skipped_items
            .into_iter()
            .map(|(p, r)| SkippedItemDto {
                path: p.to_string_lossy().to_string(),
                reason: r,
            })
            .collect();

        // Final completion event
        state_inner.emit_progress(&TaskProgressEvent {
            task_id: task_id_worker.clone(),
            kind: "cleanup_execute".to_string(),
            state: "completed".to_string(),
            percent: 100,
            phase: "completed".to_string(),
            title: "Hoàn tất dọn dẹp an toàn".to_string(),
            detail: format!(
                "Đã giải phóng {} tệp tin ({})",
                clean_res.files_deleted, clean_res.bytes_freed
            ),
            done_files: clean_res.files_deleted,
            total_files,
            done_bytes: clean_res.bytes_freed,
            total_bytes,
            throughput_bps: 0,
            eta_seconds: 0,
        });

        Ok(CleanupReportDto {
            task_id: task_id_worker,
            success: true,
            total_candidates: candidate_ids.len() as u32,
            processed_candidates: candidate_ids.len() as u32,
            total_reclaimed_bytes: clean_res.bytes_freed,
            total_files_deleted: clean_res.files_deleted,
            vault_archive_id,
            vault_archive_path,
            compressed_vault_bytes,
            skipped_locked_files_count: clean_res.skipped_files_count,
            skipped_items: skipped_dtos,
            error_message: None,
        })
    })
    .await
    .map_err(|e| format!("Cleanup task error: {}", e))?;

    state.unregister_task(&task_id);
    result
}

/// Controls an active background task (pause, resume, cancel).
#[tauri::command]
pub async fn control_task(
    task_id: String,
    action: String,
    state: State<'_, AppState>,
) -> std::result::Result<bool, String> {
    Ok(state.control_task(&task_id, &action))
}

/// DTO describing a Warm cache (7-30 days idle) candidate or locked item for CleanupPage offload.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WarmCacheOffloadCandidateDto {
    pub id: String,
    pub label: String,
    pub path: String,
    pub bytes: u64,
    pub idle_days: u64,
    pub skipped_reason: Option<String>,
}

/// Result for a single offloaded Warm cache directory.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WarmCacheOffloadItemResultDto {
    pub id: String,
    pub label: String,
    pub target_path: String,
    pub moved_bytes: u64,
}

/// Aggregated report returned after offloading selected Warm caches to a fixed NTFS drive.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WarmCacheOffloadReportDto {
    pub task_id: String,
    pub target_drive: String,
    pub moved_count: usize,
    pub total_moved_bytes: u64,
    pub moved_items: Vec<WarmCacheOffloadItemResultDto>,
    pub skipped_locked_count: usize,
    pub warnings: Vec<String>,
}

fn format_target_drive_label(root: &Path) -> String {
    if let Some(letter) = parse_windows_drive_letter(&root.to_string_lossy()) {
        letter.to_string()
    } else {
        root.to_string_lossy().to_string()
    }
}

fn resolve_secondary_offload_root(
    target_drive: Option<&str>,
    state: &AppState,
    vol_api: &NativeWin32VolumeApi,
    require_target: bool,
) -> std::result::Result<Option<(PathBuf, PathBuf, char)>, String> {
    let drives = list_drives_native().unwrap_or_default();
    let sys_drive = drives.iter().find(|d| d.is_system);
    let sys_root = sys_drive.map(|d| d.root.clone()).unwrap_or_else(|| {
        if cfg!(windows) {
            PathBuf::from("C:\\")
        } else {
            PathBuf::from("/")
        }
    });
    let sys_letter = sys_drive
        .map(|d| d.drive_letter)
        .unwrap_or(if cfg!(windows) { 'C' } else { '/' });

    if let Some(raw) = target_drive {
        let root = parse_target_root(raw).ok_or_else(|| {
            format!("Ổ đĩa/phân vùng đích không hợp lệ: '{raw}' (ví dụ: D: hoặc /mnt/data)")
        })?;
        let valid = validate_warm_cache_target_root(&root, &sys_root, vol_api)
            .map_err(|e| e.to_string())?;
        return Ok(Some((valid, sys_root, sys_letter)));
    }

    let configured = state
        .settings()
        .get_data_root()
        .ok()
        .flatten()
        .and_then(|p| {
            if let Some(letter) =
                parse_windows_drive_letter(&p.to_string_lossy().chars().take(2).collect::<String>())
            {
                drives
                    .iter()
                    .find(|d| {
                        d.drive_letter.eq_ignore_ascii_case(&letter)
                            && d.is_eligible
                            && !d.is_system
                    })
                    .map(|d| d.root.clone())
            } else {
                drives
                    .iter()
                    .filter(|d| d.is_eligible && !d.is_system)
                    .filter(|d| p.starts_with(&d.root))
                    .max_by_key(|d| d.root.as_os_str().len())
                    .map(|d| d.root.clone())
            }
        });

    let candidate_root = configured.or_else(|| {
        recommend_drive_info(&drives)
            .filter(|d| d.is_eligible && !d.is_system)
            .map(|d| d.root.clone())
    });

    match candidate_root {
        Some(root) => match validate_warm_cache_target_root(&root, &sys_root, vol_api) {
            Ok(valid) => Ok(Some((valid, sys_root, sys_letter))),
            Err(e) if require_target => Err(e.to_string()),
            Err(_) => Ok(None),
        },
        None if require_target => Err(
            "Không tìm thấy phân vùng/ổ đĩa phụ cố định khả dụng để chuyển cache ấm.".to_string(),
        ),
        None => Ok(None),
    }
}

/// Scans allowlisted Warm caches (7-30 days idle, >= 20 MiB) eligible for symlink/junction offload.
#[tauri::command]
pub async fn scan_warm_cache_offload_candidates(
    target_drive: Option<String>,
    state: State<'_, AppState>,
) -> std::result::Result<Vec<WarmCacheOffloadCandidateDto>, String> {
    let state_inner = state.inner().clone();
    tokio::task::spawn_blocking(move || {
        let vol_api = NativeWin32VolumeApi;
        let Some((target_root, _sys_root, _sys_letter)) =
            resolve_secondary_offload_root(target_drive.as_deref(), &state_inner, &vol_api, false)?
        else {
            return Ok(Vec::new());
        };

        let task_ctrl = TaskControl::new();
        let reparse_api = NativeReparsePointApi;
        let lock_probe = NativeFileLockProbe;
        let proc_probe = NativeProcessServiceProbe;
        let dev_probe = NativeDevToolProbe;

        let active_relocs: Vec<PathBuf> = state_inner
            .db
            .list_relocations(Some("done"))
            .unwrap_or_default()
            .into_iter()
            .map(|r| r.source_path)
            .collect();

        let scan = discover_warm_cache_candidates_for_root(
            &WarmCacheEnv::from_process_env(),
            &target_root,
            &CacheHeatPolicy::default(),
            SystemTime::now(),
            &task_ctrl,
            &reparse_api,
            &lock_probe,
            &proc_probe,
            &dev_probe,
        );

        let mut dtos = Vec::new();
        for item in scan.candidates {
            if overlaps_active_relocation(&item.candidate.source_path, &active_relocs) {
                continue;
            }
            if vol_api.is_same_volume(&item.candidate.source_path, &target_root) {
                continue;
            }
            dtos.push(WarmCacheOffloadCandidateDto {
                id: item.candidate.id,
                label: item.candidate.name,
                path: item.candidate.source_path.to_string_lossy().to_string(),
                bytes: item.candidate.size_bytes,
                idle_days: item.idle_days,
                skipped_reason: None,
            });
        }

        for skipped in scan.skipped {
            if !matches!(
                skipped.kind,
                WarmCacheSkipKind::Locked | WarmCacheSkipKind::DevToolBusy
            ) {
                continue;
            }
            if overlaps_active_relocation(&skipped.path, &active_relocs) {
                continue;
            }
            if vol_api.is_same_volume(&skipped.path, &target_root) {
                continue;
            }
            dtos.push(WarmCacheOffloadCandidateDto {
                id: warm_cache_app_id(&skipped.slug),
                label: skipped.label,
                path: skipped.path.to_string_lossy().to_string(),
                bytes: skipped.bytes,
                idle_days: skipped.idle_days.unwrap_or(0),
                skipped_reason: Some(skipped.reason),
            });
        }

        Ok(dtos)
    })
    .await
    .map_err(|e| format!("Warm cache scan task failed: {e}"))?
}

/// Offloads selected Warm cache directories to an eligible secondary drive/mount behind links.
#[tauri::command]
pub async fn offload_warm_caches(
    candidate_ids: Vec<String>,
    target_drive: Option<String>,
    state: State<'_, AppState>,
) -> std::result::Result<WarmCacheOffloadReportDto, String> {
    if candidate_ids.is_empty() {
        return Err("Chưa chọn mục cache ấm nào để chuyển.".to_string());
    }

    let task_id = format!(
        "warm-cache-offload-{}",
        chrono::Utc::now().timestamp_millis()
    );
    let task_ctrl = Arc::new(TaskControl::new());
    state.register_task(task_id.clone(), Arc::clone(&task_ctrl));

    let state_inner = state.inner().clone();
    let task_id_worker = task_id.clone();
    let result = tokio::task::spawn_blocking(move || {
        let vol_api = NativeWin32VolumeApi;
        let (target_root, _sys_root, sys_letter) =
            resolve_secondary_offload_root(target_drive.as_deref(), &state_inner, &vol_api, true)?
                .ok_or_else(|| {
                    "Không tìm thấy phân vùng/ổ đĩa phụ cố định khả dụng để chuyển cache ấm."
                        .to_string()
                })?;

        let reparse_api = NativeReparsePointApi;
        let lock_probe = NativeFileLockProbe;
        let proc_probe = NativeProcessServiceProbe;
        let shell_api = NativeShellFolderApi;
        let dev_probe = NativeDevToolProbe;

        let active_relocs: Vec<PathBuf> = state_inner
            .db
            .list_relocations(Some("done"))
            .unwrap_or_default()
            .into_iter()
            .map(|r| r.source_path)
            .collect();

        let selected_set: HashSet<String> = candidate_ids.into_iter().collect();
        let mut scan = discover_warm_cache_candidates_for_root(
            &WarmCacheEnv::from_process_env(),
            &target_root,
            &CacheHeatPolicy::default(),
            SystemTime::now(),
            &task_ctrl,
            &reparse_api,
            &lock_probe,
            &proc_probe,
            &dev_probe,
        );
        scan.candidates
            .retain(|c| selected_set.contains(&c.candidate.id));
        scan.skipped
            .retain(|s| selected_set.contains(&warm_cache_app_id(&s.slug)));

        for item in &scan.candidates {
            validate_warm_cache_target_root(&target_root, &item.candidate.source_path, &vol_api)
                .map_err(|e| e.to_string())?;
        }

        let grand_total_bytes: u64 = scan
            .candidates
            .iter()
            .map(|c| c.candidate.size_bytes)
            .fold(0u64, u64::saturating_add);
        let st_prog = state_inner.clone();
        let tid = task_id_worker.clone();
        let mut last_idx: usize = 0;
        let mut prev_item_size: u64 = 0;
        let mut done_base: u64 = 0;
        let mut last_emit = Instant::now()
            .checked_sub(Duration::from_millis(200))
            .unwrap_or_else(Instant::now);

        let offload_report = execute_warm_cache_offload_to_root(
            scan,
            &active_relocs,
            &target_root,
            None,
            0,
            &state_inner.db,
            &vol_api,
            &reparse_api,
            &proc_probe,
            &shell_api,
            &task_ctrl,
            move |idx, total_items, item, done_b, done_f, rel_file| {
                if idx != last_idx {
                    if last_idx > 0 {
                        done_base = done_base.saturating_add(prev_item_size);
                    }
                    last_idx = idx;
                    prev_item_size = item.candidate.size_bytes;
                }
                if last_emit.elapsed() < Duration::from_millis(100) {
                    return;
                }
                last_emit = Instant::now();
                let cur = done_base.saturating_add(done_b);
                let pct = if grand_total_bytes > 0 {
                    (((cur as f64 / grand_total_bytes as f64) * 98.0) as u32).min(99)
                } else {
                    ((idx * 95) / total_items.max(1)) as u32
                };
                st_prog.emit_progress(&TaskProgressEvent {
                    task_id: tid.clone(),
                    kind: "relocate_batch".to_string(),
                    state: "running".to_string(),
                    percent: pct,
                    phase: "moving".to_string(),
                    title: format!("Đang chuyển ({idx}/{total_items}) {}", item.candidate.name),
                    detail: rel_file.to_string(),
                    done_files: done_f,
                    total_files: item.candidate.file_count,
                    done_bytes: cur,
                    total_bytes: grand_total_bytes,
                    throughput_bps: 0,
                    eta_seconds: 0,
                });
            },
        );

        let mut moved_items = Vec::new();
        for moved in offload_report.moved {
            if moved.bytes_moved > 0 {
                let now_utc = chrono::Utc::now();
                let _ = state_inner
                    .db
                    .record_savings_event(&greenc_storage::SavingsEventInput {
                        timestamp: now_utc.to_rfc3339(),
                        event_date: now_utc.format("%Y-%m-%d").to_string(),
                        source_kind: "relocate".to_string(),
                        source_ref: moved.record.id.map(|i| i.to_string()).unwrap_or_default(),
                        app_name: moved.label.clone(),
                        category: "relocate".to_string(),
                        bytes_freed: moved.bytes_moved,
                        drive_letter: sys_letter.to_string(),
                    });
            }
            moved_items.push(WarmCacheOffloadItemResultDto {
                id: moved.candidate_id,
                label: moved.label,
                target_path: moved.target_path.to_string_lossy().to_string(),
                moved_bytes: moved.bytes_moved,
            });
        }

        let moved_count = moved_items.len();
        state_inner.emit_progress(&TaskProgressEvent {
            task_id: task_id_worker.clone(),
            kind: "relocate_batch".to_string(),
            state: if task_ctrl.is_cancelled() {
                "cancelled"
            } else {
                "completed"
            }
            .to_string(),
            percent: 100,
            phase: "completed".to_string(),
            title: "Hoàn tất chuyển cache ấm sang ổ phụ".to_string(),
            detail: format!("Đã chuyển {moved_count} mục sang {}", target_root.display()),
            done_files: moved_count as u64,
            total_files: moved_count as u64,
            done_bytes: offload_report.total_moved_bytes,
            total_bytes: grand_total_bytes,
            throughput_bps: 0,
            eta_seconds: 0,
        });

        Ok(WarmCacheOffloadReportDto {
            task_id: task_id_worker,
            target_drive: format_target_drive_label(&target_root),
            moved_count,
            total_moved_bytes: offload_report.total_moved_bytes,
            moved_items,
            skipped_locked_count: offload_report.skipped_locked.len(),
            warnings: offload_report.warnings,
        })
    })
    .await
    .map_err(|e| format!("Warm cache offload task failed: {e}"))?;

    state.unregister_task(&task_id);
    result
}

/// Preview entry for an app affected by Stage 4 emergency Hot cache cleanup.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmergencyHotCachePreviewItemDto {
    pub app_name: String,
    pub file_count: u64,
    pub bytes: u64,
}

/// Result of previewing (`confirm = false`) or executing (`confirm = true`) Stage 4 emergency
/// Hot regenerable cache cleanup (`CacheCleanAgeMode::EmergencyAll`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmergencyHotCacheReportDto {
    pub executed: bool,
    pub affected_apps: Vec<EmergencyHotCachePreviewItemDto>,
    pub total_reclaimed_bytes: u64,
    pub total_files_deleted: u64,
    pub vault_archive_id: Option<String>,
    pub reason: String,
}

/// Stage 4 explicit user emergency Hot-cache cleanup (spec §1a #2 & #7).
///
/// - When `confirm == false`: read-only preview listing affected apps and reclaimable bytes so
///   the UI confirmation dialog can name every affected app before deleting anything.
/// - When `confirm == true`: archives unlocked regenerable caches into Vault and deletes them,
///   strictly preserving `is_protected_browser_user_data_path` and forbidden dev-cache control files.
#[tauri::command]
pub async fn emergency_clean_hot_caches(
    confirm: bool,
    state: State<'_, AppState>,
) -> std::result::Result<EmergencyHotCacheReportDto, String> {
    let task_id = format!("emergency-hot-{}", chrono::Utc::now().timestamp_millis());
    let task_ctrl = Arc::new(TaskControl::new());
    if confirm {
        state.register_task(task_id.clone(), Arc::clone(&task_ctrl));
    }

    let state_inner = state.inner().clone();
    let result = tokio::task::spawn_blocking(move || {
        let locale = state_inner
            .settings()
            .get_language()
            .ok()
            .flatten()
            .unwrap_or_else(|| "vi".to_string());
        let reason = state_inner
            .catalog
            .tr(&locale, STAGE_EMERGENCY_HOT_REASON_KEY, &[]);

        let lock_probe = NativeFileLockProbe;
        let vol_api = NativeWin32VolumeApi;
        let emergency_profiles = ["browser_cache", "chat_media", "package_managers"];
        let mut all_cands = Vec::new();
        for pid in emergency_profiles {
            if task_ctrl.is_cancelled() {
                break;
            }
            all_cands.extend(PresetProfiles::scan_profile_candidates_with_mode(
                pid,
                CacheCleanAgeMode::EmergencyAll,
                &task_ctrl,
                &lock_probe,
            ));
        }

        let unlocked: Vec<_> = all_cands
            .into_iter()
            .filter(|c| !c.is_locked)
            .filter(|c| !is_protected_browser_user_data_path(&c.path))
            .filter(|c| c.profile_id != "package_managers" || !is_forbidden_dev_cache_path(&c.path))
            .collect();

        let mut affected_apps: Vec<EmergencyHotCachePreviewItemDto> =
            group_candidates_by_app(&unlocked)
                .into_iter()
                .map(|(app_name, _, items)| EmergencyHotCachePreviewItemDto {
                    app_name,
                    file_count: items.len() as u64,
                    bytes: items.iter().map(|c| c.size_bytes).sum(),
                })
                .collect();
        affected_apps.sort_by(|a, b| {
            b.bytes
                .cmp(&a.bytes)
                .then_with(|| a.app_name.cmp(&b.app_name))
        });

        let preview_bytes: u64 = unlocked.iter().map(|c| c.size_bytes).sum();
        if !confirm || unlocked.is_empty() {
            return Ok(EmergencyHotCacheReportDto {
                executed: false,
                affected_apps,
                total_reclaimed_bytes: preview_bytes,
                total_files_deleted: unlocked.len() as u64,
                vault_archive_id: None,
                reason,
            });
        }

        let mut snapshots = HashMap::with_capacity(unlocked.len());
        for c in &unlocked {
            let snap = std::fs::metadata(&c.path)
                .map(|m| (m.len(), m.modified().unwrap_or(SystemTime::UNIX_EPOCH)))
                .unwrap_or((c.size_bytes, c.mtime));
            snapshots.insert(c.path.clone(), snap);
        }

        let vault_dir = state_inner
            .settings()
            .vault_dir(&default_vault_dir())
            .unwrap_or_else(|_| default_vault_dir());
        let retention_days = state_inner.settings().get_retention_days().unwrap_or(14);
        let pipeline = ArchiverPipeline::new(ArchiveOptions {
            vault_dir: vault_dir.clone(),
            retention_days,
            min_vault_reserve_bytes: MIN_VAULT_RESERVE_BYTES,
            ..Default::default()
        });
        let manifest = pipeline
            .archive_candidates(
                0,
                "EmergencyHotCache",
                &unlocked,
                &vol_api,
                &task_ctrl,
                |_| {},
            )
            .map_err(|e| format!("Không thể nén vào Kho an toàn trước khi dọn khẩn cấp: {e}"))?;
        let zip_p = vault_dir.join(format!("{}.zip", manifest.archive_id));
        let man_p = vault_dir.join(format!("{}.manifest.json", manifest.archive_id));
        manifest
            .persist_to_db(&state_inner.db, &zip_p, &man_p)
            .map_err(|e| format!("Không thể lưu thông tin Kho an toàn: {e}"))?;

        let pkg_mgr_paths: HashSet<&Path> = unlocked
            .iter()
            .filter(|c| c.profile_id == "package_managers")
            .map(|c| c.path.as_path())
            .collect();
        let pkg_mgr_blocked =
            !pkg_mgr_paths.is_empty() && NativeDevToolProbe.detect_busy_tools().is_any_busy();
        let items: Vec<greenc_core::models::FileManifestItem> = if pkg_mgr_blocked {
            manifest
                .files
                .iter()
                .filter(|item| !pkg_mgr_paths.contains(item.original_path.as_path()))
                .cloned()
                .collect()
        } else {
            manifest.files.clone()
        };

        let cleaner = SafeCleaner::new(
            &lock_probe,
            &vol_api,
            None,
            CleanupOptions {
                deletion_method: DeletionMethod::Permanent,
                min_reserve_bytes: MIN_VAULT_RESERVE_BYTES,
                prune_empty_directories: true,
            },
        );
        let clean_res = cleaner
            .unlink_archived_items(&items, &snapshots)
            .map_err(|e| format!("Lỗi khi dọn cache khẩn cấp: {e}"))?;

        if clean_res.bytes_freed > 0 {
            let now_utc = chrono::Utc::now();
            let _ = state_inner
                .db
                .record_savings_event(&greenc_storage::SavingsEventInput {
                    timestamp: now_utc.to_rfc3339(),
                    event_date: now_utc.format("%Y-%m-%d").to_string(),
                    source_kind: "cleanup_vault".to_string(),
                    source_ref: manifest.archive_id.clone(),
                    app_name: "EmergencyHotCache".to_string(),
                    category: "emergency_cache".to_string(),
                    bytes_freed: clean_res.bytes_freed,
                    drive_letter: if cfg!(windows) { "C" } else { "/" }.to_string(),
                });
        }

        Ok(EmergencyHotCacheReportDto {
            executed: true,
            affected_apps,
            total_reclaimed_bytes: clean_res.bytes_freed,
            total_files_deleted: clean_res.files_deleted,
            vault_archive_id: Some(manifest.archive_id),
            reason,
        })
    })
    .await
    .map_err(|e| format!("Emergency hot cache task failed: {e}"))?;

    if confirm {
        state.unregister_task(&task_id);
    }
    result
}
