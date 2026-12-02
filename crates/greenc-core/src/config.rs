use std::path::{Path, PathBuf};

// Application Branding & Metadata
pub const APP_NAME: &str = "GreenC";
pub const APP_ID: &str = "GreenC";
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const AUTHOR: &str = "Cùng Chat";
pub const WEBSITE_URL: &str = "https://cungchat.com";
pub const WEBSITE_LABEL: &str = "cungchat.com";

/// True when compiled with the `store` feature (Microsoft Store / MSIX edition).
pub const IS_STORE_BUILD: bool = cfg!(feature = "store");
/// TaskId declared in `packaging/msix/AppxManifest.xml.in` (`desktop:StartupTask`).
pub const STORE_STARTUP_TASK_ID: &str = "GreenCStartupTask";
/// Microsoft Store Downloads & Updates URI used by Store builds instead of GitHub Releases.
pub const MICROSOFT_STORE_UPDATES_URL: &str = "ms-windows-store://downloadsandupdates";

// Folder Names
pub const DATA_FOLDER_NAME: &str = "GreenC";
/// Separate AppData folder name for the Microsoft Store (MSIX) edition so it never collides with
/// or mutates an existing unpackaged EXE install's `%LOCALAPPDATA%\GreenC` data on Windows 10 1903+.
pub const STORE_DATA_FOLDER_NAME: &str = "GreenC-Store";
pub const LEGACY_DATA_FOLDER_NAME: &str = "Green C";
pub const SINGLE_INSTANCE_MUTEX_NAME: &str = "GreenCAppMutex";

/// Exists while GreenC is changing files; the installer refuses to close the app meanwhile.
pub const BUSY_MUTEX_NAME: &str = "GreenCBusyMutex";

// Retention & Watermark Bounds
pub const DEFAULT_WATERMARK_RATIO: f64 = 0.85;
pub const DEFAULT_RETENTION_DAYS: u32 = 7;
pub const MIN_RETENTION_DAYS: u32 = 1;
pub const MAX_RETENTION_DAYS: u32 = 90;
pub const DEFAULT_MIN_FILE_AGE_SECONDS: u64 = 60;

// Disk Safety Reserve Thresholds (Strict Constitution Invariants)
/// Minimum 512 MiB free space strictly preserved on target/vault drives.
pub const MIN_VAULT_RESERVE_BYTES: u64 = 512 * 1024 * 1024; // 512 MiB
/// Recommended minimum free space for secondary data drives (10 GiB).
pub const MIN_RECOMMEND_FREE_BYTES: u64 = 10 * 1024 * 1024 * 1024; // 10 GiB
/// Minimum size of candidates to propose for relocation (200 MiB).
pub const RELOCATION_MIN_CANDIDATE_BYTES: u64 = 200 * 1024 * 1024; // 200 MiB
/// Low disk shield emergency threshold defaults (GiB).
pub const DEFAULT_LOW_DISK_SHIELD_GB: u32 = 10;
pub const MIN_LOW_DISK_SHIELD_GB: u32 = 2;
pub const MAX_LOW_DISK_SHIELD_GB: u32 = 100;

/// Temporary transition suffix for atomic crash-recoverable directory operations.
pub const MOVING_SUFFIX: &str = ".greenc-moving";

/// Default protected patterns that must NEVER be cleaned or modified.
pub const DEFAULT_PROTECTED_PATTERNS: &[&str] = &[
    "*.exe",
    "*.dll",
    "*.sys",
    "*.dylib",
    "*.so",
    "*.plist",
    "*.framework",
    "*.ini",
    "*.cfg",
    "*.config",
    "*.json",
    "*.yaml",
    "*.yml",
    "*.toml",
    "*.db",
    "*.db-wal",
    "*.db-shm",
    "*.sqlite",
    "*.sqlite3",
    "*.mdf",
    "*.ldf",
    "*.rescache",
    "*.lock",
    "*.lck",
    "lockfile",
    "CACHEDIR.TAG",
    "gc.properties",
    "file-access.bin",
    "CURRENT",
    "MANIFEST-*",
];

