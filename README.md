# NullDust

<p align="center">
  <img src="assets/Logo.png" alt="NullDust — your PC, minus the mess" width="760" />
</p>

<p align="center">
  <strong>Your PC, minus the mess.</strong><br/>
  A fast, safe and stylish PC cleaner for Windows and macOS — built with Rust, Tauri v2, React and TypeScript.
</p>

<p align="center">
  <img src="https://img.shields.io/badge/version-0.2.0-6C5CE7?style=flat-square" alt="Version 0.2.0" />
  <img src="https://img.shields.io/badge/Tauri-v2-24C8DB?style=flat-square&logo=tauri&logoColor=white" alt="Tauri v2" />
  <img src="https://img.shields.io/badge/Rust-2021-DEA584?style=flat-square&logo=rust&logoColor=white" alt="Rust" />
  <img src="https://img.shields.io/badge/React-19-61DAFB?style=flat-square&logo=react&logoColor=black" alt="React 19" />
  <img src="https://img.shields.io/badge/TypeScript-5-3178C6?style=flat-square&logo=typescript&logoColor=white" alt="TypeScript" />
  <img src="https://img.shields.io/badge/Platform-Windows%20%7C%20macOS-0078D6?style=flat-square" alt="Windows and macOS" />
</p>

<p align="center">
  <a href="release/NullDust_0.2.0_x64-setup.exe">
    <img src="https://img.shields.io/badge/Download%20for%20Windows-NullDust__0.2.0__x64__setup.exe-00C2FF?style=for-the-badge&logo=windows&logoColor=white" alt="Download NullDust setup for Windows" />
  </a>
</p>

---

## What is NullDust?

**NullDust** finds the junk, old downloads, giant files, duplicate copies and wasted space hiding on your computer — then clears them safely so you don't have to hunt for storage again.

It combines a native **Rust** cleaning engine with a sleek **React** interface inside a lightweight **Tauri v2** desktop shell. No Electron bloat, no background nagging: just a fast desktop utility that shows you exactly what is taking up space, tells you what is safe to remove, and keeps your personal files protected.

- **Find it:** scan caches, temp files, old downloads, large files, duplicate files, startup apps and disk hogs.
- **Understand it:** an interactive bubble map shows what fills your disk, down to the folders and files that matter.
- **Clean it safely:** known safe caches are cleaned in place, while your own files are sent to the Recycle Bin / Trash so you can always restore them.
- **Stay in control:** review everything before it gets removed, with clear safety labels and an optional AI assistant that explains what you're looking at.

## Download

The latest Windows installer is available right in this repository:

| | |
| --- | --- |
| **Installer** | [`release/NullDust_0.2.0_x64-setup.exe`](release/NullDust_0.2.0_x64-setup.exe) |
| **Version** | 0.2.0 |
| **Platform** | Windows 10 / 11 (x64) |
| **Size** | 3.44 MB |
| **SHA-256** | `4ABF6B8FEA21CE4FC84B57BD8ACE6885FF16DFCEB27E71FFD7E1117015DE3323` |

The installer is a per-user NSIS setup: it installs **NullDust** to `%LOCALAPPDATA%\NullDust\NullDust.exe`, creates Desktop and Start Menu shortcuts, and registers a standard uninstall entry in Windows.

> **Note:** The installer is not code-signed yet, so Windows SmartScreen may show a warning on first launch. Click **More info → Run anyway** to continue. NullDust requires Microsoft Edge **WebView2** (preinstalled on Windows 11 and most Windows 10 machines).

### Verify the download

```powershell
Get-FileHash .\NullDust_0.2.0_x64-setup.exe -Algorithm SHA256
# 4ABF6B8FEA21CE4FC84B57BD8ACE6885FF16DFCEB27E71FFD7E1117015DE3323
```

## Screenshots

| Smart Scan | Cleanup |
| --- | --- |
| ![Smart Scan dashboard](assets/screenshots/smart-scan.png) | ![Cleanup categories](assets/screenshots/cleanup.png) |
| **One dashboard for your PC's health** — reclaimable space, disk usage, protection, startup and installed apps at a glance. | **Review before you remove** — safe caches are preselected, riskier items are marked for review, and permanent deletions are clearly flagged. |

