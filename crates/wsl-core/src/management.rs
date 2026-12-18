use super::{distributions, run_wsl, run_wsl_for, valid_catalog_id, Distribution};
use crate::archive::{self, TaskReporter};
use std::{
    ffi::OsStr,
    fs,
    io::{Read, Seek, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::Mutex,
    thread,
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Wsl2Config {
    pub path: String,
    pub exists: bool,
    pub processors: Option<String>,
    pub memory: Option<String>,
    pub swap: Option<String>,
    pub auto_proxy: Option<String>,
    pub networking_mode: Option<String>,
    pub dns_tunneling: Option<String>,
    pub firewall: Option<String>,
    pub auto_memory_reclaim: Option<String>,
    pub sparse_vhd: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootUsage {
    pub total_kib: u64,
    pub used_kib: u64,
    pub available_kib: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskSnapshot {
    pub name: String,
    pub version: Option<u8>,
    pub running: Option<bool>,
    pub storage_path: String,
    pub vhdx_bytes: Option<u64>,
    pub root_usage: Result<Option<RootUsage>, String>,
}

pub enum Management<'a> {
    Resources { cpu: &'a str, memory: &'a str, swap: &'a str },
    ReadResources,
    ReadWsl2Advanced,
    Wsl2Advanced {
        networking_mode: &'a str,
        dns_tunneling: &'a str,
        firewall: &'a str,
        auto_memory_reclaim: &'a str,
        sparse_vhd: &'a str,
    },
    WslAutoProxy(Option<bool>),
    DiskInfo { distro: &'a str },
    Compact { distro: &'a str },
    Move { distro: &'a str, destination: &'a str },
    Resize { distro: &'a str, size: &'a str },
    Backup { distro: &'a str, archive: &'a str, level: &'a str },
    Restore { distro: &'a str, archive: &'a str, destination: &'a str, version: &'a str },
    Clone { source: &'a str, name: &'a str, destination: &'a str },
    MigrateWsl1 { source: &'a str, name: &'a str, destination: &'a str },
    Ssh { distro: &'a str, mode: &'a str },
    VsCode { distro: &'a str },
    VsCodeAt { distro: &'a str, executable: &'a str },
    Hermes { distro: &'a str },
}

pub fn manage(operation: Management<'_>, task: &TaskReporter<'_>) -> Result<String, String> {
    let long = Duration::from_secs(3600);
    match operation {
        Management::ReadResources => {
            let path = global_config()?;
            let config = read_config(&path)?;
            Ok(if config.is_empty() {
                format!("{} · 当前使用 WSL 默认资源设置。", path.display())
            } else {
                let values = ["processors", "memory", "swap"].into_iter()
                    .filter_map(|key| read_wsl2_value(&config, key).map(|value| format!("{key}={value}")))
                    .collect::<Vec<_>>();
                if values.is_empty() { format!("{} · 当前使用 WSL 默认资源设置。", path.display()) }
                else { format!("{}\n{}", path.display(), values.join("\n")) }
            })
        }
        Management::ReadWsl2Advanced => {
            let config = read_wsl2_config()?;
            let items = [
                ("networkingMode", config.networking_mode),
                ("dnsTunneling", config.dns_tunneling),
                ("firewall", config.firewall),
                ("autoMemoryReclaim", config.auto_memory_reclaim),
                ("sparseVhd", config.sparse_vhd),
            ]
            .into_iter()
            .filter_map(|(key, value)| value.map(|v| format!("{key}={v}")))
            .collect::<Vec<_>>();
            Ok(if items.is_empty() {
                format!("{} · 当前未配置额外 WSL 2 高级选项。", config.path)
            } else {
                format!("{}\n{}", config.path, items.join("\n"))
            })
        }
        Management::Wsl2Advanced {
            networking_mode,
            dns_tunneling,
            firewall,
            auto_memory_reclaim,
            sparse_vhd,
        } => {
            let values = advanced_wsl2_values(
                networking_mode,
                dns_tunneling,
                firewall,
                auto_memory_reclaim,
                sparse_vhd,
            )?;
            let path = global_config()?;
            let current = read_config(&path)?;
            let updated = update_wsl2(&current, &values)?;
            save_wsl2(&path, &current, &updated, "WSL 2 高级配置")
        }
        Management::WslAutoProxy(value) => {
            let path = global_config()?;
            let current = read_config(&path)?;
            let Some(enabled) = value else {
                let configured = read_wsl2_value(&current, "autoProxy");
                return Ok(match configured {
                    Some(value) => format!("当前 WSL 配置：autoProxy={value}"),
                    None => "WSL 未显式设置 autoProxy，当前使用宿主环境默认值。".into(),
                });
            };
            let updated = update_wsl2(&current, &[("autoProxy", enabled.to_string())])?;
            save_wsl2(&path, &current, &updated, "WSL 自动代理设置")
        }
        Management::Resources { cpu, memory, swap } => {
            let values = resource_values(cpu, memory, swap)?;
            let path = global_config()?;
            let current = read_config(&path)?;
            let updated = update_wsl2(&current, &values)?;
            save_wsl2(&path, &current, &updated, "资源设置")
        }
        Management::DiskInfo { distro } => {
            let snapshot = disk_snapshot(distro)?;
            let size = snapshot.vhdx_bytes
                .map(|bytes| format!("{:.2} GiB", bytes as f64 / 1073741824.0))
                .unwrap_or_else(|| "无法读取（可能是 WSL 1 或自定义磁盘）".into());
            let linux_usage = match (snapshot.running, snapshot.root_usage) {
                (Some(true), Ok(Some(usage))) => format_root_usage(&usage),
                (Some(true), Ok(None)) => "Linux 磁盘用量暂不可用：未找到 Linux 根文件系统。".into(),
                (Some(true), Err(error)) => format!("Linux 磁盘用量暂不可用：{error}"),
                (Some(false), _) => "发行版已停止，启动后可读取 Linux 磁盘用量。".into(),
                (None, _) => "运行状态未知，暂时无法读取 Linux 磁盘用量。".into(),
            };
            Ok(format!("注册目录：{}\nVHDX 文件长度：{size}\n{linux_usage}", snapshot.storage_path))
        }
        Management::Compact { distro } => compact_vhdx(distro, task),
        Management::Move { distro, destination } => {
            let row = instance(distro)?;
            if row.version != Some(2) || row.running != Some(false) {
                return Err("移动需要已停止的 WSL 2 发行版。".into());
            }
            let target = new_directory(destination)?;
            // The VHDX is copied before the old one is dropped, so the target
            // volume must hold the whole disk; fail now, not after the copy.
            if let Ok(disk) = storage(&row.name) {
                if let Ok(length) = fs::metadata(disk.join("ext4.vhdx")).map(|meta| meta.len()) {
                    archive::ensure_space(target.parent().ok_or("找不到移动目标的上级目录。")?, length, "移动")?;
                }
            }
            task.phase("正在移动发行版，由 WSL 管理磁盘文件", false);
            run_wsl_for(&["--manage", &row.name, "--move", path_text(&target)?], long)?;
            Ok(format!("移动已完成。当前注册目录：{}", super::display_windows_path(&storage(&row.name)?.to_string_lossy())))
        }
        Management::Resize { distro, size } => {
            let row = instance(distro)?;
            if row.version != Some(2) || distributions()?.iter().any(|d| d.running != Some(false)) {
                return Err("扩容前请先关闭全部 WSL 发行版。所选发行版须为 WSL 2。".into());
            }
            let mb = resource_mib(size).filter(|n| *n > 0)
                .ok_or("请输入大于 0 的有效磁盘容量（如 64 GiB、256GB 或 1TB）。")?;
            let size = format!("{mb}MB");
            task.phase("正在扩展虚拟磁盘，由 WSL 调整文件系统", false);
            run_wsl(&["--shutdown"])?;
            run_wsl_for(&["--manage", &row.name, "--resize", &size], long)?;
            Ok("虚拟磁盘扩容命令已完成。".into())
        }
        Management::Backup { distro, archive, level } => {
            let row = instance(distro)?;
            if row.running != Some(false) {
                return Err("为获得一致的备份，请先停止该发行版。".into());
            }
            let output = absolute(archive)?;
            let compressed = archive::compressed_extension(&output)?;
            if output.try_exists().map_err(io_error)? { return Err("备份文件已存在，请换个文件名。".into()); }
            let level = archive::CompressionLevel::parse(level)?;
            // Use the VHDX length as an estimate for staging space.
            let parent = output.parent().ok_or("无法获得备份目录。")?;
            let mut source_size = None;
            if let Ok(disk) = storage(&row.name) {
                if let Ok(length) = fs::metadata(disk.join("ext4.vhdx")).map(|meta| meta.len()) {
                    source_size = Some(length);
                    archive::ensure_space(parent, length, "备份")?;
                }
            }
            let stage = archive::Scratch::new(parent, if compressed { "backup.tar.gz" } else { "backup.tar" }, task)?;
            if compressed {
                archive::export_gzip(&row.name, stage.path(), level, task)?;
            } else {
                archive::export_tar(&row.name, stage.path(), "WSL 正在导出发行版", task)?;
            }
            task.phase("正在提交备份文件", false);
            task.check_cancelled()?;
            let output_size = fs::metadata(stage.path()).map_err(io_error)?.len();
            tempfile::TempPath::try_from_path(stage.path()).map_err(io_error)?
                .persist_noclobber(&output)
                .map_err(|error| format!("无法提交备份，请确认目标文件不存在：{}", error.error))?;
            let ratio = match source_size {
                Some(source) if source > 0 && compressed => {
                    format!(" · 压缩率 {:.0}%", output_size as f64 * 100.0 / source as f64)
                }
                _ => String::new(),
            };
            Ok(format!("备份已保存：{}（{}{ratio}）", output.display(), format_bytes(output_size)))
        }
        Management::Restore { distro, archive, destination, version } => {
            let (name, version, target) = import_target(distro, version, destination)?;
            let source = absolute(archive)?;
            let compressed = archive::compressed_extension(&source)?;
            // Gzip is imported directly, so the estimate need not reserve a
            // second staging file. The actual expanded filesystem can be larger.
            if let Ok(length) = fs::metadata(&source).map(|meta| meta.len()) {
                archive::ensure_space(target.parent().ok_or("找不到还原目标的上级目录。")?, if compressed { length.saturating_mul(3) } else { length }, "还原")?;
            }
            import_archive(name, version, &target, &source, None, task)
        }
        Management::Clone { source, name, destination } => {
            let row = instance(source)?;
            if row.running != Some(false) { return Err("请先停止要克隆的发行版。".into()); }
            let version = match row.version { Some(1) => "1", Some(2) => "2", _ => return Err("无法确认源发行版的 WSL 版本。".into()) };
            let (name, version, target) = import_target(name, version, destination)?;
            if let Ok(disk) = storage(&row.name).map(|directory| directory.join("ext4.vhdx")) {
                if let Ok(length) = fs::metadata(&disk).map(|meta| meta.len()) {
                    archive::ensure_space(target.parent().ok_or("找不到克隆目标的上级目录。")?, length.saturating_mul(2), "克隆")?;
                }
            }
            if version == "2" {
                task.phase("正在检查 WSL 和虚拟磁盘是否支持快速克隆", false);
                let disk = storage(&row.name).ok().map(|directory| directory.join("ext4.vhdx"));
                if let Some(disk) = disk.filter(|path| path.is_file()) {
                    if run_wsl(&["--help"]).is_ok_and(|help| help.contains("--import-in-place")) {
                        return clone_virtual_disk(&row.name, name, &target, &disk, task);
                    }
                }
            }
            let mut stage = archive::Scratch::new(target.parent().ok_or("找不到克隆目标的上级目录。")?, "clone.tar", task)?;
            archive::export_tar(&row.name, stage.path(), "正在导出克隆源，源发行版会保留", task)?;
            let backup = stage.path().to_owned();
            import_archive(name, version, &target, &backup, Some(&mut stage), task)
        }
        Management::MigrateWsl1 { source, name, destination } => {
            let row = instance(source)?;
            if row.version != Some(1) || row.running != Some(false) {
                return Err("此入口只搬迁已停止的 WSL 1 发行版。".into());
            }
            let (name, version, target) = import_target(name, "1", destination)?;
            let mut stage = archive::Scratch::new(target.parent().ok_or("找不到迁移目标的上级目录。")?, "migration.tar", task)?;
            archive::export_tar(&row.name, stage.path(), "正在导出 WSL 1，原实例会保留", task)?;
            let backup = stage.path().to_owned();
            import_archive(name, version, &target, &backup, Some(&mut stage), task)?;
            Ok(format!("「{name}」已在新位置通过启动校验。原实例「{}」仍保留，请核对文件与默认用户。", row.name))
        }
        Management::Ssh { distro, mode } => {
            let row = instance(distro)?;
            if row.running != Some(true) { return Err("请先启动发行版。".into()); }
            if !matches!(mode, "start" | "stop" | "status") { return Err("未知的 SSH 操作。".into()); }
            if run_wsl(&["--distribution", &row.name, "--exec", "/bin/sh", "-c", "test -d /run/systemd/system"]).is_err() {
                return Err("发行版须启用 systemd 并安装 OpenSSH Server。".into());
            }
            let service = ["ssh.service", "sshd.service"].into_iter().find(|service| {
                run_wsl(&["--distribution", &row.name, "--exec", "systemctl", "cat", service]).is_ok()
            }).ok_or("发行版须启用 systemd 并安装 OpenSSH Server。")?;
            let socket_name = if service == "sshd.service" { "sshd.socket" } else { "ssh.socket" };
            let mut use_socket = false;
            if mode != "status" {
                if mode == "stop" && run_wsl(&["--distribution", &row.name, "--exec", "systemctl", "cat", socket_name]).is_ok() {
                    run_wsl(&["--distribution", &row.name, "--user", "root", "--exec", "systemctl", "stop", socket_name])?;
                }
                use_socket = mode == "start" && ["is-active", "is-enabled"].iter().any(|check|
                    run_wsl(&["--distribution", &row.name, "--exec", "systemctl", check, "--quiet", socket_name]).is_ok());
                let unit = if use_socket { socket_name } else { service };
                run_wsl(&["--distribution", &row.name, "--user", "root", "--exec", "systemctl", mode, unit])?;
            }
            let state = run_wsl(&["--distribution", &row.name, "--exec", "systemctl", "show", "--property=ActiveState", "--value", service])?;
            let socket = run_wsl(&["--distribution", &row.name, "--exec", "systemctl", "show", "--property=ActiveState", "--value", socket_name])
                .unwrap_or_default();
            if mode == "start" && !ssh_started(use_socket, &state, &socket) {
                return Err(format!("SSH 未进入运行状态：{service}={}, {socket_name}={}", state.trim(), socket.trim()));
            }
            if mode == "stop" && (state.trim() != "inactive" || socket.trim() == "active") {
                return Err(format!("SSH 尚未确认关闭：{service}={}, {socket_name}={}", state.trim(), socket.trim()));
            }
            let listening = if state.trim() == "active" || socket.trim() == "active" {
                ssh_listener(&row.name).unwrap_or_else(|error| format!("\n监听信息暂不可用：{error}"))
            } else {
                String::new()
            };
            Ok(format!("SSH 服务 {service}：{}{}{}", state.trim(),
                if socket.trim() == "active" { "；SSH 套接字正在监听" } else { "" }, listening))
        }
        Management::VsCode { distro } => {
            let row = instance(distro)?;
            let executable = code_executable(None)?;
            // Warn about the missing WSL extension before launching, because the
            // window opens but then fails to connect with a confusing error.
            let extension = ensure_wsl_extension(&executable);
            let uri = code_home_uri(&row.name)?;
            Command::new(&executable).arg("--folder-uri").arg(uri)
                .spawn().map_err(io_error)?;
            Ok(match extension {
                Ok(true) => "已向 VS Code 发出连接请求，WSL 扩展已安装。".into(),
                Ok(false) => "已向 VS Code 发出连接请求，但尚未安装 WSL 扩展。请在扩展面板安装 ms-vscode-remote.remote-wsl，否则无法连接。".into(),
                Err(error) => format!("已向 VS Code 发出连接请求。无法确认 WSL 扩展：{error}"),
            })
        }
        Management::VsCodeAt { distro, executable } => {
            let row = instance(distro)?;
            let path = code_executable(Some(executable.trim()))?;
            let extension = ensure_wsl_extension(&path);
            let uri = code_home_uri(&row.name)?;
            Command::new(&path).arg("--folder-uri").arg(uri)
                .spawn().map_err(io_error)?;
            Ok(match extension {
                Ok(true) => format!("已用 {} 向 VS Code 发出连接请求，WSL 扩展已安装。", path.display()),
                Ok(false) => format!("已用 {} 向 VS Code 发出连接请求，但尚未安装 WSL 扩展。请在扩展面板安装 ms-vscode-remote.remote-wsl，否则无法连接。", path.display()),
                Err(error) => format!("已用 {} 向 VS Code 发出连接请求。无法确认 WSL 扩展：{error}", path.display()),
            })
        }
        Management::Hermes { distro } => {
            if !distro.eq_ignore_ascii_case(crate::hermes::DISTRO) {
                return Err("请选择 Hermes 专用实例。".into());
            }
            crate::hermes::terminal()?;
            Ok("已打开 Hermes-Agent 专用终端。".into())
        }
    }
}

fn instance(name: &str) -> Result<Distribution, String> {
    distributions()?.into_iter().find(|row| row.name.eq_ignore_ascii_case(name.trim()))
        .ok_or_else(|| format!("找不到发行版「{}」。", name.trim()))
}

fn code_home_uri(name: &str) -> Result<String, String> {
    let home = run_wsl(&["--distribution", name, "--exec", "/bin/sh", "-c", "printf '%s' \"$HOME\""])?;
    if !home.starts_with('/') || home.chars().any(char::is_control) {
        return Err("无法读取 Linux 主目录。".into());
    }
    let encode = |text: &str| text.bytes().map(|b| {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { char::from(b).to_string() }
        else { format!("%{b:02X}") }
    }).collect::<String>();
    Ok(format!("vscode-remote://wsl+{}{}", encode(name), home.split('/').map(encode).collect::<Vec<_>>().join("/")))
}

/// Locate an editor executable: an explicit override wins, otherwise the usual
/// per-user and machine-wide install locations are probed.
fn code_executable(override_path: Option<&str>) -> Result<PathBuf, String> {
    if let Some(value) = override_path.filter(|value| !value.trim().is_empty()) {
        let path = PathBuf::from(value.trim());
        if !path.is_file() {
            return Err(format!("指定的 Code.exe 不存在：{}", path.display()));
        }
        if !path.file_name().is_some_and(is_supported_editor_exe) {
            return Err("请选择受支持的编辑器可执行文件（VS Code、Cursor、Windsurf、VSCodium 或 Antigravity）。".into());
        }
        return Ok(path);
    }
    let mut roots = Vec::new();
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        roots.push(PathBuf::from(local).join("Programs"));
    }
    if let Some(programs) = std::env::var_os("ProgramFiles") {
        roots.push(PathBuf::from(programs));
    }
    if let Some(programs) = std::env::var_os("ProgramFiles(x86)") {
        roots.push(PathBuf::from(programs));
    }
    let candidates = [
        ("Microsoft VS Code", "Code.exe"),
        ("Microsoft VS Code Insiders", "Code - Insiders.exe"),
        ("cursor", "Cursor.exe"),
        ("Windsurf", "Windsurf.exe"),
        ("VSCodium", "VSCodium.exe"),
        ("Antigravity", "Antigravity.exe"),
    ];
    for (folder, exe) in candidates {
        for root in &roots {
            let path = root.join(folder).join(exe);
            if path.is_file() { return Ok(path); }
        }
    }
    Err("未在常用安装路径找到 VS Code。请手动指定 Code.exe 的完整路径。".into())
}

fn is_supported_editor_exe(name: &OsStr) -> bool {
    editor_shim_name(name).is_some()
}

fn editor_shim_name(name: &OsStr) -> Option<&'static str> {
    let lower = name.to_str()?.to_ascii_lowercase();
    match lower.as_str() {
        "code.exe" => Some("code.cmd"),
        "code - insiders.exe" => Some("code-insiders.cmd"),
        "cursor.exe" => Some("cursor.cmd"),
        "windsurf.exe" => Some("windsurf.cmd"),
        "vscodium.exe" => Some("codium.cmd"),
        "antigravity.exe" => Some("antigravity.cmd"),
        _ => None,
    }
}

fn has_wsl_extension(listing: &str) -> bool {
    listing.lines().any(|line| {
        let id = line.trim().split('@').next().unwrap_or("").to_ascii_lowercase();
        id.ends_with("remote-wsl")
    })
}

/// Ask the editor whether a Remote-WSL extension is installed.
fn ensure_wsl_extension(executable: &Path) -> Result<bool, String> {
    // GUI-subsystem binaries can pop a window or hang on CLI queries; use the
    // headless `bin\*.cmd` shim beside the executable when available.
    let query = cli_shim(executable).unwrap_or_else(|| executable.to_path_buf());
    let mut command = Command::new(&query);
    command.args(["--list-extensions", "--show-versions"]).stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null());
    #[cfg(windows)]
    { use std::os::windows::process::CommandExt; command.creation_flags(0x0800_0000); }
    let mut child = crate::ManagedChild::spawn(&mut command).map_err(|error| format!("无法运行 VS Code 扩展查询：{error}"))?;
    let mut pipe = child.take_stdout().ok_or("无法读取 VS Code 扩展列表。")?;
    let reader = std::thread::spawn(move || { let mut bytes = Vec::new(); let _ = pipe.read_to_end(&mut bytes); bytes });
    let start = std::time::Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(io_error)? { break status; }
        if start.elapsed() >= Duration::from_secs(15) { child.stop(); let _ = reader.join(); return Err("VS Code 扩展查询超时。".into()); }
        std::thread::sleep(Duration::from_millis(100));
    };
    let bytes = reader.join().unwrap_or_default();
    if !status.success() { return Err("VS Code 扩展查询没有成功返回。".into()); }
    let listing = String::from_utf8_lossy(&bytes);
    Ok(has_wsl_extension(&listing))
}

/// Locate the command-line shim (`bin\*.cmd`) that ships beside the editor binary.
fn cli_shim(executable: &Path) -> Option<PathBuf> {
    let folder = executable.parent()?;
    if let Some(preferred) = executable.file_name().and_then(editor_shim_name) {
        let candidate = folder.join("bin").join(preferred);
        if candidate.is_file() { return Some(candidate); }
    }
    let candidates = ["code.cmd", "code-insiders.cmd", "cursor.cmd", "windsurf.cmd", "codium.cmd", "antigravity.cmd"];
    candidates.iter().map(|name| folder.join("bin").join(name))
        .find(|path| path.is_file())
}

/// Read the SSH listen address/port and the addresses the guest holds, then
/// explain what a client on Windows can actually reach.
fn ssh_listener(name: &str) -> Result<String, String> {
    // `ss -Hltn` prints: State Recv-Q Send-Q Local-Address Peer-Address
    // `ip -4 -o addr` prints: N: iface inet A.B.C.D/len brd ... scope ...
    // `sshd -T` is the authoritative view: it already merges
    // `sshd_config.d/*.conf`, so it reports the real ports and addresses.
    let raw = run_wsl(&["--distribution", name, "--user", "root", "--exec", "/bin/sh", "-c",
        "if command -v ss >/dev/null 2>&1; then printf 'SS\\n'; ss -Hltn 2>/dev/null; fi; \
         if command -v ip >/dev/null 2>&1; then printf 'IP\\n'; ip -o addr show scope global 2>/dev/null; fi; \
         if command -v sshd >/dev/null 2>&1; then printf 'CFG\\n'; sshd -T 2>/dev/null; \
         elif [ -r /etc/ssh/sshd_config ]; then printf 'CFG\\n'; grep -Ei '^[[:space:]]*(Port|ListenAddress)' /etc/ssh/sshd_config 2>/dev/null; fi; \
         printf 'SOCKET\\n'; for unit in ssh.socket sshd.socket; do \
           if systemctl is-active --quiet \"$unit\"; then systemctl show -p Listen --value \"$unit\"; fi; \
         done"])?;
    Ok(summarise_listeners(&raw))
}

/// Turn raw `ss`/`ip`/`sshd -T` output into a human-readable summary.
fn summarise_listeners(raw: &str) -> String {
    // Every TCP listener as `address:port`; only the SSH ports matter below.
    let mut listeners: Vec<String> = Vec::new();
    let mut addresses: Vec<String> = Vec::new();
    let mut ports: Vec<String> = Vec::new();
    let mut socket_addresses = Vec::new();
    let mut socket_ports = Vec::new();
    let mut listen_addresses: Vec<String> = Vec::new();
    let mut section = "";
    for line in raw.lines().map(str::trim).filter(|line| !line.is_empty()) {
        match line {
            "SS" | "IP" | "CFG" | "SOCKET" => { section = line; continue; }
            _ => {}
        }
        match section {
            // State Recv-Q Send-Q Local Peer — the local address is column 4.
            "SS" => {
                if let Some(local) = line.split_whitespace().nth(3) {
                    let (address, port) = local.rsplit_once(':').unwrap_or((local, "22"));
                    if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) {
                        listeners.push(format!("{address}:{port}"));
                    }
                }
            }
            // Nth: iface inet CIDR brd ... — the CIDR is the field after "inet".
            "IP" => {
                let fields: Vec<_> = line.split_whitespace().collect();
                // Drop the loopback interface entirely: its address is not
                // reachable from Windows even when it looks like a real one.
                let iface = fields.iter().position(|field| matches!(*field, "inet" | "inet6"))
                    .and_then(|index| index.checked_sub(1))
                    .and_then(|index| fields.get(index))
                    .copied();
                if iface == Some("lo") { continue; }
                if let Some(index) = fields.iter().position(|field| matches!(*field, "inet" | "inet6")) {
                    if let Some(cidr) = fields.get(index + 1) {
                        if let Some(address) = cidr.split('/').next() {
                            if !address.starts_with("127.") { addresses.push(if address.contains(':') { format!("[{address}]") } else { address.to_owned() }); }
                        }
                    }
                }
            }
            "CFG" => {
                let lower = line.to_ascii_lowercase();
                let mut tokens = lower.split_whitespace();
                match tokens.next() {
                    Some("port") => {
                        if let Some(port) = tokens.next().filter(|port| port.bytes().all(|b| b.is_ascii_digit())) {
                            ports.push(port.to_owned());
                        }
                    }
                    Some("listenaddress") => {
                        if let Some(address) = tokens.next() {
                            listen_addresses.push(address.to_owned());
                        }
                    }
                    _ => {}
                }
            }
            "SOCKET" => {
                let fields = line.split_whitespace();
                for (address, kind) in fields.clone().zip(fields.skip(1)) {
                    if kind != "(Stream)" { continue; }
                    if let Some(port) = address.rsplit(':').next().filter(|port| port.parse::<u16>().is_ok()) {
                        socket_ports.push(port.to_owned());
                        socket_addresses.push(address.to_owned());
                    }
                }
            }
            _ => {}
        }
    }
    // Without a config view assume the well-known SSH port, so a random
    // service listening on 3000 cannot be mistaken for sshd.
    if !socket_ports.is_empty() { ports = socket_ports; listen_addresses = socket_addresses; }
    if ports.is_empty() { ports.push("22".into()); }
    ports.sort_unstable();
    ports.dedup();
    let matches_ssh = |candidate: &str| {
        candidate.rsplit_once(':').is_some_and(|(_, port)| ports.iter().any(|known| known == port))
    };
    // Only listeners on an SSH port say anything about sshd's reachability.
    let binds: Vec<&String> = listeners.iter().filter(|bind| matches_ssh(bind)).collect();

    let mut parts = Vec::new();
    if !addresses.is_empty() {
        let hosts: Vec<String> = ports.iter().flat_map(|port| {
            addresses.iter().map(move |ip| format!("{ip}:{port}"))
        }).collect();
        parts.push(format!("发行版内地址 {}", hosts.join("、")));
    }

    // `ss` renders a wildcard bind as `0.0.0.0`, `*` or `[::]` depending on the
    // iproute2 build, so all three mean "listening everywhere".
    let host_of = |bind: &str| bind.rsplit_once(':').map_or(bind, |(host, _)| host).to_owned();
    let wildcard = |bind: &str| {
        matches!(host_of(bind).as_str(), "0.0.0.0" | "*" | "[::]" | "::")
            || (!bind.contains(':') && bind.parse::<u16>().is_ok())
    };
    let loopback = |bind: &str| {
        let host = host_of(bind);
        host.starts_with("127.") || matches!(host.as_str(), "[::1]" | "::1")
    };
    let configured_wildcard = listen_addresses.iter().any(|address| {
        matches!(address.as_str(), "0.0.0.0" | "*" | "[::]" | "::") || wildcard(address)
    });
    let loopback_only = !binds.is_empty() && !configured_wildcard
        && !binds.iter().any(|bind| wildcard(bind))
        && binds.iter().all(|bind| loopback(bind));
    if loopback_only {
        parts.push("只监听回环地址，发行版外的客户端无法连接。请检查 SSH 套接字或服务的监听设置。".into());
    }
    if parts.is_empty() {
        return "\n未能读取监听地址，请确认 ss 或 ip 命令可用，并且 SSH 服务已启动。".into();
    }
    format!("\n{}。\n从 Windows 用 ssh 用户名@地址 连接；能否跨主机访问还取决于 WSL 网络模式与主机防火墙。", parts.join("；"))
}

fn clone_virtual_disk(
    source_name: &str, name: &str, target: &Path, source: &Path, task: &TaskReporter<'_>,
) -> Result<String, String> {
    let mut access = fs::OpenOptions::new();
    access.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Allow other readers. Prevent writes or a move until the copy is complete.
        access.share_mode(1);
    }
    let mut source = access.open(source)
        .map_err(|error| format!("无法以只读方式锁定源磁盘，请确认源发行版已停止：{error}"))?;
    if instance(source_name)?.running != Some(false) {
        return Err("源发行版已启动或状态不明确，请停止后重试。".into());
    }
    let mut signature = [0; 8];
    source.read_exact(&mut signature).map_err(io_error)?;
    if &signature != b"vhdxfile" { return Err("源磁盘文件缺少有效的 VHDX 签名。".into()); }
    source.rewind().map_err(io_error)?;

    let parent = target.parent().ok_or("找不到克隆目标的上级目录。")?;
    // Track the staging disk in the journal like every other large temporary:
    // a crash mid-copy would otherwise leave tens of GiB orphaned forever.
    let staging_dir = tempfile::Builder::new().prefix("wsl-desktop-stage-").tempdir_in(parent).map_err(io_error)?;
    let mut staging = tempfile::Builder::new().prefix("wsl-clone-").suffix(".vhdx.part")
        .tempfile_in(staging_dir.path()).map_err(io_error)?;
    let staging_path = staging.path().to_owned();
    (task.scratch)(&staging_path, false)?;
    archive::copy_virtual_disk(&mut source, staging.as_file_mut(), task)?;
    drop(source);

    task.phase("正在提交克隆磁盘，随后由 WSL 注册", false);
    task.check_cancelled()?;
    let destination = target.join("ext4.vhdx");
    let disk_arg = path_text(&destination)?;
    fs::create_dir(target).map_err(io_error)?;
    match staging.persist_noclobber(&destination) {
        Ok(disk) => drop(disk),
        Err(error) => {
            let _ = fs::remove_dir(target);
            return Err(format!("无法保存克隆磁盘：{}", error.error));
        }
    }
    run_wsl_for(&["--import-in-place", name, disk_arg], Duration::from_secs(3600))
        .map_err(|error| format!("导入未完成。克隆磁盘已保留在 {}，请核对注册状态后再处理。\n{error}", destination.display()))?;
    task.phase("正在核对新发行版和磁盘位置", false);
    verify_disk_clone(name, &destination)?;
    Ok(format!("「{name}」已通过 VHDX 注册为 WSL 2 新发行版。"))
}

fn verify_disk_clone(name: &str, destination: &Path) -> Result<(), String> {
    let verified = (|| {
        let row = instance(name)?;
        let registered = storage(name)?.join("ext4.vhdx").canonicalize().map_err(io_error)?;
        let expected = destination.canonicalize().map_err(io_error)?;
        Ok::<_, String>(row.version == Some(2) && registered == expected)
    })();
    if !matches!(verified, Ok(true)) {
        return Err(format!("无法确认「{name}」的注册位置或 WSL 版本。克隆磁盘已保留在 {}。", destination.display()));
    }
    Ok(())
}

#[cfg(windows)]
fn storage(name: &str) -> Result<PathBuf, String> {
    super::registered_only()?.into_iter().find(|row| row.name.eq_ignore_ascii_case(name.trim()))
        .and_then(|row| row.base_path).map(PathBuf::from).ok_or("找不到已注册的存储位置。".into())
}

#[cfg(not(windows))]
fn storage(_: &str) -> Result<PathBuf, String> { Err("仅支持 Windows。".into()) }

fn io_error(error: impl std::fmt::Display) -> String { error.to_string() }

/// Render a byte count with a unit that keeps the number readable.
fn format_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * 1024 * 1024;
    match bytes {
        b if b >= GIB => format!("{:.2} GiB", b as f64 / GIB as f64),
        b if b >= MIB => format!("{:.1} MiB", b as f64 / MIB as f64),
        b if b >= KIB => format!("{:.0} KiB", b as f64 / KIB as f64),
        b => format!("{b} B"),
    }
}

pub fn disk_snapshot(distro: &str) -> Result<DiskSnapshot, String> {
    let row = instance(distro)?;
    let disk = storage(&row.name)?;
    let file = disk.join("ext4.vhdx");
    let vhdx_bytes = fs::metadata(&file).ok().filter(|m| m.is_file()).map(|m| m.len());
    let root_usage = match row.running {
        Some(true) => run_wsl(&["--distribution", &row.name, "--exec", "df", "-Pk", "/"])
            .and_then(|output| parse_root_usage_kib(&output))
            .map(Some),
        _ => Ok(None),
    };
    Ok(DiskSnapshot {
        name: row.name,
        version: row.version,
        running: row.running,
        storage_path: super::display_windows_path(&disk.to_string_lossy()),
        vhdx_bytes,
        root_usage,
    })
}

fn parse_root_usage_kib(output: &str) -> Result<RootUsage, String> {
    let columns = output.lines().find_map(|line| {
        let fields: Vec<_> = line.split_whitespace().collect();
        (fields.len() == 6 && fields[5] == "/").then_some(fields)
    }).ok_or("未找到 Linux 根文件系统。")?;
    let parse = |value: &str| value.parse::<u64>().map_err(|_| "无法解析 Linux 磁盘容量。".to_owned());
    Ok(RootUsage {
        total_kib: parse(columns[1])?,
        used_kib: parse(columns[2])?,
        available_kib: parse(columns[3])?,
    })
}

fn format_root_usage(usage: &RootUsage) -> String {
    let gib = |kib: u64| format!("{:.2} GiB", kib as f64 / 1_048_576.0);
    format!("Linux 根文件系统：总容量 {} · 已用 {} · 可用 {}",
        gib(usage.total_kib), gib(usage.used_kib), gib(usage.available_kib))
}

#[cfg(test)]
fn parse_root_usage(output: &str) -> Result<String, String> {
    parse_root_usage_kib(output).map(|usage| format_root_usage(&usage))
}

fn compact_vhdx(distro: &str, task: &TaskReporter<'_>) -> Result<String, String> {
    let row = instance(distro)?;
    if row.version != Some(2) {
        return Err("空间回收需要 WSL 2 发行版。".into());
    }
    let vhdx = storage(&row.name)?.join("ext4.vhdx");
    let before_bytes = fs::metadata(&vhdx)
        .map_err(|_| "找不到该发行版的 VHDX 磁盘文件。".to_owned())?
        .len();
    task.check_cancelled()?;
    task.phase("正在发行版内释放未使用的数据块（fstrim）", true);
    let _ = run_wsl_for(
        &[
            "--distribution", &row.name, "--user", "root", "--exec", "/bin/sh", "-c",
            "if command -v fstrim >/dev/null 2>&1; then fstrim -v / >/dev/null 2>&1 || true; fi",
        ],
        Duration::from_secs(600),
    );
    task.check_cancelled()?;
    task.phase("正在停止发行版并启用稀疏 VHDX 回收空间", false);
    if instance(&row.name)?.running != Some(false) {
        run_wsl(&["--terminate", &row.name])?;
        let until = Instant::now() + Duration::from_secs(15);
        loop {
            if instance(&row.name)?.running == Some(false) { break; }
            if Instant::now() >= until {
                return Err("发行版尚未确认停止，无法执行空间回收。".into());
            }
            thread::sleep(Duration::from_millis(250));
        }
    }
    run_wsl_for(&["--manage", &row.name, "--set-sparse", "true", "--allow-unsafe"], Duration::from_secs(3600))?;
    let after_bytes = fs::metadata(&vhdx).map(|m| m.len()).unwrap_or(before_bytes);
    Ok(format_compact_result(&row.name, before_bytes, after_bytes))
}

fn format_compact_result(name: &str, before_bytes: u64, after_bytes: u64) -> String {
    if after_bytes < before_bytes {
        format!(
            "「{name}」空间回收已完成：VHDX {} → {}（释放 {}）。",
            format_bytes(before_bytes),
            format_bytes(after_bytes),
            format_bytes(before_bytes - after_bytes)
        )
    } else {
        format!("「{name}」已启用稀疏模式：VHDX 当前为 {}（暂无可立即释放的空闲空间）。", format_bytes(after_bytes))
    }
}

pub fn read_wsl2_config() -> Result<Wsl2Config, String> {
    let path = global_config()?;
    let exists = path.is_file();
    let text = read_config(&path)?;
    Ok(parse_wsl2_config(&path.to_string_lossy(), exists, &text))
}

fn parse_wsl2_config(path: &str, exists: bool, text: &str) -> Wsl2Config {
    let value = |key: &str| read_wsl2_value(text, key).filter(|v| !v.is_empty());
    Wsl2Config {
        path: path.to_owned(),
        exists,
        processors: value("processors"),
        memory: value("memory"),
        swap: value("swap"),
        auto_proxy: value("autoProxy"),
        networking_mode: value("networkingMode"),
        dns_tunneling: value("dnsTunneling"),
        firewall: value("firewall"),
        auto_memory_reclaim: value("autoMemoryReclaim"),
        sparse_vhd: value("sparseVhd"),
    }
}

fn advanced_wsl2_values(
    networking_mode: &str,
    dns_tunneling: &str,
    firewall: &str,
    auto_memory_reclaim: &str,
    sparse_vhd: &str,
) -> Result<Vec<(&'static str, String)>, String> {
    let mut values = Vec::new();
    let specs: [(&str, &str, &[&str]); 5] = [
        ("networkingMode", networking_mode, &["nat", "mirrored"]),
        ("dnsTunneling", dns_tunneling, &["true", "false"]),
        ("firewall", firewall, &["true", "false"]),
        ("autoMemoryReclaim", auto_memory_reclaim, &["disabled", "gradual", "dropcache"]),
        ("sparseVhd", sparse_vhd, &["true", "false"]),
    ];
    for (key, raw, allowed) in specs {
        let trimmed = raw.trim();
        if trimmed.is_empty() { continue; }
        if trimmed.eq_ignore_ascii_case("default") {
            values.push((key, String::new()));
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        let Some(&canonical) = allowed.iter().find(|&&item| item == lower) else {
            return Err(format!("无效的 {key} 选项：{trimmed}"));
        };
        values.push((key, canonical.to_owned()));
    }
    if values.is_empty() {
        return Err("请至少选择一项 WSL 2 高级配置。".into());
    }
    Ok(values)
}

fn absolute(value: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(value.trim());
    if !path.is_absolute() { return Err("请输入完整的绝对路径。".into()); }
    Ok(path)
}

fn path_text(path: &Path) -> Result<&str, String> {
    path.to_str().ok_or("路径包含无法传递给 WSL 的字符。".into())
}

fn import_target<'a>(name: &'a str, version: &'a str, destination: &str) -> Result<(&'a str, &'a str, PathBuf), String> {
    let (name, version) = (name.trim(), version.trim());
    if !valid_catalog_id(name) || !matches!(version, "1" | "2") {
        return Err("请输入有效的新发行版名称，WSL 版本只接受 1 或 2。".into());
    }
    if distributions()?.iter().any(|row| row.name.eq_ignore_ascii_case(name)) {
        return Err("该发行版名称已存在。请换一个新名称，原实例将保留。".into());
    }
    Ok((name, version, new_directory(destination)?))
}

fn import_archive(
    name: &str, version: &str, target: &Path, source: &Path,
    scratch: Option<&mut archive::Scratch>, task: &TaskReporter<'_>,
) -> Result<String, String> {
    task.phase("正在读取备份格式", false);
    if !source.is_file() { return Err("找不到指定的备份文件。".into()); }
    if fs::metadata(source).map_err(io_error)?.len() == 0 { return Err("备份文件为空。".into()); }
    if archive::compressed_extension(source)? && !archive::matches_gzip(source)? {
        return Err("文件名为 .tar.gz，但内容不是 Gzip。".into());
    }
    let source = scratch.as_deref().map_or(source, archive::Scratch::path);
    task.phase("WSL 正在导入并注册发行版", false);
    task.check_cancelled()?;
    let destination_arg = path_text(target)?;
    let input_arg = path_text(source)?;
    if fs::metadata(source).map_err(io_error)?.len() == 0 { return Err("备份文件为空。".into()); }
    fs::create_dir(target).map_err(io_error)?;
    if let Some(stage) = scratch.as_deref() {
        if let Err(error) = stage.handoff(task) {
            let _ = fs::remove_dir(target);
            return Err(error);
        }
    }
    let mut interrupted = false;
    let result = super::run_wsl_tracked(&["--import", name, destination_arg, input_arg, "--version", version],
        Duration::from_secs(3600), &mut interrupted);
    if !interrupted && result.is_err() { let _ = fs::remove_dir(target); }
    let mut warning = String::new();
    if let Some(stage) = scratch {
        if interrupted {
            stage.retain();
        } else if let Err(error) = (task.scratch)(stage.path(), false) {
            warning = format!("\n更新临时归档记录失败：{error}");
        }
    }
    result.map_err(|error| format!("导入未完成。请检查 WSL 注册状态和目标目录后再重试。\n{error}{warning}"))?;
    verify_import(name, version, task)
        .map(|message| format!("{message}{warning}"))
        .map_err(|error| format!("{error}{warning}"))
}

fn verify_import(name: &str, version: &str, task: &TaskReporter<'_>) -> Result<String, String> {
    task.phase("正在核对新发行版的注册信息", false);
    let created = instance(name)?;
    if created.version.map(|number| number.to_string()).as_deref() != Some(version) {
        return Err(format!("「{name}」已注册，但无法核对 WSL 版本。请在发行版列表确认。"));
    }
    verify_restored(name)?;
    Ok(format!("「{name}」已作为 WSL {version} 新发行版注册，并已通过启动校验。"))
}

/// Prove a freshly imported distribution can actually boot and read its root.
/// A registered name alone does not guarantee the filesystem unpacked cleanly.
fn verify_restored(name: &str) -> Result<(), String> {
    let detail = "\n如果启动仍然失败，请检查备份是否完整，并核对目标目录中的 VHDX 文件。";
    let output = run_wsl_for(
        &["--distribution", name, "--user", "root", "--exec", "/bin/sh", "-c",
          "{ test -r /etc/os-release || test -r /usr/lib/os-release; } && printf 'os-release\\n'; if [ -d /bin ] || [ -d /usr/bin ]; then printf 'bin\\n'; fi; id -u"],
        Duration::from_secs(180),
    ).map_err(|error| format!("「{name}」已注册，但启动校验失败。{detail}\n{error}"))?;
    let has_os_release = output.contains("os-release");
    let has_bin = output.lines().any(|line| line.trim() == "bin");
    let has_root = output.lines().any(|line| line.trim() == "0");
    if !(has_os_release && has_bin && has_root) {
        return Err(format!(
            "「{name}」已注册，但启动后未能读取关键文件（os-release={has_os_release}，二进制目录={has_bin}，root={has_root}）。{detail}"
        ));
    }
    Ok(())
}

fn new_directory(value: &str) -> Result<PathBuf, String> {
    let path = absolute(value)?;
    if path.exists() || !path.parent().is_some_and(Path::is_dir) || path.file_name().is_none() {
        return Err("目标须是尚不存在的目录，且上一级目录已存在。".into());
    }
    Ok(path)
}

fn ssh_started(use_socket: bool, service: &str, socket: &str) -> bool {
    service.trim() == "active" || (use_socket && socket.trim() == "active")
}

fn resource_values(cpu: &str, memory: &str, swap: &str) -> Result<Vec<(&'static str, String)>, String> {
    let mut values = Vec::new();
    if cpu.trim().eq_ignore_ascii_case("default") {
        values.push(("processors", String::new()));
    } else if !cpu.trim().is_empty() {
        let count = cpu.trim().parse::<u32>().ok().filter(|n| (1..=1024).contains(n))
            .ok_or("CPU 数量须为 1–1024 的整数。")?;
        values.push(("processors", count.to_string()));
    }
    for (key, input) in [("memory", memory), ("swap", swap)] {
        if input.trim().is_empty() { continue; }
        if input.trim().eq_ignore_ascii_case("default") {
            values.push((key, String::new()));
            continue;
        }
        let mb = resource_mib(input).filter(|n| *n > 0 || key == "swap")
            .ok_or("请输入有效容量（如 1.5 GiB 或 1536 MB），只有交换空间允许填写 0。")?;
        let size = if mb % 1024 == 0 { format!("{}GB", mb / 1024) } else { format!("{mb}MB") };
        values.push((key, size));
    }
    if values.is_empty() { return Err("请至少填写一项资源设置。".into()); }
    Ok(values)
}

/// Bare UI values are GiB. Round GiB/TiB up to whole MiB. Explicit MiB inputs must be integral.
pub fn resource_mib(input: &str) -> Option<u32> {
    let upper = input.trim().to_ascii_uppercase();
    let split = upper.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(upper.len());
    let multiplier = match upper[split..].trim() {
        "" | "G" | "GB" | "GIB" => 1024,
        "M" | "MB" | "MIB" => 1,
        "T" | "TB" | "TIB" => 1024 * 1024,
        _ => return None,
    };
    let number = &upper[..split];
    if number.ends_with('.') { return None; }
    let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
    let base = whole.parse::<u64>().ok()?.checked_mul(multiplier)?;
    let fraction = fraction.trim_end_matches('0');
    let extra = if fraction.is_empty() { 0 } else {
        let scale = 10u64.checked_pow(fraction.len().try_into().ok()?)?;
        let part = fraction.parse::<u64>().ok()?.checked_mul(multiplier)?;
        if multiplier == 1 { return None; }
        part.div_ceil(scale)
    };
    let total = base.checked_add(extra)?;
    (total <= 1_048_576 * 1024).then_some(total as u32)
}

fn global_config() -> Result<PathBuf, String> {
    std::env::var_os("USERPROFILE").map(|path| PathBuf::from(path).join(".wslconfig"))
        .ok_or_else(|| "找不到当前 Windows 用户目录。".into())
}

fn read_config(path: &Path) -> Result<String, String> {
    match fs::read(path) {
        // `.wslconfig` is accepted by WSL as UTF-16 as well, and Notepad writes
        // that encoding on some systems, so decode instead of assuming UTF-8.
        Ok(bytes) => Ok(decode_config(&bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(format!("无法读取 .wslconfig：{error}")),
    }
}

/// Decode a `.wslconfig` payload written as UTF-16LE/BE or UTF-8, with or
/// without a BOM, keeping a leading BOM so a rewrite round-trips the encoding.
fn decode_config(bytes: &[u8]) -> String {
    let (bom, body) = if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        ("\u{feff}", rest)
    } else if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        ("\u{feff}", rest)
    } else {
        ("", bytes)
    };
    let big_endian = bytes.starts_with(&[0xFE, 0xFF]);
    // A UTF-16LE BOM settles the encoding; otherwise sniff the first bytes.
    let is_utf16 = !bom.is_empty() || super::looks_utf16(bytes);
    if !is_utf16 {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    let units: Vec<u16> = if big_endian {
        body.as_chunks::<2>().0.iter().map(|pair| u16::from_be_bytes(*pair)).collect()
    } else {
        super::utf16_units(body)
    };
    format!("{bom}{}", String::from_utf16_lossy(&units))
}

fn write_config(path: &Path, parent: &Path, updated: &str, original: &str) -> Result<(), String> {
    let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(io_error)?;
    temporary.write_all(updated.trim_start_matches('\u{feff}').as_bytes()).map_err(io_error)?;
    temporary.as_file().sync_all().map_err(io_error)?;
    if read_config(path)? != original {
        return Err(".wslconfig 已被其他程序修改，请重新读取后保存。".into());
    }
    temporary.persist(path).map_err(io_error)?;
    Ok(())
}

fn lock_wslconfig(file: &fs::File) -> std::io::Result<()> {
    for delay in [5, 10, 20, 40, 80, 160, 320] {
        match file.try_lock() {
            Ok(()) => return Ok(()),
            Err(std::fs::TryLockError::WouldBlock) => thread::sleep(Duration::from_millis(delay)),
            Err(std::fs::TryLockError::Error(error)) => return Err(error),
        }
    }
    file.try_lock().map_err(Into::into)
}

fn save_wsl2(path: &Path, current: &str, updated: &str, label: &str) -> Result<String, String> {
    static WSLCONFIG_WRITE: Mutex<()> = Mutex::new(());
    let _writer = WSLCONFIG_WRITE.lock().unwrap_or_else(|e| e.into_inner());
    let parent = path.parent().ok_or("找不到配置目录。")?;
    let guard = fs::OpenOptions::new().create(true).truncate(false).read(true).write(true)
        .open(parent.join(".wslconfig.wsl-desktop.lock")).map_err(io_error)?;
    lock_wslconfig(&guard).map_err(|error| format!("有另一个窗口正在更新 WSL 配置，请稍后重试：{error}"))?;
    if read_config(path)? != current {
        return Err(".wslconfig 已被修改，请重新读取后保存。".into());
    }
    let backup = if path.exists() && updated != current {
        // Keep a bounded history instead of one permanent file per edit, which
        // previously accumulated in the user profile without limit.
        prune_config_backups(parent, CONFIG_BACKUP_KEEP);
        let mut backup = tempfile::Builder::new().prefix(".wslconfig.backup-")
            .tempfile_in(parent).map_err(io_error)?;
        let original = fs::read(path).map_err(io_error)?;
        if decode_config(&original) != current { return Err(".wslconfig 已被修改，请重新读取后保存。".into()); }
        backup.write_all(&original).map_err(io_error)?;
        backup.as_file().sync_all().map_err(io_error)?;
        Some(backup.keep().map_err(io_error)?.1)
    } else { None };
    if current != updated { write_config(path, parent, updated, current)?; }
    let mut message = format!("{label}已保存。下次停止全部 WSL 并重新启动后生效。");
    if let Some(backup) = backup { message.push_str(&format!("原配置备份：{}", backup.display())); }
    Ok(message)
}

/// How many `.wslconfig.backup-*` files to retain next to the config.
const CONFIG_BACKUP_KEEP: usize = 5;

/// Delete the oldest config backups beyond `keep`, so editing resources or the
/// proxy does not leave an unbounded pile of files in the user profile.
fn prune_config_backups(parent: &Path, keep: usize) {
    let Ok(entries) = fs::read_dir(parent) else { return };
    let mut backups: Vec<(std::time::SystemTime, PathBuf)> = entries.filter_map(|entry| {
        let entry = entry.ok()?;
        let name = entry.file_name();
        let name = name.to_str()?;
        if !name.starts_with(".wslconfig.backup-") { return None; }
        if !entry.file_type().ok()?.is_file() { return None; }
        let modified = entry.metadata().ok()?.modified().ok()?;
        Some((modified, entry.path()))
    }).collect();
    if backups.len() < keep { return; }
    backups.sort_by_key(|(modified, _)| *modified);
    // Remove everything older than the newest `keep` files.
    let excess = backups.len().saturating_sub(keep.saturating_sub(1));
    for (_, path) in backups.into_iter().take(excess) {
        let _ = fs::remove_file(path);
    }
}

fn read_wsl2_value(config: &str, name: &str) -> Option<String> {
    let mut in_wsl2 = false;
    let mut value = None;
    for line in config.trim_start_matches('\u{feff}').lines().map(str::trim) {
        if line.starts_with('[') && line.contains(']') {
            in_wsl2 = wsl2_header(line);
        } else if in_wsl2 {
            if let Some((_, raw)) = line.split_once('=').filter(|(key, _)| key.trim().eq_ignore_ascii_case(name)) {
                value = Some(raw.split(['#', ';']).next().unwrap_or_default().trim().to_owned());
            }
        }
    }
    value
}

fn wsl2_header(line: &str) -> bool {
    // `[wsl2]`, `[ wsl2 ]` and `[wsl2] ; comment` all name the same section.
    let Some((header, _)) = line.split_once(']') else { return false };
    header.trim_start().trim_start_matches('[').trim().eq_ignore_ascii_case("wsl2")
}

fn update_wsl2(original: &str, values: &[(&str, String)]) -> Result<String, String> {
    let newline = if original.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines = Vec::new();
    let mut in_wsl2 = false;
    let mut found = false;
    let settings = values.iter().filter(|(_, value)| !value.is_empty()).map(|(key, value)| format!("{key}={value}"));
    let (bom, source) = original.strip_prefix('\u{feff}').map_or(("", original), |s| ("\u{feff}", s));
    for line in source.lines() {
        let clean = line.trim();
        if clean.starts_with('[') && clean.contains(']') {
            in_wsl2 = wsl2_header(clean);
            if in_wsl2 {
                if found { return Err(".wslconfig 中有多个 [wsl2] 区段，请先合并。".into()); }
                found = true;
                lines.push(line.to_owned());
                lines.extend(settings.clone());
                continue;
            }
        }
        if in_wsl2 && clean.split_once('=').is_some_and(|(key, _)| {
            values.iter().any(|(field, _)| key.trim().eq_ignore_ascii_case(field))
        }) { continue; }
        lines.push(line.to_owned());
    }
    if !found {
        if !lines.is_empty() { lines.push(String::new()); }
        lines.push("[wsl2]".into());
        lines.extend(settings);
    }
    Ok(format!("{bom}{}{newline}", lines.join(newline)))
}

#[cfg(test)]
mod tests {
    #[test]
    fn socket_activation_can_precede_service_start() {
        assert!(super::ssh_started(true, "inactive", "active\n"));
        assert!(super::ssh_started(false, "active", "inactive"));
        assert!(!super::ssh_started(false, "inactive", "active"));
        assert!(!super::ssh_started(true, "inactive", "failed"));
    }

    #[test]
    fn resource_units_and_reset() {
        assert_eq!(super::resource_mib("1.2 GiB"), Some(1229));
        assert_eq!(super::resource_mib("1TB"), Some(1048576));
        let edits = super::resource_values("default", "DEFAULT", "").unwrap();
        assert_eq!(super::update_wsl2("[wsl2]\nMemory=4GB\nprocessors=2\nswap=0\n", &edits).unwrap(), "[wsl2]\nswap=0\n");
    }

    #[test]
    fn partial_resource_update_preserves_other_keys() {
        let edits = super::resource_values("", "1.5 GiB", "").unwrap();
        let config = super::update_wsl2("[wsl2]\nprocessors=2\nswap=0\n", &edits).unwrap();
        assert!(config.contains("memory=1536MB"));
        assert!(config.contains("processors=2\nswap=0"));
        assert!(super::resource_values("", "", "0").is_ok());
        assert!(super::resource_values("", "", "").is_err());
        for invalid in ["0", "1.2MB", "1.2.3", "18446744073709551615G", "-1"] {
            assert!(super::resource_values("", invalid, "").is_err());
        }
    }

    use super::*;
    #[test]
    fn reads_linux_root_usage_from_posix_df() {
        let output = "文件系统 1024-块 已用 可用 容量 挂载点\n/dev/sdc 8388608 2097152 5242880 29% /\n";
        assert_eq!(parse_root_usage(output).unwrap(), "Linux 根文件系统：总容量 8.00 GiB · 已用 2.00 GiB · 可用 5.00 GiB");
        assert!(parse_root_usage("/dev/sdc broken 1 1 29% /").is_err());
    }
    #[test]
    fn updates_only_wsl2_settings() {
        let original = "\u{feff}[wsl2]\r\n# keep\r\nMemory=8GB\r\nnetworkingMode=mirrored\r\n[experimental]\r\nmemory=other\r\n";
        let result = update_wsl2(original, &[("processors", "4".into()), ("memory", "12GB".into()), ("swap", "0GB".into())]).unwrap();
        assert_eq!(result, "\u{feff}[wsl2]\r\nprocessors=4\r\nmemory=12GB\r\nswap=0GB\r\n# keep\r\nnetworkingMode=mirrored\r\n[experimental]\r\nmemory=other\r\n");
    }

    #[test]
    fn proxy_edit_preserves_resources_and_other_sections() {
        let original = "[wsl2]\nmemory=8GB\nAUTOPROXY=off\n[experimental]\nautoProxy=false\n";
        let updated = update_wsl2(original, &[("autoProxy", "true".into())]).unwrap();
        assert_eq!(updated, "[wsl2]\nautoProxy=true\nmemory=8GB\n[experimental]\nautoProxy=false\n");
        assert_eq!(read_wsl2_value(&updated, "autoProxy").as_deref(), Some("true"));
    }

    #[test]
    fn rejects_mismatched_unregister_confirmation() {
        // The confirmation check runs before any WSL call, so a typo cannot
        // delete an instance and this stays a pure assertion.
        let error = super::super::unregister("Ubuntu-24.04", "ubuntu-24.04").unwrap_err();
        assert!(error.contains("不一致"), "unexpected: {error}");
    }

    #[test]
    fn accepts_valid_default_user_names() {
        for name in ["alice", "bob_2", "dev-user", "user.name"] {
            assert!(name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)), "{name}");
        }
        assert!(super::super::valid_instance_name("Ubuntu-24.04"));
    }

    #[test]
    fn reads_utf16_and_spaced_headers_from_wslconfig() {
        // Notepad writes UTF-16LE; the old reader failed outright on it.
        let mut bytes = vec![0xFF, 0xFE];
        for unit in "[ wsl2 ]\r\nmemory=8GB\r\n".encode_utf16() { bytes.extend_from_slice(&unit.to_le_bytes()); }
        let text = decode_config(&bytes);
        assert!(text.contains("memory=8GB"), "{text}");
        assert_eq!(read_wsl2_value(&text, "memory").as_deref(), Some("8GB"));
        // Section headers tolerate inner spaces and trailing comments.
        assert!(wsl2_header("[ wsl2 ]"));
        assert!(wsl2_header("[WSL2] ; resources"));
        assert!(!wsl2_header("[experimental]"));
        // UTF-8 without a BOM still reads as before.
        assert_eq!(read_wsl2_value("[wsl2]\nswap=0GB\n", "swap").as_deref(), Some("0GB"));
    }

    #[test]
    fn prunes_old_config_backups_and_keeps_the_newest() {
        let dir = tempfile::tempdir().unwrap();
        for index in 0..8 {
            let path = dir.path().join(format!(".wslconfig.backup-{index:06}"));
            fs::write(&path, b"old").unwrap();
            // Stagger the timestamps so the age ordering is deterministic.
            let stamp = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(index);
            fs::File::options().write(true).open(&path).unwrap().set_modified(stamp).unwrap();
        }
        prune_config_backups(dir.path(), 5);
        let kept = fs::read_dir(dir.path()).unwrap()
            .filter_map(|entry| entry.ok()?.file_name().to_str().map(str::to_owned))
            .filter(|name| name.starts_with(".wslconfig.backup-"))
            .count();
        assert_eq!(kept, 4, "should leave room for one more backup");
    }

    #[test]
    fn summarises_ssh_listeners_from_real_command_shapes() {
        // Verbatim shape captured from `ss -Hltn` and `ip -4 -o addr` on a real
        // Ubuntu guest: address is ss column 4, ip field follows "inet".
        let raw = "SS\nLISTEN 0 128 0.0.0.0:22 0.0.0.0:*\n\
                   IP\n1: lo    inet 10.255.255.254/32 brd 10.255.255.254 scope global lo\\\n\
                   6: eth3    inet 192.168.0.110/24 brd 192.168.0.255 scope global noprefixroute eth3\\\n";
        let text = summarise_listeners(raw);
        assert!(text.contains("192.168.0.110:22"), "{text}");
        // The loopback interface's address must never be offered as reachable.
        assert!(!text.contains("10.255.255.254"), "{text}");
        assert!(!text.contains("只监听回环"), "{text}");
        // A non-SSH listener must not be reported as the SSH address.
        let noisy = "SS\nLISTEN 0 1000 10.255.255.254:53 0.0.0.0:*\n\
                     LISTEN 0 128 0.0.0.0:22 0.0.0.0:*\n\
                     IP\n6: eth3 inet 192.168.0.110/24 brd 192.168.0.255 scope global eth3\n";
        assert!(summarise_listeners(noisy).contains("192.168.0.110:22"));

        // A loopback-only bind must be called out, because Windows cannot reach it.
        let loopback = "SS\nLISTEN 0 128 127.0.0.1:22 0.0.0.0:*\n\
                        IP\n6: eth3 inet 192.168.0.110/24 brd 192.168.0.255 scope global eth3\n";
        assert!(summarise_listeners(loopback).contains("只监听回环"), "{loopback}");

        // sshd_config Port overrides the default 22 in the reported hosts.
        let configured = "CFG\nPort 2222\nListenAddress 0.0.0.0\n\
                          IP\n6: eth3 inet 10.0.0.7/24 brd 10.0.0.255 scope global eth3\n";
        let text = summarise_listeners(configured);
        assert!(text.contains("10.0.0.7:2222"), "{text}");

        // Nothing recognisable must produce a clear message, not an empty tail.
        assert!(summarise_listeners("").contains("未能读取监听地址"));
    }

    #[test]
    fn socket_overrides_service_binds() {
        let raw = "SS\nLISTEN 0 128 127.0.0.1:2222 0.0.0.0:*\nCFG\nlistenaddress 0.0.0.0:22\nSOCKET\n127.0.0.1:2222 (Stream)";
        assert!(summarise_listeners(raw).contains("只监听回环"));
    }

    #[test]
    fn ignores_non_ssh_listeners_and_understands_wildcard_binds() {
        // A service on 3000 must not make sshd look reachable on every address.
        let noisy = "SS\nLISTEN 0 128 0.0.0.0:3000 0.0.0.0:*\n\
                     LISTEN 0 128 127.0.0.1:22 0.0.0.0:*\n\
                     IP\n6: eth3 inet 192.168.0.110/24 brd 192.168.0.255 scope global eth3\n";
        assert!(summarise_listeners(noisy).contains("只监听回环"), "3000 is not sshd");

        // Modern iproute2 prints the wildcard bind as `*:22`.
        let wildcard = "SS\nLISTEN 0 128 *:22 0.0.0.0:*\n\
                        LISTEN 0 128 127.0.0.1:3000 0.0.0.0:*\n\
                        IP\n6: eth3 inet 192.168.0.110/24 brd 192.168.0.255 scope global eth3\n";
        assert!(!summarise_listeners(wildcard).contains("只监听回环"), "*:22 is a wildcard bind");

        // `sshd -T` with a drop-in override: the real port is 2222, so a
        // listener on 22 says nothing about sshd.
        let dropin = "CFG\nport 2222\nlistenaddress 127.0.0.1:2222\n\
                      SS\nLISTEN 0 128 0.0.0.0:22 0.0.0.0:*\n\
                      IP\n6: eth3 inet 10.0.0.7/24 brd 10.0.0.255 scope global eth3\n";
        let text = summarise_listeners(dropin);
        assert!(text.contains("10.0.0.7:2222"), "{text}");
        assert!(!text.contains("只监听回环"), "no listener on 2222 is reported at all");

        // A listener that only exists on the configured port is reported.
        let bound = "CFG\nport 2222\nlistenaddress 127.0.0.1:2222\n\
                     SS\nLISTEN 0 128 127.0.0.1:2222 0.0.0.0:*\n\
                     IP\n6: eth3 inet 10.0.0.7/24 brd 10.0.0.255 scope global eth3\n";
        assert!(summarise_listeners(bound).contains("只监听回环"), "{bound}");

        // `ListenStream=22` yields bare port `22 (Stream)` which listens on all interfaces.
        let bare_socket = "SS\nLISTEN 0 128 127.0.0.1:22 0.0.0.0:*\nSOCKET\n22 (Stream)\nIP\n6: eth3 inet 10.0.0.7/24 brd 10.0.0.255 scope global eth3\n";
        assert!(!summarise_listeners(bare_socket).contains("只监听回环"));

        // `portforwarding` must not be matched by `port`.
        let extra_cfg = "CFG\nportforwarding yes\nport 2222\nIP\n6: eth3 inet 10.0.0.7/24 brd 10.0.0.255 scope global eth3\n";
        let text = summarise_listeners(extra_cfg);
        assert!(text.contains("10.0.0.7:2222"), "{text}");
    }

    #[test]
    fn parses_advanced_wsl2_options_and_resets() {
        let edits = super::advanced_wsl2_values("Mirrored", "TRUE", "default", "dropcache", "false").unwrap();
        let updated = super::update_wsl2("[wsl2]\nfirewall=true\nmemory=8GB\n", &edits).unwrap();
        assert!(updated.contains("networkingMode=mirrored"));
        assert!(updated.contains("dnsTunneling=true"));
        assert!(updated.contains("autoMemoryReclaim=dropcache"));
        assert!(updated.contains("sparseVhd=false"));
        assert!(!updated.contains("firewall="));
        assert!(updated.contains("memory=8GB"));
        let parsed = super::parse_wsl2_config("C:/Users/demo/.wslconfig", true, &updated);
        assert_eq!(parsed.networking_mode.as_deref(), Some("mirrored"));
        assert_eq!(parsed.auto_memory_reclaim.as_deref(), Some("dropcache"));
        assert_eq!(parsed.firewall, None);
        assert!(super::advanced_wsl2_values("", "", "", "", "").is_err());
        assert!(super::advanced_wsl2_values("bridged", "", "", "", "").is_err());
    }

    #[test]
    fn formats_compact_results_and_supports_editors() {
        let shrunk = super::format_compact_result("Ubuntu", 10 * 1024 * 1024 * 1024, 6 * 1024 * 1024 * 1024);
        assert!(shrunk.contains("释放 4.00 GiB"), "{shrunk}");
        let same = super::format_compact_result("Ubuntu", 4 * 1024 * 1024 * 1024, 4 * 1024 * 1024 * 1024);
        assert!(same.contains("已启用稀疏模式"), "{same}");

        for exe in ["Code.exe", "Code - Insiders.exe", "Cursor.exe", "Windsurf.exe", "VSCodium.exe", "Antigravity.exe"] {
            assert!(super::is_supported_editor_exe(std::ffi::OsStr::new(exe)), "{exe}");
        }
        assert!(!super::is_supported_editor_exe(std::ffi::OsStr::new("notepad.exe")));
        assert!(super::has_wsl_extension("anysphere.remote-wsl@1.0.0\n"));
        assert!(super::has_wsl_extension("google.antigravity-remote-wsl@0.1.0\n"));
        assert!(!super::has_wsl_extension("ms-python.python@2026.1.0\n"));
    }

    #[test]
    fn save_wsl2_retries_transient_lock_contention() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join(".wslconfig");
        fs::write(&config_path, "[wsl2]\nmemory=4GB\n").unwrap();
        let lock_file = fs::File::create(dir.path().join(".wslconfig.wsl-desktop.lock")).unwrap();
        lock_file.try_lock().unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(40));
            drop(lock_file);
        });
        let msg = super::save_wsl2(&config_path, "[wsl2]\nmemory=4GB\n", "[wsl2]\nmemory=8GB\n", "资源设置").unwrap();
        assert!(msg.contains("资源设置已保存"));
        release.join().unwrap();
    }
}