/// Browser cookie, credential, session, and profile state filenames that must NEVER be treated
/// as disposable junk, even if found inside or adjacent to a cache folder.
pub const BROWSER_PROTECTED_FILE_PATTERNS: &[&str] = &[
    "cookies",
    "cookies-*",
    "extension cookies",
    "extension cookies-*",
    "safe browsing cookies",
    "safe browsing cookies-*",
    "cookies.sqlite*",
    "*.binarycookies",
    "login data",
    "login data-*",
    "login data for account",
    "login data for account-*",
    "web data",
    "web data-*",
    "account web data",
    "account web data-*",
    "local state",
    "local state.bak",
    "preferences",
    "secure preferences",
    "first run",
    "history",
    "history-*",
    "bookmarks",
    "bookmarks.bak",
    "favicons",
    "favicons-*",
    "top sites",
    "top sites-*",
    "shortcuts",
    "shortcuts-*",
    "visited links",
    "network persistent state",
    "network persistent state-*",
    "trust tokens",
    "trust tokens-*",
    "transportsecurity",
    "dips",
    "dips-*",
    "sharedstorage",
    "sharedstorage-*",
    "originboundcerts",
    "originboundcerts-*",
    "quotamanager",
    "quotamanager-*",
    "affiliation database",
    "affiliation database-*",
    "current session",
    "current tabs",
    "last session",
    "last tabs",
    "sessionstore*",
    "recovery.jsonlz4",
    "recovery.baklz4",
    "previous.jsonlz4",
    "places.sqlite*",
    "permissions.sqlite*",
    "formhistory.sqlite*",
    "webappsstore.sqlite*",
    "favicons.sqlite*",
    "prefs.js",
    "user.js",
    "profiles.ini",
    "installs.ini",
    "logins.json",
    "logins-backup.json",
    "key4.db",
    "key3.db",
    "cert9.db",
    "cert8.db",
];

/// Returns `true` for Chromium numbered session/tab restore files (`Session_<digits>`, `Tabs_<digits>`),
/// without matching unrelated files like `session_cache.bin`.
fn is_chromium_numbered_session_file(lower_name: &str) -> bool {
    for prefix in ["session_", "tabs_"] {
        if let Some(rest) = lower_name.strip_prefix(prefix) {
            if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
                return true;
            }
        }
    }
    false
}

/// Returns `true` if `filename` is a protected browser cookie, credential, session, or profile file.
pub fn is_protected_browser_filename(filename: &str) -> bool {
    let lower_name = filename.trim().to_ascii_lowercase();
    if lower_name.is_empty() {
        return false;
    }
    if is_chromium_numbered_session_file(&lower_name) {
        return true;
    }
    BROWSER_PROTECTED_FILE_PATTERNS
        .iter()
        .any(|pat| matches_glob(&lower_name, pat))
}

fn is_under_os_cache_dir(segs: &[&str]) -> bool {
    if segs.contains(&".cache") {
        return true;
    }
    segs.windows(2)
        .any(|w| w[0] == "library" && w[1] == "caches")
}

fn find_chromium_user_data_root(segs: &[&str]) -> Option<usize> {
    let under_os_cache = is_under_os_cache_dir(segs);
    if !under_os_cache {
        for i in 0..segs.len().saturating_sub(1) {
            let a = segs[i];
            let b = segs[i + 1];
            let is_pair = matches!(
                (a, b),
                (
                    "google",
                    "chrome" | "chrome beta" | "chrome dev" | "chrome sxs" | "chrome canary"
                ) | ("microsoft", "edge" | "edge beta" | "edge dev" | "edge sxs")
                    | (
                        "bravesoftware",
                        "brave-browser" | "brave-browser-beta" | "brave-browser-nightly"
                    )
                    | ("coccoc", "browser")
                    | ("yandex", "yandexbrowser")
                    | (
                        "application support",
                        "microsoft edge"
                            | "chromium"
                            | "coccoc"
                            | "vivaldi"
                            | "com.operasoftware.opera"
                            | "arc"
                    )
                    | (
                        ".config",
                        "google-chrome"
                            | "google-chrome-beta"
                            | "google-chrome-unstable"
                            | "chromium"
                            | "microsoft-edge"
                            | "opera"
                            | "vivaldi"
                    )
                    | ("config", "google-chrome" | "chromium")
                    | ("common", "chromium")
            ) || (a == "opera software" && b.starts_with("opera"));

            if is_pair {
                return Some(i + 1);
            }
        }
    }

    // Generic Chromium `User Data` folder (covers Vivaldi/Chromium/Arc/Thorium on Windows
    // and any custom `--user-data-dir=.../User Data` profile directory).
    segs.iter().position(|&s| s == "user data")
}

fn is_chromium_allowlisted_cache_tail(tail: &[&str]) -> bool {
    const FORBIDDEN_PROFILE_DIRS: &[&str] = &[
        "network",
        "local storage",
        "session storage",
        "indexeddb",
        "sessions",
        "sync data",
        "extensions",
        "extension state",
        "local extension settings",
        "sync extension settings",
        "managed extension settings",
        "gcm store",
        "webstorage",
        "pepper data",
        "autofillstrikedatabase",
    ];
    const ALLOWLISTED_CACHE_DIRS: &[&str] = &[
        "cache",
        "code cache",
        "gpucache",
        "grshadercache",
        "graphitedawncache",
        "shadercache",
        "dawncache",
        "dawnwebgpucache",
        "dawngraphitecache",
        "media cache",
    ];

    for (idx, &seg) in tail.iter().enumerate() {
        if FORBIDDEN_PROFILE_DIRS.contains(&seg) {
            return false;
        }
        if ALLOWLISTED_CACHE_DIRS.contains(&seg) {
            return true;
        }
        if seg == "service worker" {
            if let Some(&next) = tail.get(idx + 1) {
                if matches!(next, "cachestorage" | "scriptcache") {
                    return true;
                }
            }
            return false;
        }
    }
    false
}

