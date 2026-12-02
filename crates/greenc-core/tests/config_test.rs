use greenc_core::config::*;
use std::path::Path;

#[test]
fn test_default_patterns_matching() {
    // Should match protected patterns
    assert!(is_protected_filename("app.exe", None));
    assert!(is_protected_filename("kernel.sys", None));
    assert!(is_protected_filename("library.dll", None));
    assert!(is_protected_filename("greenc.db", None));
    assert!(is_protected_filename("greenc.db-wal", None));
    assert!(is_protected_filename("greenc.db-shm", None));
    assert!(is_protected_filename("greenc.sqlite", None));
    assert!(is_protected_filename("greenc.sqlite3", None));
    assert!(is_protected_filename("settings.json", None));
    assert!(is_protected_filename("config.toml", None));
    assert!(is_protected_filename("config.yaml", None));
    assert!(is_protected_filename("config.yml", None));
    assert!(is_protected_filename("config.ini", None));
    assert!(is_protected_filename("config.cfg", None));
    assert!(is_protected_filename("app.config", None));
    assert!(is_protected_filename("db.mdf", None));
    assert!(is_protected_filename("db.ldf", None));
    assert!(is_protected_filename("cache.rescache", None));
    assert!(is_protected_filename("lockfile", None));
    assert!(is_protected_filename("CURRENT", None));
    assert!(is_protected_filename("MANIFEST-0001", None));

    // Custom pattern
    let custom = vec!["*.custom".to_string()];
    assert!(is_protected_filename("test.custom", Some(&custom)));

    // Non-protected candidates
    assert!(!is_protected_filename("app.log", None));
    assert!(!is_protected_filename("photo.png", None));
    assert!(!is_protected_filename("document.docx", None));
    assert!(!is_protected_filename("temp_data.tmp", None));
}

#[test]
fn test_retention_bounds_and_paths() {
    assert_eq!(MIN_RETENTION_DAYS, 1);
    assert_eq!(MAX_RETENTION_DAYS, 90);
    assert_eq!(DEFAULT_RETENTION_DAYS, 7);

    assert_eq!(MIN_VAULT_RESERVE_BYTES, 512 * 1024 * 1024);

    #[cfg(windows)]
    {
        let drive = Path::new("D:\\");
        let root = data_root_for(drive);
        assert_eq!(root, Path::new("D:\\GreenC"));
    }
    #[cfg(unix)]
    {
        let drive = Path::new("/Volumes/Data");
        let root = data_root_for(drive);
        assert_eq!(root, Path::new("/Volumes/Data/GreenC"));
    }

    let app_dir = app_home();
    assert!(app_dir
        .to_string_lossy()
        .to_ascii_lowercase()
        .contains("greenc"));

    let db_path = default_db_path();
    assert!(db_path.to_string_lossy().ends_with("greenc.db"));
}

#[test]
fn test_store_appdata_and_windowsapps_guards() {
    assert!(is_windows_appdata_app_dir(Path::new(
        r"C:\Users\Alice\AppData\Roaming\Telegram Desktop"
    )));
    assert!(is_windows_appdata_app_dir(Path::new(
        r"C:\Users\Alice\AppData\Local\GreenC\Vault"
    )));
    assert!(!is_windows_appdata_app_dir(Path::new(
        r"C:\Users\Alice\AppData\Local\Temp\test_sandbox"
    )));
    assert!(!is_windows_appdata_app_dir(Path::new(r"D:\GreenC\Vault")));
    assert!(!is_windows_appdata_app_dir(Path::new(
        r"C:\Users\Alice\.cargo\registry\cache"
    )));

    assert!(is_windows_apps_or_packages_path(Path::new(
        r"C:\Program Files\WindowsApps\Publisher.GreenC_2.1.2.0_x64__abc"
    )));
    assert!(is_windows_apps_or_packages_path(Path::new(
        r"C:\Users\Alice\AppData\Local\Microsoft\WindowsApps\python.exe"
    )));
    assert!(is_windows_apps_or_packages_path(Path::new(
        r"C:\Users\Alice\AppData\Local\Packages\Publisher.GreenC_abc\LocalCache"
    )));
    assert!(is_windows_apps_or_packages_path(Path::new(
        r"D:\WindowsApps\SomeStoreGame"
    )));
    assert!(!is_windows_apps_or_packages_path(Path::new(
        r"D:\GreenC\Apps\Telegram"
    )));

    let home = app_home().to_string_lossy().to_ascii_lowercase();
    if cfg!(feature = "store") {
        assert!(home.contains("greenc-store"));
    } else {
        assert!(!home.contains("greenc-store"));
    }
}

