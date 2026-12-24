<p align="center">
  <img src="website/assets/favicon.svg" alt="Keel Logo" width="64" height="64" />
</p>

<h1 align="center">Keel</h1>

<p align="center">
  <b>Local Docker &amp; databases, without the weight.</b><br>
  Isolated Alpine WSL2 runtime · Windows Named Pipe CLI bridge · Dev Radar port scanner · 7-engine Database Studio.
</p>

<p align="center">
  <a href="https://github.com/ifnuu01/Keel/releases/latest"><img alt="Latest Release" src="https://img.shields.io/github/v/release/ifnuu01/Keel?style=for-the-badge&color=252525&labelColor=141414&logo=windows&logoColor=white"></a>
  <a href="https://ifnuu01.github.io/Keel/docs/"><img alt="Documentation" src="https://img.shields.io/badge/Docs-Read%20Guide-white?style=for-the-badge&color=252525&labelColor=141414"></a>
  <img alt="Windows 10/11" src="https://img.shields.io/badge/Windows-10%2F11%20x64-252525?style=for-the-badge&logo=windows11&logoColor=white&labelColor=141414">
  <img alt="Idle Memory" src="https://img.shields.io/badge/App%20RAM-~45%20MB%20idle-252525?style=for-the-badge&labelColor=141414">
</p>

<br>

<p align="center">
  <a href="https://ifnuu01.github.io/Keel/">
    <img src="website/assets/og-image.jpg" alt="Keel - Lightweight Docker and Multi-Database Runtime for Windows" width="100%">
  </a>
</p>

## Features

- **Isolated Alpine WSL2 Engine (`keel-wsl`)**: Runs `dockerd` inside a dedicated headless Alpine Linux distribution so your existing Ubuntu, Debian, or dev WSL distros stay untouched.
- **Native Windows Named Pipe CLI Bridge**: Keep using normal `docker` and `docker compose` commands in PowerShell, CMD, or Windows Terminal over `//./pipe/docker_engine`.
- **~45 MB Idle App & Automatic Resource Control**: Built with Rust, Tauri v2, and native WebView2 (`~45 MB` idle app RAM, unloading WebView on tray close) with hardware-tiered `.wslconfig` memory caps (`2 GB` - `8 GB`), `autoMemoryReclaim`, configurable Idle Sleep, and 1-click `Compact VHDX`.
- **Dev Radar Port Conflict Scanner**: Scans Windows PIDs, WSL2 listeners, and Docker container port bindings side-by-side to catch silent localhost collisions (`:5433`, `:3000`) and remap ports cleanly.
- **Built-in 7-Engine Database Studio**: Auto-discovers running database containers or manual hosts for **PostgreSQL**, **MySQL**, **MariaDB**, **SQLite**, **Turso / libSQL**, **MongoDB**, and **Redis** (`db0` - `db15`), with table browser, multi-tab SQL/mongosh console, `EXPLAIN` plan viewer, and bulk CSV/SQL import.
- **Volume Backup & Restore**: Saves any volume as a `.tar.gz` in `Keel Backups` in your user folder, pausing its containers only while it is copied, and restores it into a new volume without ever overwriting one.
- **Read-Only Database Connections**: One click blocks every change through a connection, in the table browser, the SQL console and imports.
- **Bounded 1,000-Line Logs & Inline PTY Shell**: Streams high-volume container logs smoothly in a bounded ring buffer at 50ms ticks alongside an interactive `sh`/`bash` container shell.

## Documentation

Browse the full documentation at **[ifnuu01.github.io/Keel/docs/](https://ifnuu01.github.io/Keel/docs/)**:

- [Introduction & Architecture](https://ifnuu01.github.io/Keel/docs/#architecture)
- [Memory, Idle Sleep & VHDX](https://ifnuu01.github.io/Keel/docs/#memory-disk)
- [Containers, PTY Shell & Bounded Logs](https://ifnuu01.github.io/Keel/docs/#containers)
- [Images, Volumes, Builds & Networks](https://ifnuu01.github.io/Keel/docs/#images-volumes)
- [Dev Radar & Port Conflicts](https://ifnuu01.github.io/Keel/docs/#dev-radar)
- [Database Studio (SQL, MongoDB, Redis)](https://ifnuu01.github.io/Keel/docs/#sql-databases)
- [Settings, CLI Shim & Registry Profiles](https://ifnuu01.github.io/Keel/docs/#settings-cli)

## Download

Get the latest installers for **Windows 10 / 11 (x64)** from **[GitHub Latest Release](https://github.com/ifnuu01/Keel/releases/latest)** or browse **[All Releases](https://github.com/ifnuu01/Keel/releases)**:

| Package | Size | Description |
|---|---|---|
| `Keel_<version>_x64-setup.exe` | **~6 MB** | **Recommended.** Lightweight NSIS Windows installer with automatic WSL2 onboarding check. |
| `Keel_<version>_x64_en-US.msi` | **~9 MB** | Standard Microsoft Installer (`.msi`) package for managed Windows deployments. |

<details>
<summary><b>Building From Source</b></summary>
<br>

Requires Windows 10/11 (x64), Node.js 20+, and the Rust stable toolchain.

```powershell
# Clone repository
git clone https://github.com/ifnuu01/Keel.git
cd Keel

# Install dependencies
npm install

# Run in development mode
npm run tauri dev

# Build production binaries
npm run tauri build
```
</details>