fn is_protected_gecko_path(segs: &[&str]) -> bool {
    if is_under_os_cache_dir(segs) {
        return false;
    }
    let root_idx = (0..segs.len().saturating_sub(1)).find_map(|i| {
        let matched = matches!(
            (segs[i], segs[i + 1]),
            ("mozilla", "firefox")
                | (".mozilla", "firefox")
                | ("application support", "firefox")
                | ("zen" | "waterfox" | "librewolf" | "floorp", "profiles")
        );
        matched.then_some(i + 1)
    });
    let Some(idx) = root_idx else {
        return false;
    };
    let tail = &segs[idx + 1..];
    let is_cache = tail.iter().any(|&s| {
        matches!(
            s,
            "cache2" | "startupcache" | "thumbnails" | "jumplistcache" | "offlinecache"
        )
    });
    !is_cache
}

fn is_protected_safari_path(segs: &[&str]) -> bool {
    if is_under_os_cache_dir(segs) {
        return false;
    }
    if segs
        .windows(2)
        .any(|w| w[0] == "library" && matches!(w[1], "safari" | "cookies" | "httpstorages"))
    {
        return true;
    }
    segs.contains(&"com.apple.safari")
        && segs
            .iter()
            .any(|&s| matches!(s, "safari" | "cookies" | "websitedata"))
}

/// Returns `true` if `path` points to a browser user profile, cookie store, login/session
/// database, extension state, or other non-cache browser user data that must NEVER be treated
/// as disposable junk.
///
/// Explicitly allowlists regenerable browser cache subdirectories (such as `Cache`,
/// `Code Cache`, `GPUCache`, `GrShaderCache`, `cache2`), while still blocking any protected
/// browser cookie/profile filename even if present inside a cache directory.
pub fn is_protected_browser_user_data_path(path: &Path) -> bool {
    let norm = normalize_windows_like_path(path);
    let segs: Vec<&str> = norm.split('/').filter(|s| !s.is_empty()).collect();
    if segs.is_empty() {
        return false;
    }

    if let Some(&leaf) = segs.last() {
        if is_protected_browser_filename(leaf) {
            return true;
        }
    }

    if let Some(root_idx) = find_chromium_user_data_root(&segs) {
        let tail = &segs[root_idx + 1..];
        return !is_chromium_allowlisted_cache_tail(tail);
    }

    is_protected_gecko_path(&segs) || is_protected_safari_path(&segs)
}

