//! T5 tests: Cross-platform target volume qualification (Unix/macOS + Windows parity),
//! `MoveOptions.target_root`, same-volume `st_dev` rejection, 512 MiB reserve, and real
//! Linux symlink move + 1-click Undo.
#![cfg_attr(not(unix), allow(unused_imports, dead_code, unused_variables))]

use greenc_core::models::{DriveInfo, RelocationStatus, RelocationStrategyKind};
use greenc_core::task::TaskControl;
use greenc_platform::traits::{
    MockProcessServiceProbe, MockShellFolderApi, MockVolumeApi, NativeReparsePointApi,
    NativeWin32VolumeApi, ReparsePointApi,
};
use greenc_relocate::candidate::{
    CandidateQualificationEngine, RelocationCandidate, FREE_SPACE_RESERVE_BYTES,
};
use greenc_relocate::mover::{MoveOptions, TransactionalMover};
use greenc_relocate::warm_cache::{
    is_relocated_warm_cache_target_path, warm_cache_target_path_for_root,
};
use greenc_storage::db::GreenCDb;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

const GIB: u64 = 1024 * 1024 * 1024;

fn make_drive(root: &str, fs: &str, total: u64, free: u64, is_system: bool) -> DriveInfo {
    DriveInfo {
        root: PathBuf::from(root),
        drive_letter: if root == "/" { '/' } else { 'D' },
        label: "Data".to_string(),
        filesystem: fs.to_string(),
        total_bytes: total,
        free_bytes: free,
        is_system,
        is_eligible: true,
        ineligible_reason: None,
    }
}

#[test]
fn unix_eligible_filesystems_are_accepted() {
    for fs_name in [
        "ext4", "ext3", "btrfs", "xfs", "zfs", "apfs", "hfs+", "EXT4", "APFS", "HFS+",
    ] {
        let root = Path::new("/mnt/data");
        let vol = MockVolumeApi::new(vec![
            make_drive("/", "ext4", 100 * GIB, 20 * GIB, true),
            make_drive("/mnt/data", fs_name, 200 * GIB, 100 * GIB, false),
        ]);
        let res = CandidateQualificationEngine::check_target_volume_eligible_path(root, &vol);
        assert!(
            res.is_ok(),
            "expected Unix fs '{fs_name}' on fixed writable mount to be eligible, got: {res:?}"
        );
    }
}

#[test]
fn unix_disallowed_filesystems_are_rejected() {
    for fs_name in [
        "vfat",
        "exfat",
        "fat32",
        "FAT32",
        "tmpfs",
        "nfs",
        "nfs4",
        "cifs",
        "smb",
        "smbfs",
        "overlay",
        "fuse",
        "fuseblk",
        "fuse.sshfs",
        "fuse.encfs",
        "msdos",
    ] {
        let root = Path::new("/mnt/bad");
        let vol = MockVolumeApi::new(vec![make_drive(
            "/mnt/bad",
            fs_name,
            200 * GIB,
            100 * GIB,
            false,
        )]);
        let res = CandidateQualificationEngine::check_target_volume_eligible_path(root, &vol);
        assert!(
            res.is_err(),
            "expected Unix fs '{fs_name}' to be rejected for relocation"
        );
    }
}

#[test]
fn unix_removable_remote_ramdisk_and_readonly_mounts_are_rejected() {
    for (drive_type, label) in [(2u32, "removable"), (4u32, "remote"), (6u32, "ramdisk")] {
        let root = Path::new("/mnt/external");
        let vol = MockVolumeApi::new(vec![make_drive(
            "/mnt/external",
            "ext4",
            200 * GIB,
            100 * GIB,
            false,
        )]);
        vol.set_drive_type(root, drive_type);
        let res = CandidateQualificationEngine::check_target_volume_eligible_path(root, &vol);
        assert!(
            res.is_err(),
            "expected {label} mount (drive_type={drive_type}) to be rejected"
        );
    }

    let ro_root = Path::new("/mnt/readonly");
    let vol = MockVolumeApi::new(vec![make_drive(
        "/mnt/readonly",
        "ext4",
        200 * GIB,
        100 * GIB,
        false,
    )]);
    vol.set_readonly(ro_root, true);
    assert!(
        CandidateQualificationEngine::check_target_volume_eligible_path(ro_root, &vol).is_err(),
        "read-only mount must be rejected"
    );
}

