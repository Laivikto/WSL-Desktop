# WSL Desktop

English · [简体中文](README.zh.md) · [Download for Windows](https://github.com/Laivikto/WSL-Desktop/releases/latest)

WSL Desktop is a graphical WSL manager for Windows 11 built with Rust and Slint. Manage Linux distributions, storage, backups, and task history from one window.

## Download and first run

1. On Windows 11 x64, open the [latest release](https://github.com/Laivikto/WSL-Desktop/releases/latest) and download `WSL-Desktop.exe` under **Assets**.
2. Put the EXE in a folder you can write to and double-click it. The app saves settings and logs alongside the EXE when possible and falls back to %LOCALAPPDATA%\WSL-Desktop, then to the temporary directory if necessary. Check **Settings** for the actual location.
3. Open **My distributions** and click **Refresh**. To cross-check distribution names, running states, and WSL versions, run `wsl -l -v` in Windows Terminal.

If a distribution shows an unknown state, the app found its registration but could not read its live status. Check the logs in **Settings**. If the logs show `Wsl/E_ACCESSDENIED` and your terminal can list distributions, close the app, launch the EXE from that terminal, and refresh.

## Features

| Area | What you can do |
| --- | --- |
| Distributions | Check WSL versions, running states, registered locations, and actual/logical VHDX disk sizes. Start, stop, or restart a distribution and open its terminal, Linux files, or persisted default editor (VS Code, Cursor, Windsurf, VSCodium, Antigravity). |
| Distribution catalog | Browse the official WSL catalog online, choose an install location, and track installation progress and results. |
| Resources and storage | Configure CPU, memory, swap (`[wsl2]`), and advanced `.wslconfig` options across `[wsl2]` (`networkingMode`, `dnsTunneling`, `firewall`) and `[experimental]` (`autoMemoryReclaim`, `sparseVhd`). Move, resize, reclaim VHDX space (safe offline compaction or confirmed sparse mode), clone distributions, and migrate a WSL 1 distribution to a new instance. |
| Backup and restore | Export TAR or streaming-compressed TAR.GZ archives. Restore an archive to a new distribution name and folder. |
| Task Center | Queue management jobs, review results, cancel during supported stages, and verify outcomes after an interruption. |
| Networking and SSH | Test direct connections and system or custom proxies, configure WSL 2 automatic proxy settings, and check, start, or stop an installed Linux SSH service. |
| Settings and logs | Choose system, light, or dark appearance. Switch between Chinese, English, and Japanese. Browse, rotate, and clean up logs. |
| Hermes and local MCP | Manage a dedicated Hermes WSL 2 instance and its local configuration dashboard. The MCP server exposes read-only diagnostics (`wsl_list`, `wsl_environment`, `wsl_disk_info`, `wsl_config`) by default and can grant start and stop access to a named instance. |

## Requirements

- Windows 11 with WSL installed and enabled. Run `wsl -l -v` in Windows Terminal to check installed distributions.
- Moving distributions, resizing disks, and installing to a custom path require a WSL version that supports the corresponding commands.

## Build from source

Use **Rust 1.93 or later** and a toolchain for your Windows target. MSVC requires the C++ toolset from Visual Studio Build Tools and the Windows SDK. GNU requires the MinGW-w64 linker and `windres`.

Run these commands from the repository root.

```powershell
cargo test --workspace --locked
cargo build --release --locked
.\target\release\wsl-desktop.exe
```

`crates/wsl-app` contains the desktop app and UI. `crates/wsl-core` handles WSL commands, disks, and archives.

## Usage notes

- **Backup and restore.** Stop the source distribution and save the backup as `.tar` or `.tar.gz`. Restore with a new distribution name and a destination directory that does not exist yet. WSL imports compressed backups directly. The free-space check uses three times the compressed size. Actual usage may be higher. Resize shuts down WSL after checking that all distributions are stopped.
- **Canceling an online installation.** If WSL has started registration, the canceled task may require verification. Check the distribution list and destination directory before retrying.
- **Resource settings.** CPU, memory, swap, and automatic proxy settings are written to the current Windows user's `.wslconfig`. They usually take effect after all WSL instances stop and WSL starts again. The app's proxy settings for connection tests are independent of WSL downloads.
- **SSH.** The distribution must be running with systemd enabled and OpenSSH Server installed. You can check, start, or stop the service from the app. Remote connectivity depends on your WSL networking and firewall settings.
- **Hermes.** In **Resources and backups**, use the **Hermes Agent** section to create `Hermes-Agent` from a trusted Linux rootfs TAR, or use a registered WSL 2 distribution with that name. Installation requires `curl`, `bash`, `flock` and `sha256sum`. Hermes supports direct connections, the Windows proxy resolved for the installer, and unauthenticated custom proxies. Authenticated proxies are available for connection tests only. In WSL 2 NAT mode, loopback points to Linux. Use a proxy reachable from WSL. Testing on Ubuntu 24.04 also required `libatomic1`. After installation, check the installed version and open the local-only dashboard to configure model sign-in and API keys.

## Local MCP

Add the following configuration to a client that supports local stdio MCP servers. Replace the example path with the location of your EXE.

```json
{
  "mcpServers": {
    "wsl-desktop": {
      "command": "C:\\Tools\\WSL-Desktop\\WSL-Desktop.exe",
      "args": ["--mcp"]
    }
  }
}
```

By default the server exposes read-only tools: `wsl_list`, `wsl_environment`, `wsl_disk_info`, and `wsl_config`. To allow start and stop operations, append `--allow-lifecycle` and the target distribution name to `args`. Listing, disk diagnostics, and lifecycle operations are then scoped to that instance. Calls are recorded in the local log directory.

## Verification status

Windows x64 GitHub Actions CI runs translation validation, workspace unit tests, `clippy -D warnings`, and release builds on every push. Local Windows x64 testing covered building the app, listing WSL distributions, installing Hermes in a dedicated WSL 2 instance, and checking the local dashboard's HTTP response. Testing is still pending for model responses from the dashboard, ARM64, read-only USB drives, moving distributions between drives, and recovery after large-file operations are interrupted.

When opening an issue, include your Windows version, the output of `wsl --version`, steps to reproduce the problem, and relevant logs with personal paths and credentials removed.