/// Resolves standard GreenC application home directory per operating system:
/// - Windows (standard): `%LOCALAPPDATA%\GreenC`
/// - Windows (`store` feature / MSIX): `%LOCALAPPDATA%\GreenC-Store` (virtualized per-package,
///   isolated from any unpackaged EXE installation)
/// - macOS: `~/Library/Application Support/GreenC` (or `GreenC-Store` when `store` enabled)
/// - Linux/Unix: `$XDG_DATA_HOME/greenc` or `~/.local/share/greenc` (`greenc-store` when `store` enabled)
pub fn app_home() -> PathBuf {
    #[cfg(feature = "store")]
    let (win_folder, unix_folder) = (STORE_DATA_FOLDER_NAME, "greenc-store");
    #[cfg(not(feature = "store"))]
    let (win_folder, unix_folder) = (DATA_FOLDER_NAME, "greenc");

    #[cfg(windows)]
    {
        let _ = unix_folder;
        if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
            PathBuf::from(local_app_data).join(win_folder)
        } else if let Ok(user_profile) = std::env::var("USERPROFILE") {
            PathBuf::from(user_profile)
                .join("AppData")
                .join("Local")
                .join(win_folder)
        } else {
            PathBuf::from(r"C:\").join(win_folder)
        }
    }

    #[cfg(target_os = "macos")]
    {
        let _ = unix_folder;
        if let Ok(home) = std::env::var("HOME") {
            PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join(win_folder)
        } else {
            PathBuf::from("/tmp").join(win_folder)
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = win_folder;
        if let Ok(xdg_data) = std::env::var("XDG_DATA_HOME") {
            if !xdg_data.trim().is_empty() {
                return PathBuf::from(xdg_data).join(unix_folder);
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            PathBuf::from(home)
                .join(".local")
                .join("share")
                .join(unix_folder)
        } else {
            PathBuf::from("/tmp").join(unix_folder)
        }
    }
}

/// Returns `true` if `path` resides under Windows `%APPDATA%` or `%LOCALAPPDATA%` (excluding
/// `%TEMP%` / `\AppData\Local\Temp`, where test sandboxes and transient temp files live).
///
/// Used by `store` (MSIX) builds to prevent operations whose new filesystem entries would be
/// silently redirected into the MSIX package's virtualized `LocalCache` (such as NTFS junctions
/// or same-drive atomic staging).
pub fn is_windows_appdata_app_dir(path: &Path) -> bool {
    let norm = normalize_windows_like_path(path);

    // Explicitly exclude AppData\Local\Temp and %TEMP%/%TMP%
    if norm.contains("/appdata/local/temp/") || norm.ends_with("/appdata/local/temp") {
        return false;
    }
    for env_key in ["TEMP", "TMP"] {
        if let Ok(val) = std::env::var(env_key) {
            let env_norm = normalize_windows_like_path(Path::new(&val));
            if !env_norm.is_empty()
                && (norm == env_norm || norm.starts_with(&format!("{env_norm}/")))
            {
                return false;
            }
        }
    }

    for env_key in ["LOCALAPPDATA", "APPDATA"] {
        if let Ok(val) = std::env::var(env_key) {
            let env_norm = normalize_windows_like_path(Path::new(&val));
            if !env_norm.is_empty()
                && (norm == env_norm || norm.starts_with(&format!("{env_norm}/")))
            {
                return true;
            }
        }
    }

    norm.contains("/appdata/local/")
        || norm.ends_with("/appdata/local")
        || norm.contains("/appdata/roaming/")
        || norm.ends_with("/appdata/roaming")
        || norm.contains("/appdata/locallow/")
        || norm.ends_with("/appdata/locallow")
}

/// Returns `true` if `path` targets a Windows Store / MSIX protected location such as
/// `WindowsApps` (`C:\Program Files\WindowsApps`, `D:\WindowsApps`,
/// `%LOCALAPPDATA%\Microsoft\WindowsApps`) or `%LOCALAPPDATA%\Packages`.
pub fn is_windows_apps_or_packages_path(path: &Path) -> bool {
    let norm = normalize_windows_like_path(path);
    norm.split('/').any(|seg| seg == "windowsapps")
        || norm.contains("/appdata/local/packages/")
        || norm.ends_with("/appdata/local/packages")
}

fn normalize_windows_like_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    stripped
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase()
}

/// Resolves legacy Python Green C home (`%LOCALAPPDATA%\Green C` on Windows; falls back to `app_home()` on Unix).
pub fn legacy_green_c_home() -> PathBuf {
    #[cfg(windows)]
    {
        if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
            PathBuf::from(local_app_data).join(LEGACY_DATA_FOLDER_NAME)
        } else {
            PathBuf::from(r"C:\Green C")
        }
    }
    #[cfg(not(windows))]
    {
        app_home()
    }
}

pub fn default_db_path() -> PathBuf {
    app_home().join("greenc.db")
}

pub fn legacy_green_c_db_path() -> PathBuf {
    legacy_green_c_home().join("greenc.db")
}

pub fn legacy_diskguard_db_path() -> PathBuf {
    PathBuf::from(r"C:\DiskGuard\data\diskguard.db")
}

pub fn default_vault_dir() -> PathBuf {
    app_home().join("Vault")
}

pub fn sandbox_demo_dir() -> PathBuf {
    app_home().join("sandbox")
}

/// Resolves the canonical GreenC data directory for a given drive root (e.g. `D:\` -> `D:\GreenC`).
pub fn data_root_for(drive_root: &Path) -> PathBuf {
    drive_root.join(DATA_FOLDER_NAME)
}

/// Helper to check if a filename matches any pattern in the protected patterns list
/// (including browser cookies, credentials, sessions, and profile state files).
pub fn is_protected_filename(filename: &str, custom_patterns: Option<&[String]>) -> bool {
    if is_protected_browser_filename(filename) {
        return true;
    }
    let lower_name = filename.to_lowercase();
    for &pattern in DEFAULT_PROTECTED_PATTERNS {
        if matches_glob(&lower_name, pattern) {
            return true;
        }
    }
    if let Some(custom) = custom_patterns {
        for pattern in custom {
            if matches_glob(&lower_name, pattern) {
                return true;
            }
        }
    }
    false
}

/// Simple glob matching helper for extension patterns (*.ext, MANIFEST-*, exact).
fn matches_glob(name: &str, pattern: &str) -> bool {
    let p = pattern.to_lowercase();
    if let Some(ext) = p.strip_prefix("*.") {
        name.ends_with(&format!(".{}", ext))
    } else if let Some(prefix) = p.strip_suffix('*') {
        name.starts_with(prefix)
    } else {
        name == p
    }
}