| Space Map | Settings |
| --- | --- |
| ![Space Map bubble visualization](assets/screenshots/space-map.png) | ![Settings screen](assets/screenshots/settings.png) |
| **See what fills your disk** — an interactive bubble map of folders and drives, with reclaimable space and quick drill-down. | **Make it yours** — light/dark/system themes, four canvas backgrounds, cleaning preferences and optional AI assistant keys. |

## Features

### Smart Scan
- One-click dashboard that scans junk files and summarises how much space can be reclaimed.
- Shows disk usage per drive, a preview of the space map, and cards for Cleanup, Speed, Protection and Applications.
- Review what will be removed before committing to a clean.

### Cleanup
- Detects known junk categories: browser caches, temporary files, developer caches, Windows Update downloads, the Recycle Bin and more.
- Each category carries a safety label:
  - **Safe** — rebuilt automatically by apps, selected by default.
  - **Review** — worth checking before removal.
  - **Permanent** — removed forever (e.g. emptying the Recycle Bin).
- User files are sent to the system Trash instead of being permanently deleted.
- Respects recency cutoffs (e.g. files touched in the last day are kept) and skips locked/in-use files gracefully.

### Protection
- Reads the real status of your system security: Microsoft Defender on Windows, XProtect + Gatekeeper on macOS.
- Reports real-time protection, firewall state, definition update freshness, last scan time and a 0–100 health score.

### Speed
- Lists startup apps and login items from the Windows registry, Startup folders and macOS LaunchAgents.
- Shows impact level, source location and whether toggling requires administrator rights.
- Enable or disable startup items safely.

### Applications
- Lists installed applications with version, publisher, size, last-used time and real app icons.
- Supports uninstalling applications through their native uninstallers.

### Space Map
- Interactive bubble map of your home folder and drives — the bigger the bubble, the more space it uses.
- Highlights reclaimable space inside folders (caches, old downloads, etc.).
- Drill down into folders to see what is really taking up room.

### Large Files
- Scans your home folder and every fixed drive for files above a configurable threshold (100 MB / 250 MB / 500 MB / 1 GB).
- Filters by videos, archives, disk images, installers, audio, photos and documents.
- Reveal a file in Explorer/Finder or send it straight to the Trash.

### Duplicates
- Finds duplicate files by content hash, not just name or size.
- Groups duplicates side by side so you can safely keep one copy and remove the rest.

### Assistant (optional)
- Bring your own API key for **Claude** or **ChatGPT** to ask questions about your storage and get cleanup suggestions.
- Sends only file **names, paths and sizes** as context — never file contents.
- API keys are stored locally, encrypted with your operating system's secure storage.

### Appearance & Settings
- Light, dark or follow-system themes.
- Four animated/static canvas backgrounds: **Mist**, **Grid**, **Dots** and **Grain**.
- Cleanup preferences: confirm before cleaning, large-file threshold, default AI provider.

## Tech Stack

