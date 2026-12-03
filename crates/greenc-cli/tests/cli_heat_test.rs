//! CLI contract tests for Phase 1 heat gating (`--include-warm` and `analyze --json` `cache_heat`).
#![cfg_attr(not(unix), allow(unused_imports, dead_code, unused_variables))]
#![deny(unsafe_code)]

use clap::Parser;
use greenc_cli::{Cli, Commands, RelocateCommands};

#[test]
fn cli_parses_include_warm_flag_on_analyze_and_clean() {
    let analyze_default = Cli::try_parse_from(["greenc", "analyze", "--json"]).unwrap();
    match analyze_default.command {
        Commands::Analyze { include_warm, .. } => assert!(!include_warm),
        other => panic!("unexpected command: {other:?}"),
    }

    let analyze_warm =
        Cli::try_parse_from(["greenc", "analyze", "--include-warm", "--json"]).unwrap();
    match analyze_warm.command {
        Commands::Analyze { include_warm, .. } => assert!(include_warm),
        other => panic!("unexpected command: {other:?}"),
    }

    let clean_default = Cli::try_parse_from(["greenc", "clean", "--dry-run", "--json"]).unwrap();
    match clean_default.command {
        Commands::Clean { include_warm, .. } => assert!(!include_warm),
        other => panic!("unexpected command: {other:?}"),
    }

    let clean_warm =
        Cli::try_parse_from(["greenc", "clean", "--dry-run", "--include-warm", "--json"]).unwrap();
    match clean_warm.command {
        Commands::Clean { include_warm, .. } => assert!(include_warm),
        other => panic!("unexpected command: {other:?}"),
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn cli_analyze_and_clean_dry_run_respect_heat_gating_and_emit_cache_heat() {
    use std::fs::FileTimes;
    use std::path::Path;
    use std::process::Command;
    use std::time::{Duration, SystemTime};
    use tempfile::tempdir;

    const DAY: u64 = 86_400;

    fn write_aged(path: &Path, bytes: &[u8], age_days: u64, now: SystemTime) {
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p).unwrap();
        }
        std::fs::write(path, bytes).unwrap();
        let ts = now - Duration::from_secs(age_days * DAY);
        let f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        f.set_times(FileTimes::new().set_modified(ts).set_accessed(ts))
            .unwrap();
    }

    let tmp = tempdir().unwrap();
    let home = tmp.path().join("fake_home");
    let xdg_cache = home.join(".cache");
    let xdg_config = home.join(".config");
    let xdg_data = home.join(".local/share");
    let xdg_state = home.join(".local/state");
    let now = SystemTime::now();

    // Hot browser cache (2d)
    write_aged(
        &xdg_cache.join("google-chrome/Default/Cache/hot.bin"),
        &vec![1u8; 1000],
        2,
        now,
    );
    // Warm browser cache (15d)
    write_aged(
        &xdg_cache.join("chromium/Default/Cache/warm.bin"),
        &vec![2u8; 2000],
        15,
        now,
    );
    // Cold browser cache (45d)
    write_aged(
        &xdg_cache.join("BraveSoftware/Brave-Browser/Default/Cache/cold.bin"),
        &vec![3u8; 3000],
        45,
        now,
    );
    // Warm chat cache (12d)
    write_aged(
        &xdg_config.join("discord/Cache/chat_warm.bin"),
        &vec![4u8; 4000],
        12,
        now,
    );
    // Protected Chrome cookies (60d) must NEVER be counted or cleaned
    write_aged(
        &xdg_config.join("google-chrome/Default/Cookies"),
        &vec![9u8; 5000],
        60,
        now,
    );

    let bin = env!("CARGO_BIN_EXE_greenc-cli");
    let run_cli = |args: &[&str]| -> serde_json::Value {
        let out = Command::new(bin)
            .args(args)
            .env("HOME", &home)
            .env("XDG_CACHE_HOME", &xdg_cache)
            .env("XDG_CONFIG_HOME", &xdg_config)
            .env("XDG_DATA_HOME", &xdg_data)
            .env("XDG_STATE_HOME", &xdg_state)
            .output()
            .expect("failed to run greenc-cli");
        assert!(
            out.status.success(),
            "greenc-cli failed: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        serde_json::from_slice(&out.stdout).expect("valid JSON stdout")
    };

    // 1. Default `analyze --json` (ColdOnly): only Cold browser cache (3000B) in proposals;
    //    `cache_heat` reports all 4 roots with accurate heat tiers.
    let a_cold = run_cli(&["analyze", "--json"]);
    let heat_entries = a_cold
        .get("cache_heat")
        .and_then(|v| v.as_array())
        .expect("analyze --json must include cache_heat array");
    assert_eq!(
        heat_entries.len(),
        4,
        "expected 4 cache roots: {heat_entries:?}"
    );

    let find_heat = |substr: &str| {
        heat_entries
            .iter()
            .find(|e| e["path"].as_str().unwrap_or("").contains(substr))
            .unwrap_or_else(|| panic!("missing cache_heat entry containing {substr}"))
    };
    assert_eq!(find_heat("google-chrome/Default/Cache")["heat"], "hot");
    assert_eq!(find_heat("chromium/Default/Cache")["heat"], "warm");
    assert_eq!(find_heat("Brave-Browser/Default/Cache")["heat"], "cold");
    assert_eq!(find_heat("discord/Cache")["heat"], "warm");
    assert_eq!(find_heat("discord/Cache")["profile_id"], "chat_media");
    assert_eq!(find_heat("discord/Cache")["total_bytes"], 4000);
    assert!(find_heat("discord/Cache")["idle_days"].as_u64().unwrap() >= 11);

    // ColdOnly clean dry-run: ONLY cold.bin (1 file, 3000 bytes).
    let c_cold = run_cli(&[
        "clean",
        "--apps",
        "browser_cache,chat_media",
        "--dry-run",
        "--json",
    ]);
    assert_eq!(c_cold["cleaned_files"], 1);
    assert_eq!(c_cold["reclaimed_bytes"], 3000);

    // IncludeWarm clean dry-run: warm.bin (2000) + cold.bin (3000) + chat_warm.bin (4000) = 3 files, 9000 bytes.
    // Hot chrome cache (1000) and Cookies (5000) MUST remain excluded!
    let c_warm = run_cli(&[
        "clean",
        "--apps",
        "browser_cache,chat_media",
        "--dry-run",
        "--include-warm",
        "--json",
    ]);
    assert_eq!(c_warm["cleaned_files"], 3);
    assert_eq!(c_warm["reclaimed_bytes"], 9000);
}

#[test]
fn cli_parses_relocate_warm_caches_flags() {
    let parsed = Cli::try_parse_from([
        "greenc",
        "relocate",
        "warm-caches",
        "--target",
        "D:",
        "--dry-run",
        "--json",
    ])
    .unwrap();
    assert!(parsed.json);
    match parsed.command {
        Commands::Relocate {
            action: RelocateCommands::WarmCaches { target, dry_run },
        } => {
            assert_eq!(target.as_deref(), Some("D:"));
            assert!(dry_run);
        }
        other => panic!("unexpected command: {other:?}"),
    }

    let defaults = Cli::try_parse_from(["greenc", "relocate", "warm-caches"]).unwrap();
    match defaults.command {
        Commands::Relocate {
            action: RelocateCommands::WarmCaches { target, dry_run },
        } => {
            assert_eq!(target, None);
            assert!(!dry_run);
        }
        other => panic!("unexpected command: {other:?}"),
    }
}

#[cfg(not(windows))]
#[test]
fn cli_relocate_warm_caches_validates_unix_mount_and_rejects_same_volume() {
    use greenc_cli::{execute_cli, EXIT_PRECONDITION_BLOCKED};
    use greenc_core::task::TaskControl;
    use std::sync::Arc;
    use tempfile::tempdir;

    let tmp = tempdir().unwrap();
    let db_path = tmp.path().join("greenc.db");
    let ctrl = Arc::new(TaskControl::new());

    // Explicitly passing `/` (same volume as system root) must be cleanly blocked with exit 2.
    let cli = Cli::try_parse_from([
        "greenc",
        "relocate",
        "warm-caches",
        "--target",
        "/",
        "--dry-run",
        "--json",
    ])
    .unwrap();
    let out = execute_cli(cli, &db_path, &ctrl);

    assert_eq!(out.exit_code, EXIT_PRECONDITION_BLOCKED);
    let parsed: serde_json::Value =
        serde_json::from_str(&out.stdout).expect("stdout must be valid JSON");
    assert_eq!(parsed["exit_code"], EXIT_PRECONDITION_BLOCKED);
    let err_msg = parsed["error"].as_str().unwrap_or("");
    assert!(
        !err_msg.contains("Windows only"),
        "Unix warm-cache offload should now be enabled instead of saying Windows-only, got: {err_msg}"
    );
    assert!(
        err_msg.contains("cùng ổ đĩa") || err_msg.contains("phân vùng"),
        "expected same-volume or mount validation error, got: {err_msg}"
    );
}

#[test]
fn cli_parses_clean_emergency_and_yes_flags() {
    let parsed = Cli::try_parse_from([
        "greenc",
        "clean",
        "--emergency",
        "--yes",
        "--dry-run",
        "--json",
    ])
    .unwrap();
    match parsed.command {
        Commands::Clean {
            emergency,
            yes,
            dry_run,
            ..
        } => {
            assert!(emergency);
            assert!(yes);
            assert!(dry_run);
        }
        other => panic!("unexpected command: {other:?}"),
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn cli_clean_emergency_requires_yes_in_noninteractive_and_protects_cookies() {
    use std::fs::FileTimes;
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::time::{Duration, SystemTime};
    use tempfile::tempdir;

    const DAY: u64 = 86_400;

    fn write_aged(path: &Path, bytes: &[u8], age_days: u64, now: SystemTime) {
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p).unwrap();
        }
        std::fs::write(path, bytes).unwrap();
        let ts = now - Duration::from_secs(age_days * DAY);
        let f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        f.set_times(FileTimes::new().set_modified(ts).set_accessed(ts))
            .unwrap();
    }

    let tmp = tempdir().unwrap();
    let home = tmp.path().join("fake_home");
    let xdg_cache = home.join(".cache");
    let xdg_config = home.join(".config");
    let xdg_data = home.join(".local/share");
    let xdg_state = home.join(".local/state");
    let now = SystemTime::now();

    let hot_path = xdg_cache.join("google-chrome/Default/Cache/hot.bin");
    write_aged(&hot_path, &vec![1u8; 1000], 1, now);
    write_aged(
        &xdg_cache.join("chromium/Default/Cache/warm.bin"),
        &vec![2u8; 2000],
        15,
        now,
    );
    write_aged(
        &xdg_cache.join("BraveSoftware/Brave-Browser/Default/Cache/cold.bin"),
        &vec![3u8; 3000],
        45,
        now,
    );
    let cookies_path = xdg_config.join("google-chrome/Default/Cookies");
    write_aged(&cookies_path, &vec![9u8; 5000], 60, now);

    let bin = env!("CARGO_BIN_EXE_greenc-cli");

    // 1. `--emergency --dry-run` previews Hot + Warm + Cold (6000 bytes), NEVER Cookies, changes nothing.
    let dry = Command::new(bin)
        .args([
            "clean",
            "--apps",
            "browser_cache",
            "--emergency",
            "--dry-run",
            "--json",
        ])
        .env("HOME", &home)
        .env("XDG_CACHE_HOME", &xdg_cache)
        .env("XDG_CONFIG_HOME", &xdg_config)
        .env("XDG_DATA_HOME", &xdg_data)
        .env("XDG_STATE_HOME", &xdg_state)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        dry.status.success(),
        "dry-run emergency failed: {}",
        String::from_utf8_lossy(&dry.stderr)
    );
    let dry_json: serde_json::Value = serde_json::from_slice(&dry.stdout).unwrap();
    assert_eq!(dry_json["emergency"], true);
    assert_eq!(dry_json["cleaned_files"], 3);
    assert_eq!(dry_json["reclaimed_bytes"], 6000);
    assert!(!dry_json["affected_apps"].as_array().unwrap().is_empty());
    assert!(hot_path.exists());
    assert!(cookies_path.exists());

    // 2. `--emergency` WITHOUT `--yes` in non-interactive mode MUST refuse with exit code 2!
    let refused = Command::new(bin)
        .args(["clean", "--apps", "browser_cache", "--emergency", "--json"])
        .env("HOME", &home)
        .env("XDG_CACHE_HOME", &xdg_cache)
        .env("XDG_CONFIG_HOME", &xdg_config)
        .env("XDG_DATA_HOME", &xdg_data)
        .env("XDG_STATE_HOME", &xdg_state)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(
        refused.status.code(),
        Some(greenc_cli::EXIT_PRECONDITION_BLOCKED),
        "non-interactive --emergency without --yes must exit 2: stdout={} stderr={}",
        String::from_utf8_lossy(&refused.stdout),
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(
        hot_path.exists(),
        "hot cache must remain untouched when unconfirmed"
    );
    assert!(
        cookies_path.exists(),
        "cookies must always remain untouched"
    );
}

#[cfg(unix)]
#[test]
fn cli_guard_run_retires_cold_offloaded_caches_and_keeps_hot() {
    use chrono::Utc;
    use greenc_cli::{execute_cli, EXIT_SUCCESS};
    use greenc_core::models::{
        RelocationHealthStatus, RelocationRecord, RelocationStatus, RelocationStrategyKind,
    };
    use greenc_core::task::TaskControl;
    use greenc_platform::traits::{NativeReparsePointApi, ReparsePointApi};
    use greenc_storage::db::GreenCDb;
    use std::fs::{self, File, FileTimes};
    use std::sync::Arc;
    use std::time::{Duration, SystemTime};
    use tempfile::tempdir;

    const DAY: u64 = 86_400;
    let tmp = tempdir().unwrap();
    let db_path = tmp.path().join("greenc.db");
    let db = GreenCDb::open(&db_path).unwrap();
    let reparse = NativeReparsePointApi;
    let now = SystemTime::now();

    let src_dir = tmp.path().join("src");
    fs::create_dir_all(&src_dir).unwrap();

    // Cold offloaded cache (45d)
    let cold_src = src_dir.join("ColdCache");
    let cold_tgt = tmp.path().join("disk2/GreenC/Relocated/cache_chrome_cache");
    fs::create_dir_all(&cold_tgt).unwrap();
    let cf = File::create(cold_tgt.join("a.bin")).unwrap();
    cf.set_len(8192).unwrap();
    let cold_ts = now - Duration::from_secs(45 * DAY);
    cf.set_times(FileTimes::new().set_modified(cold_ts).set_accessed(cold_ts))
        .unwrap();
    reparse.create_junction(&cold_src, &cold_tgt).unwrap();
    let cold_id = db
        .save_relocation(&RelocationRecord {
            id: None,
            app_id: "warm_cache_chrome_cache".to_string(),
            app_name: "Google Chrome Cache".to_string(),
            strategy: RelocationStrategyKind::Junction,
            source_path: cold_src.clone(),
            target_path: cold_tgt.clone(),
            size_bytes: 8192,
            status: RelocationStatus::Done,
            health_status: RelocationHealthStatus::Healthy,
            process_names: vec![],
            created_at: Utc::now(),
            detail: None,
        })
        .unwrap();

    // Hot offloaded cache (1d) — MUST stay untouched
    let hot_src = src_dir.join("HotCache");
    let hot_tgt = tmp.path().join("disk2/GreenC/Relocated/cache_edge_cache");
    fs::create_dir_all(&hot_tgt).unwrap();
    let hf = File::create(hot_tgt.join("b.bin")).unwrap();
    hf.set_len(4096).unwrap();
    let hot_ts = now - Duration::from_secs(DAY);
    hf.set_times(FileTimes::new().set_modified(hot_ts).set_accessed(hot_ts))
        .unwrap();
    reparse.create_junction(&hot_src, &hot_tgt).unwrap();
    let hot_id = db
        .save_relocation(&RelocationRecord {
            id: None,
            app_id: "warm_cache_edge_cache".to_string(),
            app_name: "Microsoft Edge Cache".to_string(),
            strategy: RelocationStrategyKind::Junction,
            source_path: hot_src.clone(),
            target_path: hot_tgt.clone(),
            size_bytes: 4096,
            status: RelocationStatus::Done,
            health_status: RelocationHealthStatus::Healthy,
            process_names: vec![],
            created_at: Utc::now(),
            detail: None,
        })
        .unwrap();

    let ctrl = Arc::new(TaskControl::new());

    // 1. Dry-run reports 1 cold retirement without changing disk/DB
    let dry_cli = Cli::try_parse_from(["greenc", "guard", "run", "--dry-run", "--json"]).unwrap();
    let dry_out = execute_cli(dry_cli, &db_path, &ctrl);
    assert_eq!(dry_out.exit_code, EXIT_SUCCESS);
    let dry_json: serde_json::Value = serde_json::from_str(&dry_out.stdout).unwrap();
    assert_eq!(dry_json["retired_cold_count"], 1);
    assert_eq!(dry_json["retired_cold_bytes"], 8192);
    assert!(cold_tgt.exists());

    // 2. Real guard run retires Cold, keeps Hot
    let run_cli = Cli::try_parse_from(["greenc", "guard", "run", "--json"]).unwrap();
    let run_out = execute_cli(run_cli, &db_path, &ctrl);
    assert_eq!(run_out.exit_code, EXIT_SUCCESS);
    let run_json: serde_json::Value = serde_json::from_str(&run_out.stdout).unwrap();
    assert_eq!(run_json["retired_cold_count"], 1);
    assert_eq!(run_json["retired_cold_bytes"], 8192);
    assert!(!cold_tgt.exists());
    assert!(fs::symlink_metadata(&cold_src).is_err());
    assert!(hot_tgt.exists());
    assert!(reparse.is_reparse_point(&hot_src));

    let all = db.list_relocations(None).unwrap();
    assert_eq!(
        all.iter().find(|r| r.id == Some(cold_id)).unwrap().status,
        RelocationStatus::Retired
    );
    assert_eq!(
        all.iter().find(|r| r.id == Some(hot_id)).unwrap().status,
        RelocationStatus::Done
    );
}