#[test]
fn same_volume_rejected_by_mock_and_real_unix_st_dev() {
    let vol = MockVolumeApi::new(vec![
        make_drive("/", "ext4", 100 * GIB, 20 * GIB, true),
        make_drive("/mnt/data", "ext4", 200 * GIB, 100 * GIB, false),
    ]);

    // Source on `/` and target on `/` -> same volume -> rejected.
    assert!(
        CandidateQualificationEngine::check_target_volume_eligible_for_source(
            Path::new("/home/user/.cache/google-chrome/Default/Cache"),
            Path::new("/"),
            &vol,
        )
        .is_err()
    );

    // Source on `/mnt/data/...` and target on `/mnt/data` -> same volume -> rejected.
    assert!(
        CandidateQualificationEngine::check_target_volume_eligible_for_source(
            Path::new("/mnt/data/some/cache"),
            Path::new("/mnt/data"),
            &vol,
        )
        .is_err()
    );

    // Source on `/` and target on `/mnt/data` -> different volumes -> accepted.
    assert!(
        CandidateQualificationEngine::check_target_volume_eligible_for_source(
            Path::new("/home/user/.cache/google-chrome/Default/Cache"),
            Path::new("/mnt/data"),
            &vol,
        )
        .is_ok()
    );

    // Real POSIX st_dev test on Linux: two subdirectories in the same tempdir share st_dev.
    #[cfg(unix)]
    {
        let tmp = TempDir::new().unwrap();
        let src = tmp.path().join("src_cache");
        let dst = tmp.path().join("dst_mount");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(&dst).unwrap();
        let native = NativeWin32VolumeApi;
        assert!(
            CandidateQualificationEngine::check_target_volume_eligible_for_source(
                &src, &dst, &native
            )
            .is_err(),
            "two directories on the same real Unix device (same st_dev) must be rejected"
        );
    }
}

#[test]
fn windows_ntfs_fixed_rule_remains_unchanged_for_path_check() {
    let vol = MockVolumeApi::new(vec![
        make_drive("C:\\", "NTFS", 100 * GIB, 20 * GIB, true),
        make_drive("D:\\", "NTFS", 500 * GIB, 200 * GIB, false),
        make_drive("E:\\", "exFAT", 500 * GIB, 200 * GIB, false),
        make_drive("F:\\", "NTFS", 500 * GIB, 200 * GIB, false),
    ]);
    vol.set_drive_type(Path::new("F:\\"), 2); // DRIVE_REMOVABLE

    assert!(
        CandidateQualificationEngine::check_target_volume_eligible_path(Path::new("D:\\"), &vol)
            .is_ok()
    );
    assert!(
        CandidateQualificationEngine::check_target_volume_eligible_path(Path::new("E:\\"), &vol)
            .is_err(),
        "Windows exFAT must remain rejected"
    );
    assert!(
        CandidateQualificationEngine::check_target_volume_eligible_path(Path::new("F:\\"), &vol)
            .is_err(),
        "Windows removable NTFS must remain rejected"
    );
    assert!(
        CandidateQualificationEngine::check_target_volume_eligible_for_source(
            Path::new("C:\\Users\\a\\AppData\\Local\\cache"),
            Path::new("C:\\"),
            &vol,
        )
        .is_err(),
        "Windows same-drive relocation must be rejected"
    );
}

#[test]
fn free_space_reserve_path_enforces_512_mib_reserve() {
    let required = 100 * 1024 * 1024; // 100 MiB
    let exact = required + FREE_SPACE_RESERVE_BYTES;
    let vol_ok = MockVolumeApi::new(vec![make_drive(
        "/mnt/data",
        "ext4",
        10 * GIB,
        exact,
        false,
    )]);
    assert!(CandidateQualificationEngine::check_free_space_reserve_path(
        Path::new("/mnt/data"),
        required,
        &vol_ok,
    )
    .is_ok());

    let vol_short = MockVolumeApi::new(vec![make_drive(
        "/mnt/data",
        "ext4",
        10 * GIB,
        exact - 1,
        false,
    )]);
    assert!(CandidateQualificationEngine::check_free_space_reserve_path(
        Path::new("/mnt/data"),
        required,
        &vol_short,
    )
    .is_err());
}