| Layer | Technologies |
| --- | --- |
| **Desktop shell** | [Tauri v2](https://tauri.app) (`tauri` 2.13, `tauri-plugin-single-instance`) |
| **Backend** | Rust 2021 (MSRV 1.92), `serde` / `serde_json`, `tokio`, `reqwest` (rustls), `trash`, `image`, `sha1`, `sha2`, `base64`, `regex`, `dirs`, `open`, `url`, `dunce` |
| **Windows integration** | `winreg`, `windows-sys` (Win32 shell, COM, cryptography, GDI, file system, registry, messaging) |
| **Frontend** | React 19, TypeScript 5.9, Vite 8 |
| **Fonts** | Onest Variable, Unbounded Variable, JetBrains Mono Variable (bundled locally via `@fontsource-variable`) |
| **Packaging** | Tauri NSIS bundler → Windows `setup.exe` |
| **Icons** | Generated from the NullDust rabbit artwork via `tauri icon` (`.ico`, `.icns`, PNGs) |

### Rust dependencies

| Crate | Purpose |
| --- | --- |
| `tauri` | Window management, command IPC, event system |
| `tauri-plugin-single-instance` | Focuses the existing window instead of opening duplicates |
| `serde`, `serde_json` | Typed models and JSON persistence |
| `tokio` | Async runtime utilities, mutexes, timing |
| `reqwest` | HTTPS client with rustls TLS for the optional AI assistant |
| `trash` | Cross-platform Recycle Bin / Trash integration |
| `image` | Extracts and resizes app/file icons (PNG, ICO) |
| `sha1`, `sha2`, `base64` | Hashing, content fingerprints, icon data URLs |
| `regex` | Text cleanup and validation helpers |
| `winreg`, `windows-sys` | Windows registry, DPAPI, shell reveal, startup management |
| `libc` | Unix-specific system calls |

## Architecture

NullDust is split into two processes connected by Tauri's IPC bridge: a **React/TypeScript UI** running in the WebView, and a **native Rust backend** owning all filesystem, OS and network work.

```mermaid
flowchart LR
    subgraph UI["Frontend — React 19 + TypeScript (src/)"]
        Screens["Screens (src/screens/*)"]
        Store["App state & settings (src/state.tsx)"]
        Bridge["Tauri API bridge (src/api.ts)"]
        Mock["Demo mock API (src/mock.ts)"]
    end

    subgraph Shared["Shared contract"]
        Types["shared/types.ts"]
    end

    subgraph Core["Backend — Rust + Tauri v2 (src-tauri/src/)"]
        Commands["Tauri commands (lib.rs)"]
        State["AppState cache (state.rs)"]
        Models["Serde models (models.rs)"]
        Services["Service modules (services/*)"]
    end

    OS["Windows / macOS / Linux APIs & filesystem"]
    Events["nulldust:progress event"]

    Screens --> Store
    Store --> Bridge
    Screens -. "plain browser" .-> Mock
    Mock -.-> Store
    Types --- Screens
    Types --- Bridge
    Bridge -- "invoke(command, args)" --> Commands
    Commands --> Services
    Commands --> State
    Commands --> Models
    Services --> OS
    Commands -- "emit ScanProgress" --> Events
    Events -- "listen" --> Bridge
```

### Request & event flow

1. A screen calls a typed method on `api` (the `NullDustApi` contract in `shared/types.ts`).
2. In the desktop app, `src/api.ts` forwards the call to the Rust backend via `invoke(command, args)`.
3. `src-tauri/src/lib.rs` exposes one `#[tauri::command]` per method. Blocking work runs inside `tauri::async_runtime::spawn_blocking` so the UI stays responsive.
4. Service modules perform the actual scanning, cleaning or OS interaction and share cached state through `AppState`.
5. Long-running scans emit `nulldust:progress` events (`{ task, phase, done, total, current }`), which the bridge listens to and publishes to React.
6. Results come back as typed JSON and update the UI.

When the UI is opened in a normal browser (`npm run demo`), `isTauri()` is false and the same API contract is served by `src/mock.ts` with realistic demo data — no Rust backend required.

### Frontend structure

- **`src/App.tsx`** — application shell, screen router and background layers.
- **`src/screens/`** — 12 screens: Smart Scan, Cleanup, Protection, Speed, Applications, Space Map, Large Files, Duplicates, Assistant, Support, Feedback and Settings.
- **`src/components/`** — sidebar, custom titlebar, icon system, flow/bubble visualizations and shared UI primitives.
- **`src/state.tsx`** — app-wide store, settings sync, theme handling and navigation.
- **`src/api.ts`** — Tauri bridge and progress event subscription.
- **`src/styles/` + `src/screens/*.css`** — design system, themes and background effects.
- **`shared/types.ts`** — single source of truth for every request/response shape between UI and backend.

### Backend structure

| File / module | Responsibility |
| --- | --- |
| `src-tauri/src/main.rs` | Native entry point |
| `src-tauri/src/lib.rs` | Window creation, theme sync, Tauri command registration, progress events, URL/path validation |
| `src-tauri/src/models.rs` | Serde data models matching the shared TypeScript contract |
| `src-tauri/src/state.rs` | Shared state: settings/keys cache, disk inventory, startup/app targets, icon cache, tips cache and HTTP client |
| `src-tauri/src/util.rs` | Cross-platform path, home directory, system info and formatting helpers |
| `src-tauri/src/services/junk.rs` | Junk category scanning and safe cleaning rules |
| `src-tauri/src/services/trash.rs` | Trash/delete flow, protected-path guards, read-only handling, cache cleanup |
| `src-tauri/src/services/walk.rs` | Shared directory traversal and scan progress helpers |
| `src-tauri/src/services/large_files.rs` | Large-file discovery and classification |
| `src-tauri/src/services/duplicates.rs` | Size prefiltering + content hashing for duplicate groups |
| `src-tauri/src/services/spaces.rs`, `disk.rs` | Space Map tree scanning and drive inventory |
| `src-tauri/src/services/startup.rs` | Startup/login item discovery and toggling |
| `src-tauri/src/services/apps.rs`, `registry.rs` | Installed applications and native uninstall commands |
| `src-tauri/src/services/icons.rs` | Real app/file icon extraction (PNG data URLs) with cache |
| `src-tauri/src/services/protection.rs` | Security status (Defender / XProtect + Gatekeeper) and scoring |
| `src-tauri/src/services/settings.rs` | Settings persistence and OS-backed API key storage |
| `src-tauri/src/services/ai.rs` | Optional Claude / ChatGPT assistant requests and safe suggestion parsing |
| `src-tauri/src/services/tips.rs`, `feedback.rs` | Support/tips profile and feedback submission |

### Security & safety model

- **Tauri capabilities:** only the main window is allowed, with a minimal permission set (`core:default` + window controls/dragging). Global Tauri API is disabled.
- **Strict CSP:** `default-src 'self'`, self-hosted scripts/styles/fonts, images from self/data, no remote code or objects.
- **Safe cleaning:** known cache roots only; protected/system locations are refused; user files go to the OS Trash; in-use or recent files are skipped.
- **Validated navigation:** `open_external` only opens `https:` URLs; `reveal_path` only accepts absolute local paths and rejects UNC/network paths.
- **Local API keys:** stored in `keys.json` inside the app data directory, encrypted via Windows DPAPI (`v10` blob), macOS Keychain, or Linux `secret-tool` when available.
- **Privacy-first assistant:** requests contain only file names, paths and sizes — never file contents.

### App data locations

| OS | Data directory |
| --- | --- |
| Windows | `%APPDATA%\NullDust` |
| macOS | `~/Library/Application Support/NullDust` |
| Linux | `~/.config/NullDust` |

## Project Structure

```text
NullDust/
├─ assets/                      # Brand artwork + README screenshots
│  ├─ Logo.png                  # Full rabbit + NullDust wordmark
│  ├─ desktop icon.png          # Source artwork for the rabbit icon
│  ├─ rabbit-icon.png           # Square transparent rabbit icon
│  └─ screenshots/              # Smart Scan, Cleanup, Space Map, Settings
├─ release/
│  └─ NullDust_0.2.0_x64-setup.exe
├─ scripts/
│  └─ tauri-run.mjs             # Space-free CARGO_TARGET_DIR wrapper
├─ shared/
│  └─ types.ts                  # API contract shared by UI and backend
├─ src/                         # React + TypeScript frontend
│  ├─ assets/                   # In-app sidebar logo/icon
│  ├─ components/               # Sidebar, titlebar, bubbles, flow, UI primitives
│  ├─ screens/                  # Feature screens and their styles
│  ├─ lib/                      # Formatting and file-icon hooks
│  ├─ api.ts                    # Tauri invoke/event bridge + demo switch
│  ├─ mock.ts                   # Browser demo data
│  ├─ state.tsx                 # App store, theme and settings state
│  └─ App.tsx                   # Shell and screen router
├─ src-tauri/                   # Rust + Tauri v2 backend
│  ├─ capabilities/default.json # Window capability permissions
│  ├─ icons/                    # Generated platform icons (ico, icns, png)
│  ├─ src/
│  │  ├─ main.rs                # Native entry point
│  │  ├─ lib.rs                 # Window, commands, events, validation
│  │  ├─ models.rs              # Serde models
│  │  ├─ state.rs               # Shared application state & caches
│  │  ├─ util.rs                # Helpers
│  │  └─ services/              # Domain logic modules
│  ├─ Cargo.toml
│  ├─ Cargo.lock
│  ├─ build.rs
│  └─ tauri.conf.json           # App identity, window, CSP and bundle config
├─ index.html
├─ package.json
├─ package-lock.json
├─ tsconfig.json
├─ vite.config.ts
└─ README.md
```

## API Contract

Every frontend method maps to one Tauri command:

| Frontend (`NullDustApi`) | Tauri command | Purpose |
| --- | --- | --- |
| `system()` | `system` | OS, architecture, version, home dir |
| `disk()` | `disk` | Primary system drive usage |
| `disks()` | `disks` | All fixed drives, system drive first |
| `fileIcons(paths)` | `file_icons` | Real icons as PNG data URLs |
| `scanJunk()` | `scan_junk` | Scan junk categories |
| `cleanJunk(ids)` | `clean_junk` | Remove selected junk categories |
| `scanSpaces(root?)` | `scan_spaces` | Build the Space Map tree |
| `scanLargeFiles(minBytes)` | `scan_large_files` | Find files above threshold |
| `scanDuplicates()` | `scan_duplicates` | Find duplicate files by content |
| `trashPaths(paths)` | `trash_paths` | Move files to Trash / remove cache files |
| `revealPath(path)` | `reveal_path` | Show file in Explorer / Finder |
| `startupItems()` | `startup_items` | List startup / login items |
| `setStartupItem(id, enabled)` | `set_startup_item` | Toggle a startup item |
| `installedApps()` | `installed_apps` | List installed applications |
| `uninstallApp(id)` | `uninstall_app` | Launch native app uninstaller |
| `protection()` | `protection` | Read system security status |
| `getSettings()` | `get_settings` | Load settings |
| `setSettings(patch)` | `set_settings` | Save settings patch |
| `setApiKey(provider, key)` | `set_api_key` | Store/remove an AI API key securely |
| `askAi(question, context)` | `ask_ai` | Ask Claude/ChatGPT about disk data |
| `tipsProfile()` | `tips_profile` | Load support/tips profile |
| `startTip(req)` | `start_tip` | Create support checkout link |
| `sendFeedback(payload)` | `send_feedback` | Send or save user feedback |
| `openExternal(url)` | `open_external` | Open validated HTTPS links |

Progress events use the `nulldust:progress` Tauri event with the payload `{ task, phase, done, total, current }`.

## Building from Source

### Prerequisites

- **Node.js** 20+ and npm
- **Rust** 1.92+ with Cargo
- **Tauri v2 prerequisites** for your OS (on Windows: MSVC or GNU toolchain + WebView2; on macOS: Xcode command line tools)
- **WebView2 Runtime** on Windows

### Install & run

```powershell
npm install

# Desktop app in development (Vite + Tauri)
npm run dev

# Frontend only in browser demo mode
npm run demo
```

### Checks & tests

```powershell
# Frontend type-check and production web build
npm run typecheck
npm run build:web

# Rust check and unit tests (uses the space-free target-dir wrapper)
npm run check:rust
node scripts/tauri-run.mjs cargo test --manifest-path src-tauri/Cargo.toml
```

### Build the Windows installer

```powershell
$env:PATH = "$PWD\node_modules\.bin;$env:PATH"
node scripts/tauri-run.mjs tauri build --bundles nsis
```

The installer is written to:

```text
%LOCALAPPDATA%\nulldust-rs-target\release\bundle\nsis\NullDust_0.2.0_x64-setup.exe
```

Copy it to `release\NullDust_0.2.0_x64-setup.exe` for distribution.

For a standalone executable without the installer:

```powershell
$env:PATH = "$PWD\node_modules\.bin;$env:PATH"
node scripts/tauri-run.mjs tauri build --no-bundle
# → %LOCALAPPDATA%\nulldust-rs-target\release\NullDust.exe
```

### Windows build notes

- `src-tauri/Cargo.toml` intentionally uses `crate-type = ["rlib"]` for this desktop-only app; building a `cdylib` with the GNU toolchain can fail with `export ordinal too large`.
- The GNU Rust toolchain's `windres` cannot handle spaces in paths, so `scripts/tauri-run.mjs` sets `CARGO_TARGET_DIR` to `%LOCALAPPDATA%\nulldust-rs-target` (override with `NULLDUST_TARGET_DIR`). Always run Cargo/Tauri through this wrapper on Windows.

## Roadmap

- [ ] Code-signed Windows and macOS releases
- [ ] Automated CI builds for tags
- [ ] Additional cleanup categories and scheduled reminders
- [ ] macOS notarized `.dmg` packaging

## License

This project is currently marked `UNLICENSED` in its package metadata. All rights reserved.