#[test]
fn test_browser_cookie_and_profile_filenames_are_protected() {
    let protected_names = [
        "Cookies",
        "Cookies-journal",
        "Extension Cookies",
        "Safe Browsing Cookies",
        "cookies.sqlite",
        "cookies.sqlite-wal",
        "Cookies.binarycookies",
        "Login Data",
        "Login Data-journal",
        "Login Data For Account",
        "Web Data",
        "Account Web Data",
        "Local State",
        "Preferences",
        "Secure Preferences",
        "History",
        "History-journal",
        "Bookmarks",
        "Bookmarks.bak",
        "Network Persistent State",
        "Trust Tokens",
        "TransportSecurity",
        "DIPS",
        "SharedStorage",
        "OriginBoundCerts",
        "QuotaManager",
        "Current Session",
        "Last Session",
        "Current Tabs",
        "Last Tabs",
        "Session_13370000000000000",
        "Tabs_13370000000000000",
        "sessionstore.jsonlz4",
        "recovery.jsonlz4",
        "key4.db",
        "cert9.db",
        "logins.json",
        "places.sqlite",
        "prefs.js",
        "profiles.ini",
        "First Run",
    ];
    for name in protected_names {
        assert!(
            is_protected_filename(name, None),
            "expected browser file '{name}' to be protected"
        );
    }

    // Must not false-positive on normal cache/temp/crate files
    for safe_name in [
        "f_000001",
        "data_1",
        "session_cache.bin",
        "cookie-0.18.2.crate",
        "app.log",
        "temp_data.tmp",
    ] {
        assert!(
            !is_protected_filename(safe_name, None),
            "expected '{safe_name}' NOT to be protected"
        );
    }
}