#[test]
fn warm_cache_target_path_for_root_formats_unix_and_windows_and_matches_guard() {
    let unix_target = warm_cache_target_path_for_root(Path::new("/mnt/data"), "chrome_cache");
    assert_eq!(
        unix_target,
        PathBuf::from("/mnt/data/GreenC/Relocated/cache_chrome_cache")
    );
    assert!(is_relocated_warm_cache_target_path(&unix_target));

    let win_target = warm_cache_target_path_for_root(Path::new("D:\\"), "chrome_cache");
    assert_eq!(
        win_target,
        PathBuf::from("D:\\GreenC\\Relocated\\cache_chrome_cache")
    );
    assert!(is_relocated_warm_cache_target_path(&win_target));
}

#[cfg(unix)]
#[test]
fn real_unix_symlink_relocate_and_one_click_undo_roundtrip() {
    let src_mount = TempDir::new().unwrap();
    let dst_mount = TempDir::new().unwrap();
    let db_dir = TempDir::new().unwrap();

    let source_dir = src_mount.path().join("home/.cache/demo_cache");
    fs::create_dir_all(source_dir.join("sub")).unwrap();
    fs::write(source_dir.join("a.bin"), b"alpha-payload").unwrap();
    fs::write(source_dir.join("sub/b.bin"), b"beta-payload").unwrap();

    let target_dir = warm_cache_target_path_for_root(dst_mount.path(), "demo_cache");

    let vol_api = MockVolumeApi::new(vec![
        DriveInfo {
            root: src_mount.path().to_path_buf(),
            drive_letter: '/',
            label: "Root".to_string(),
            filesystem: "ext4".to_string(),
            total_bytes: 100 * GIB,
            free_bytes: 20 * GIB,
            is_system: true,
            is_eligible: true,
            ineligible_reason: None,
        },
        DriveInfo {
            root: dst_mount.path().to_path_buf(),
            drive_letter: 'D',
            label: "Data".to_string(),
            filesystem: "ext4".to_string(),
            total_bytes: 500 * GIB,
            free_bytes: 200 * GIB,
            is_system: false,
            is_eligible: true,
            ineligible_reason: None,
        },
    ]);

    let db = GreenCDb::open(db_dir.path().join("greenc.db")).unwrap();
    let reparse = NativeReparsePointApi;
    let proc_probe = MockProcessServiceProbe::new();
    let shell_api = MockShellFolderApi::new();
    let ctrl = TaskControl::new();

    let candidate = RelocationCandidate {
        id: "warm_cache_demo_cache".to_string(),
        name: "Demo Cache".to_string(),
        strategy: RelocationStrategyKind::Junction,
        source_path: source_dir.clone(),
        default_target_path: target_dir.clone(),
        size_bytes: 25,
        file_count: 2,
        is_locked: false,
        locked_processes: vec![],
        how_description: "Symlink offload".to_string(),
        is_advanced: false,
        is_eligible: true,
        ineligible_reason: None,
    };

    let moved = TransactionalMover::relocate_junction(
        &candidate,
        MoveOptions {
            target_drive: 'D',
            target_root: Some(dst_mount.path().to_path_buf()),
            custom_target_path: None,
        },
        &db,
        &vol_api,
        &reparse,
        &proc_probe,
        &shell_api,
        &ctrl,
        |_, _| {},
    )
    .expect("Unix symlink relocation should succeed");

    assert_eq!(moved.status, RelocationStatus::Done);
    assert!(reparse.is_reparse_point(&source_dir));
    assert_eq!(
        reparse.get_junction_target(&source_dir).unwrap(),
        target_dir
    );
    assert_eq!(
        fs::read(target_dir.join("a.bin")).unwrap(),
        b"alpha-payload"
    );
    assert_eq!(
        fs::read(source_dir.join("sub/b.bin")).unwrap(),
        b"beta-payload"
    );

    let undone = TransactionalMover::undo_relocation(
        moved.id.unwrap(),
        &db,
        &vol_api,
        &reparse,
        &shell_api,
        &proc_probe,
        &ctrl,
    )
    .expect("1-click Undo should restore original Unix directory");

    assert_eq!(undone.status, RelocationStatus::Undone);
    assert!(!reparse.is_reparse_point(&source_dir));
    assert!(source_dir.is_dir());
    assert_eq!(
        fs::read(source_dir.join("a.bin")).unwrap(),
        b"alpha-payload"
    );
    assert_eq!(
        fs::read(source_dir.join("sub/b.bin")).unwrap(),
        b"beta-payload"
    );
    assert!(!target_dir.exists());
}
