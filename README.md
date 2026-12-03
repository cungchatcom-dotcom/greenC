# GreenC

**Set your drive limit once. Keep drive C: green every day.**

**English** | [Tiếng Việt](README.vi.md)

- **Official Website & Download:** https://greenc.cungchat.com
- **Platform:** Windows 10 / 11 (64-bit)
- **Version:** 2.4.2 (Rust + Tauri v2 + Svelte 5)
- **Languages:** English & Vietnamese
- **License:** [Apache License 2.0](LICENSE)

---

**GreenC** is a lightweight, 100% local Windows application built by [CungChat](https://cungchat.com) that keeps your C: drive healthy automatically. Just pick your maximum drive limit once — GreenC deep-analyzes what is filling up drive C:, clears temporary junk safely, compresses backups into a 7-day **Safety Vault**, and protects your drive every day.

## Key Highlights

- **Set your limit once:** Define a capacity threshold per drive; the 45-second background guardian watches over drive C: automatically.
- **Deep cleanup, ~4.5× faster archiving:** Finds temporary clutter from Zalo PC, Chrome, Edge, and Windows Temp, compressing 11,900 files (1.4 GB) in ~100 seconds.
- **7-day Canary Safety Vault:** Cleaned files are never lost immediately — they are compressed into a ZIP64 backup on drive D: so you can restore individual files or entire cleanups in one click.
- **Safe relocation to drive D:**: Move `Downloads`, `Documents`, `Pictures`, `Videos`, and large app folders off drive C: without breaking apps, with full undo support.
- **Tiny RAM & installer footprint:** 5.6 MB Windows installer (no administrator rights needed) and **< 15 MB RAM** while minimized to the system tray.
- **Private by design:** Runs 100% locally on your PC — zero personal files are ever uploaded.
- **2 Languages:** Built-in **English** and **Vietnamese** with instant live switching.

---

## Features & Screenshots

### 1. Home — One-Click "Make C: Green Now" & Impact Scorecard
See your C: drive health against your goal at a glance, run goal-driven 5-tier cleanup in one click, and track real space saved over time along with the top junk-generating apps.

![GreenC Home](docs/screenshots/en/dashboard.png)

### 2. One-Click Restore & 7-Day Safety Vault
Browse every backed-up cleanup package and relocated folder grouped by date or app, inspect individual files, and restore anything back to its original place in one click.

![GreenC Restore & Safety Vault](docs/screenshots/en/vault.png)

### 3. Safe Relocation to Drive D:
Move Zalo PC data, Windows Known Folders (`Downloads`, `Documents`, `Pictures`, `Videos`), and heavy app directories to drive D: in batches or individually, with full undo support.

![GreenC Relocate](docs/screenshots/en/relocate.png)

### 4. Detailed Smart Cleanup
Filter cleanup profiles across Windows Temp, browsers, chat & social apps, crash dumps, dev packages, and old versions — with Canary Safety Vault protection enabled by default.

![GreenC Cleanup](docs/screenshots/en/cleanup.png)

### 5. Disk Map (Space Lens) & Growth Forecast
Monitor C: drive free space, daily growth rate, days remaining before full, and explore the interactive **Space Lens** treemap to spot large folders immediately.

![GreenC Disk Map & Space Lens](docs/screenshots/en/spacelens.png)

### 6. Settings & Per-Drive Quotas
Switch instantly across 50 languages, toggle Light/Dark theme, choose your backup drive and retention days, and configure background protection & per-drive storage limits.

![GreenC Settings](docs/screenshots/en/settings.png)

---

## System Architecture

[![GreenC v2 System Architecture](docs/architecture.png)](docs/architecture.html)

> Interactive Archify diagram: open [`docs/architecture.html`](docs/architecture.html) locally in any browser.

### Repository Structure

| Directory | Description |
|---|---|
| `crates/greenc-core` | Core domain types, config, `TaskControl` (pause/resume/cancel), error handling |
| `crates/greenc-win32` | Safe RAII wrappers around Windows APIs (file locks, Restart Manager, NTFS Junctions, Known Folders, WOF compaction, single-instance mutex) |
| `crates/greenc-storage` | Embedded SQLite WAL database (`rusqlite`), schema migrations, Vault path repair |
| `crates/greenc-i18n` | English & Vietnamese localization with instant live switching |
| `crates/greenc-scanner` | Multi-threaded `rayon` disk scanner, Space Lens treemap, daily growth & forecast |
| `crates/greenc-vault` | Parallel ZIP64 archiver, Canary probe, selective restore & auto-rollback watchdog |
| `crates/greenc-relocate` | Multi-strategy folder relocation (Known Folders, app configs, guided moves, NTFS junctions) & compaction |
| `crates/greenc-cli` | Headless CLI for diagnostics, automation, and JSON config export/import |
| `crates/greenc-app` & `ui/` | Tauri v2 + Svelte 5 desktop app with 45s `BackgroundGuardian` & low-RAM tray mode |

---

## Download

**Option 1 — Microsoft Store / winget (recommended, signed, no SmartScreen prompt):**

Install directly from **[Microsoft Store](https://apps.microsoft.com/detail/9PBP3CX1MRQ0)**, or run in Terminal:

```powershell
winget install --id 9PBP3CX1MRQ0 --source msstore
```

**Option 2 — standalone installer:** download `GreenC-Setup-<version>.exe` (~5.6 MB, per-user, no admin rights) from **[GitHub Releases](https://github.com/cungchatcom-dotcom/greenC/releases/latest)** (macOS & Linux packages are also available on **[https://greenc.cungchat.com](https://greenc.cungchat.com)**).

> **"Windows protected your PC" (SmartScreen)?** The standalone `.exe` installer is not code-signed yet — signing through SignPath Foundation is in progress. SmartScreen warns about every new unsigned `.exe`. Click **More info → Run anyway**, or install from Microsoft Store / `winget` above.
>
> Verify the download matches the official build (compare with `SHA256SUMS.txt` in the release):
>
> ```powershell
> Get-FileHash .\GreenC-Setup-<version>.exe -Algorithm SHA256
> ```

---

## Build from Source

Requirements: Windows 10/11 (64-bit), Rust `1.83+`, Node.js `20+`, pnpm `10+`.

```powershell
pnpm --dir ui install
cargo test --workspace
pnpm --dir ui build
cargo run -p greenc-app
```

---

## License

GreenC is open-source software licensed under the **[Apache License 2.0](LICENSE)** (`Apache-2.0`).

- **Permitted:** Free for personal and commercial use, modification, distribution, patent use, and private use under the terms of the Apache License 2.0.

For support or inquiries, contact **cungchat.com@gmail.com**.