#[test]
fn test_protected_browser_user_data_paths_block_profiles_and_allow_cache() {
    let must_protect = [
        // Windows Chrome (Default + multi-profile + User Data root + encryption key)
        r"C:\Users\Alice\AppData\Local\Google\Chrome",
        r"C:\Users\Alice\AppData\Local\Google\Chrome\User Data",
        r"C:\Users\Alice\AppData\Local\Google\Chrome\User Data\Local State",
        r"C:\Users\Alice\AppData\Local\Google\Chrome\User Data\Default",
        r"C:\Users\Alice\AppData\Local\Google\Chrome\User Data\Default\Network\Cookies",
        r"C:\Users\Alice\AppData\Local\Google\Chrome\User Data\Default\Cookies",
        r"C:\Users\Alice\AppData\Local\Google\Chrome\User Data\Default\Login Data",
        r"C:\Users\Alice\AppData\Local\Google\Chrome\User Data\Default\Preferences",
        r"C:\Users\Alice\AppData\Local\Google\Chrome\User Data\Default\Local Storage\leveldb\000003.ldb",
        r"C:\Users\Alice\AppData\Local\Google\Chrome\User Data\Default\IndexedDB\https_mail.google.com_0.indexeddb.leveldb\000001.ldb",
        r"C:\Users\Alice\AppData\Local\Google\Chrome\User Data\Default\Sessions\Session_13370001",
        r"C:\Users\Alice\AppData\Local\Google\Chrome\User Data\Profile 1\Network\Cookies",
        r"C:\Users\Alice\AppData\Local\Google\Chrome\User Data\Profile 2\Extensions\abc\bg.js",
        r"C:\Users\Alice\AppData\Local\Google\Chrome\User Data\Default\Cache\Cookies",
        // Edge, Brave, CocCoc, Opera, Vivaldi, Firefox on Windows
        r"C:\Users\Alice\AppData\Local\Microsoft\Edge\User Data\Default\Network\Cookies",
        r"C:\Users\Alice\AppData\Local\BraveSoftware\Brave-Browser\User Data\Default\Preferences",
        r"C:\Users\Alice\AppData\Local\CocCoc\Browser\User Data\Default\Login Data",
        r"C:\Users\Alice\AppData\Roaming\Opera Software\Opera Stable\Network\Cookies",
        r"C:\Users\Alice\AppData\Local\Vivaldi\User Data\Default\Web Data",
        r"C:\Users\Alice\AppData\Roaming\Mozilla\Firefox\Profiles\abcd.default-release\cookies.sqlite",
        r"C:\Users\Alice\AppData\Roaming\Mozilla\Firefox\Profiles\abcd.default-release\storage\default\https+++mail.google.com\idb\data.bin",
        // Custom Chrome --user-data-dir
        r"D:\ChromeProfiles\Work\User Data\Default\Network\Cookies",
        r"D:\ChromeProfiles\Work\User Data\Default\Local Storage\leveldb\000005.ldb",
        // Linux Chrome / Chromium / Brave / Firefox
        "/home/alice/.config/google-chrome",
        "/home/alice/.config/google-chrome/Local State",
        "/home/alice/.config/google-chrome/Default/Cookies",
        "/home/alice/.config/google-chrome/Default/Local Storage/leveldb/000003.ldb",
        "/home/alice/.config/chromium/Default/Login Data",
        "/home/alice/snap/chromium/common/chromium/Default/Cookies",
        "/home/alice/.config/BraveSoftware/Brave-Browser/Default/Preferences",
        "/home/alice/.mozilla/firefox/abcd.default-release/cookies.sqlite",
        "/home/alice/.mozilla/firefox/abcd.default-release/sessionstore-backups/recovery.jsonlz4",
        // macOS Chrome / Firefox / Safari
        "/Users/alice/Library/Application Support/Google/Chrome",
        "/Users/alice/Library/Application Support/Google/Chrome/Default/Cookies",
        "/Users/alice/Library/Application Support/Google/Chrome/Local State",
        "/Users/alice/Library/Application Support/Firefox/Profiles/abcd.default/logins.json",
        "/Users/alice/Library/Safari/Bookmarks.plist",
        "/Users/alice/Library/Cookies/Cookies.binarycookies",
    ];

    for p in must_protect {
        assert!(
            is_protected_browser_user_data_path(Path::new(p)),
            "expected browser user-data path '{p}' to be PROTECTED"
        );
    }

    let must_allow = [
        // Regenerable browser caches (Windows / Linux / macOS)
        r"C:\Users\Alice\AppData\Local\Google\Chrome\User Data\Default\Cache",
        r"C:\Users\Alice\AppData\Local\Google\Chrome\User Data\Default\Cache\Cache_Data\f_000001",
        r"C:\Users\Alice\AppData\Local\Google\Chrome\User Data\Default\Code Cache\js\abc123",
        r"C:\Users\Alice\AppData\Local\Google\Chrome\User Data\Default\GPUCache\data_0",
        r"C:\Users\Alice\AppData\Local\Google\Chrome\User Data\GrShaderCache\data_1",
        r"C:\Users\Alice\AppData\Local\Microsoft\Edge\User Data\Default\Cache\f_0001",
        r"C:\Users\Alice\AppData\Local\BraveSoftware\Brave-Browser\User Data\Default\Cache\data_2",
        r"C:\Users\Alice\AppData\Local\CocCoc\Browser\User Data\Default\Cache\data_3",
        r"C:\Users\Alice\AppData\Local\Mozilla\Firefox\Profiles\abcd.default\cache2\entries\A1B2",
        "/home/alice/.cache/google-chrome/Default/Cache/f_000001",
        "/home/alice/.cache/google-chrome/Default/Code Cache/js/0123",
        "/home/alice/.cache/chromium/Default/Cache/data_1",
        "/home/alice/.cache/mozilla/firefox/abcd.default/cache2/entries/1234",
        "/Users/alice/Library/Caches/Google/Chrome/Default/Cache/f_000001",
        "/Users/alice/Library/Caches/Firefox/Profiles/abcd.default/cache2/entries/1234",
        // Unrelated app caches / temp / dev caches
        r"C:\Users\Alice\AppData\Local\Temp\foo.tmp",
        r"C:\Users\Alice\AppData\Roaming\Telegram Desktop\tdata\user_data\cache\a.bin",
        "/home/alice/.cargo/registry/cache/index.crates.io/cookie-0.18.2.crate",
        "/tmp/demo/MockAppCache/session_cache.bin",
    ];

    for p in must_allow {
        assert!(
            !is_protected_browser_user_data_path(Path::new(p)),
            "expected regenerable cache/non-browser path '{p}' to be ALLOWED"
        );
    }
}
