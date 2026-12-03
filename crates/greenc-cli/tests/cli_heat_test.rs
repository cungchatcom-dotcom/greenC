//! CLI contract tests for Phase 1 heat gating (`--include-warm` and `analyze --json` `cache_heat`).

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
fn cli_relocate_warm_caches_exits_cleanly_on_non_windows() {
    use greenc_cli::{execute_cli, EXIT_PRECONDITION_BLOCKED};
    use greenc_core::task::TaskControl;
    use std::sync::Arc;
    use tempfile::tempdir;

    let tmp = tempdir().unwrap();
    let db_path = tmp.path().join("greenc.db");
    let ctrl = Arc::new(TaskControl::new());

    let cli = Cli::try_parse_from([
        "greenc",
        "relocate",
        "warm-caches",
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
        err_msg.contains("Windows only in this version"),
        "expected clear non-Windows message, got: {err_msg}"
    );
}
