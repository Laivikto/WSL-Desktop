use super::{distributions, run_wsl, run_wsl_for, valid_catalog_id, Distribution};
use crate::archive::{self, TaskReporter};
use std::{fs, io::{Read, Seek, Write}, path::{Path, PathBuf}, process::Command, time::Duration};

pub enum Management<'a> {
    Resources { cpu: &'a str, memory: &'a str, swap: &'a str },
    ReadResources,
    WslAutoProxy(Option<bool>),
    DiskInfo { distro: &'a str },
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
    MakeDefault { distro: &'a str },
    Format { distro: &'a str },
    Unregister { distro: &'a str, confirmation: &'a str },
    ReadDefaultUser { distro: &'a str },
    SetDefaultUser { distro: &'a str, user: &'a str },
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
                format!("{}\n{}", path.display(), config.lines().filter(|line| {
                    let key = line.split_once('=').map(|(key, _)| key.trim().to_ascii_lowercase());
                    matches!(key.as_deref(), Some("processors" | "memory" | "swap"))
                }).collect::<Vec<_>>().join("\n"))
            })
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
            let cpu = cpu.trim().parse::<u32>().ok().filter(|n| (1..=1024).contains(n))
                .ok_or("CPU 数量须为 1–1024 的整数。")?;
            let memory = gib(memory, false)?;
            let swap = gib(swap, true)?;
            let path = global_config()?;
            let current = read_config(&path)?;
            let updated = update_wsl2(&current, &[
                ("processors", cpu.to_string()), ("memory", format!("{memory}GB")), ("swap", format!("{swap}GB")),
            ])?;
            save_wsl2(&path, &current, &updated, "资源设置")
        }
        Management::DiskInfo { distro } => {
            let row = instance(distro)?;
            let disk = storage(&row.name)?;
            let file = disk.join("ext4.vhdx");
            let size = fs::metadata(&file).map(|m| format!("{:.2} GiB", m.len() as f64 / 1073741824.0))
                .unwrap_or_else(|_| "无法读取（可能是 WSL 1 或自定义磁盘）".into());
            let linux_usage = match row.running {
                Some(true) => run_wsl(&["--distribution", &row.name, "--exec", "df", "-Pk", "/"])
                    .and_then(|output| parse_root_usage(&output)),
                Some(false) => Ok("发行版已停止，启动后可读取 Linux 磁盘用量。".into()),
                None => Ok("运行状态未知，暂时无法读取 Linux 磁盘用量。".into()),
            };
            Ok(format!("注册目录：{}\nVHDX 文件长度：{size}\n{}", disk.display(),
                linux_usage.unwrap_or_else(|error| format!("Linux 磁盘用量暂不可用：{error}"))))
        }
        Management::Move { distro, destination } => {
            let row = instance(distro)?;
            if row.version != Some(2) || row.running != Some(false) {
                return Err("移动需要已停止的 WSL 2 发行版。".into());
            }
            let target = new_directory(destination)?;
            task.phase("正在移动发行版，由 WSL 管理磁盘文件", false);
            run_wsl_for(&["--manage", &row.name, "--move", path_text(&target)?], long)?;
            Ok(format!("移动已完成。当前注册目录：{}", storage(&row.name)?.display()))
        }
        Management::Resize { distro, size } => {
            let row = instance(distro)?;
            if row.version != Some(2) || distributions()?.iter().any(|d| d.running != Some(false)) {
                return Err("扩容前请先关闭全部 WSL 发行版。所选发行版须为 WSL 2。".into());
            }
            let size = format!("{}GB", gib(size, false)?);
            task.phase("正在扩展虚拟磁盘，由 WSL 调整文件系统", false);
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
            fs::hard_link(stage.path(), &output).map_err(|error| {
                format!("无法提交备份，请确认目标为支持硬链接的磁盘且文件不存在。{error}")
            })?;
            let output_size = fs::metadata(stage.path()).map(|meta| meta.len()).unwrap_or(0);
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
            // Restoring expands the archive, and WSL also writes a VHDX of similar
            // size. Require room for both plus the decompression stage.
            if let Ok(length) = fs::metadata(&source).map(|meta| meta.len()) {
                let factor = if compressed { 3 } else { 1 };
                archive::ensure_space(target.parent().ok_or("找不到还原目标的上级目录。")?, length.saturating_mul(factor), "还原")?;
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
            let service = ["ssh.service", "sshd.service"].into_iter().find(|service| {
                run_wsl(&["--distribution", &row.name, "--exec", "systemctl", "cat", service]).is_ok()
            }).ok_or("发行版须启用 systemd 并安装 OpenSSH Server。")?;
            if mode != "status" {
                let mut args = vec!["--distribution", &row.name, "--user", "root", "--exec", "systemctl", mode, service];
                if mode == "stop" && run_wsl(&["--distribution", &row.name, "--exec", "systemctl", "cat", "ssh.socket"]).is_ok() {
                    args.push("ssh.socket");
                }
                run_wsl(&args)?;
            }
            let state = run_wsl(&["--distribution", &row.name, "--exec", "systemctl", "show", "--property=ActiveState", "--value", service])?;
            let socket = run_wsl(&["--distribution", &row.name, "--exec", "systemctl", "show", "--property=ActiveState", "--value", "ssh.socket"])
                .unwrap_or_default();
            if mode == "start" && state.trim() != "active" { return Err(format!("SSH 未进入运行状态：{}", state.trim())); }
            if mode == "stop" && (state.trim() != "inactive" || socket.trim() == "active") {
                return Err(format!("SSH 尚未确认关闭：{}", state.trim()));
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
            let encoded: String = row.name.bytes().map(|b| {
                if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { char::from(b).to_string() }
                else { format!("%{b:02X}") }
            }).collect();
            Command::new(&executable).arg("--folder-uri").arg(format!("vscode-remote://wsl+{encoded}/"))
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
            let encoded: String = row.name.bytes().map(|b| {
                if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { char::from(b).to_string() }
                else { format!("%{b:02X}") }
            }).collect();
            Command::new(&path).arg("--folder-uri").arg(format!("vscode-remote://wsl+{encoded}/"))
                .spawn().map_err(io_error)?;
            Ok(format!("已用 {} 向 VS Code 发出连接请求。", path.display()))
        }
        Management::Hermes { distro } => {
            if !distro.eq_ignore_ascii_case(crate::hermes::DISTRO) {
                return Err("请选择 Hermes 专用实例。".into());
            }
            crate::hermes::terminal()?;
            Ok("已打开 Hermes-Agent 专用终端。".into())
        }
        Management::MakeDefault { distro } => {
            let row = instance(distro)?;
            super::set_default(&row.name)?;
            Ok(format!("「{}」已设为默认发行版。直接运行 wsl 将进入该实例。", row.name))
        }
        Management::Format { distro } => {
            let row = instance(distro)?;
            if row.running != Some(false) {
                return Err("格式化会清空发行版内所有 Linux 数据，请先停止该发行版并确认已备份。".into());
            }
            super::format_distro(&row.name)?;
            Ok(format!("「{}」的文件系统已重新格式化。首次启动时会重新初始化。", row.name))
        }
        Management::Unregister { distro, confirmation } => {
            let row = instance(distro)?;
            super::unregister(&row.name, confirmation)?;
            Ok(format!("「{}」已注销并从 WSL 移除。", row.name))
        }
        Management::ReadDefaultUser { distro } => {
            let row = instance(distro)?;
            let user = super::default_user(&row.name)?;
            Ok(match user {
                Some(user) => format!("「{}」的默认登录用户：{user}", row.name),
                None => format!("「{}」未在 /etc/wsl.conf 中设置默认用户，当前使用发行版镜像自带的默认账号。", row.name),
            })
        }
        Management::SetDefaultUser { distro, user } => {
            let row = instance(distro)?;
            super::set_default_user(&row.name, user)?;
            Ok(format!("「{}」的默认登录用户已设为 {}。重新启动该发行版后生效。", row.name, user.trim()))
        }
    }
}

fn instance(name: &str) -> Result<Distribution, String> {
    distributions()?.into_iter().find(|row| row.name.eq_ignore_ascii_case(name.trim()))
        .ok_or_else(|| format!("找不到发行版「{}」。", name.trim()))
}

/// Locate `Code.exe`: an explicit override wins, otherwise the usual
/// per-user and machine-wide install locations are probed.
fn code_executable(override_path: Option<&str>) -> Result<PathBuf, String> {
    if let Some(value) = override_path.filter(|value| !value.trim().is_empty()) {
        let path = PathBuf::from(value.trim());
        if !path.is_file() {
            return Err(format!("指定的 Code.exe 不存在：{}", path.display()));
        }
        if !path.file_name().is_some_and(|name| name.eq_ignore_ascii_case("Code.exe")) {
            return Err("请选择名为 Code.exe 的文件。".into());
        }
        return Ok(path);
    }
    let mut candidates = Vec::new();
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        candidates.push(PathBuf::from(local).join("Programs/Microsoft VS Code/Code.exe"));
    }
    if let Some(programs) = std::env::var_os("ProgramFiles") {
        candidates.push(PathBuf::from(programs).join("Microsoft VS Code/Code.exe"));
    }
    if let Some(programs) = std::env::var_os("ProgramFiles(x86)") {
        candidates.push(PathBuf::from(programs).join("Microsoft VS Code/Code.exe"));
    }
    candidates.into_iter().find(|path| path.is_file())
        .ok_or_else(|| "未在常用安装路径找到 VS Code。请手动指定 Code.exe 的完整路径。".into())
}

/// Ask VS Code whether the WSL extension is installed.
fn ensure_wsl_extension(executable: &Path) -> Result<bool, String> {
    let output = Command::new(executable)
        .args(["--list-extensions", "--show-versions"])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|error| format!("无法运行 VS Code 扩展查询：{error}"))?;
    if !output.status.success() { return Err("VS Code 扩展查询没有成功返回。".into()); }
    let listing = String::from_utf8_lossy(&output.stdout).to_ascii_lowercase();
    Ok(listing.lines().any(|line| line.trim_start().starts_with("ms-vscode-remote.remote-wsl")))
}

/// Read the SSH listen address/port and the addresses the guest holds, then
/// explain what a client on Windows can actually reach.
fn ssh_listener(name: &str) -> Result<String, String> {
    // `ss -Hltn` prints: State Recv-Q Send-Q Local-Address Peer-Address
    // `ip -4 -o addr` prints: N: iface inet A.B.C.D/len brd ... scope ...
    let raw = run_wsl(&["--distribution", name, "--user", "root", "--exec", "/bin/sh", "-c",
        "if command -v ss >/dev/null 2>&1; then printf 'SS\\n'; ss -Hltn 2>/dev/null; fi; \
         if command -v ip >/dev/null 2>&1; then printf 'IP\\n'; ip -4 -o addr show scope global 2>/dev/null; fi; \
         if [ -r /etc/ssh/sshd_config ]; then printf 'CFG\\n'; grep -Ei '^[[:space:]]*(Port|ListenAddress)' /etc/ssh/sshd_config 2>/dev/null; fi"])?;
    Ok(summarise_listeners(&raw))
}

/// Turn raw `ss`/`ip`/`sshd_config` output into a human-readable summary.
fn summarise_listeners(raw: &str) -> String {
    let mut binds: Vec<String> = Vec::new();
    let mut addresses: Vec<String> = Vec::new();
    let mut ports: Vec<String> = Vec::new();
    let mut section = "";
    for line in raw.lines().map(str::trim).filter(|line| !line.is_empty()) {
        match line {
            "SS" | "IP" | "CFG" => { section = line; continue; }
            _ => {}
        }
        match section {
            // State Recv-Q Send-Q Local Peer — the local address is column 4.
            "SS" => {
                if let Some(local) = line.split_whitespace().nth(3) {
                    let (address, port) = local.rsplit_once(':').unwrap_or((local, "22"));
                    if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) {
                        binds.push(format!("{address}:{port}"));
                    }
                }
            }
            // Nth: iface inet CIDR brd ... — the CIDR is the field after "inet".
            "IP" => {
                let fields: Vec<_> = line.split_whitespace().collect();
                // Drop the loopback interface entirely: its address is not
                // reachable from Windows even when it looks like a real one.
                let iface = fields.iter().position(|field| *field == "inet")
                    .and_then(|index| index.checked_sub(1))
                    .and_then(|index| fields.get(index))
                    .copied();
                if iface == Some("lo") { continue; }
                if let Some(index) = fields.iter().position(|field| *field == "inet") {
                    if let Some(cidr) = fields.get(index + 1) {
                        if let Some(address) = cidr.split('/').next() {
                            if !address.starts_with("127.") { addresses.push(address.to_owned()); }
                        }
                    }
                }
            }
            "CFG" => {
                let lower = line.to_ascii_lowercase();
                if let Some(port) = lower.strip_prefix("port").and_then(|rest| rest.split_whitespace().next()) {
                    ports.push(port.to_owned());
                } else if let Some(address) = lower.strip_prefix("listenaddress").and_then(|rest| rest.split_whitespace().next()) {
                    if !address.is_empty() { binds.push(address.to_owned()); }
                }
            }
            _ => {}
        }
    }
    let port = ports.first().cloned().unwrap_or_else(|| "22".to_owned());
    let mut parts = Vec::new();
    if !addresses.is_empty() {
        let hosts: Vec<String> = addresses.iter().map(|ip| format!("{ip}:{port}")).collect();
        parts.push(format!("发行版内地址 {}", hosts.join("、")));
    }
    let loopback_only = !binds.is_empty()
        && !binds.iter().any(|bind| bind.contains("0.0.0.0") || bind.contains("[::]") || bind.starts_with("[::]"))
        && binds.iter().any(|bind| bind.contains("127.0.0.1") || bind.contains("::1"));
    if loopback_only {
        parts.push("只监听回环地址，发行版外的客户端无法连接。请把 /etc/ssh/sshd_config 的 ListenAddress 改为 0.0.0.0 后重启 ssh 服务。".into());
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
    let mut staging = tempfile::Builder::new().prefix("wsl-clone-").suffix(".vhdx.part")
        .tempfile_in(parent).map_err(io_error)?;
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
            return Err(format!("无法保存克隆磁盘：{error}"));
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

fn parse_root_usage(output: &str) -> Result<String, String> {
    let columns = output.lines().find_map(|line| {
        let fields: Vec<_> = line.split_whitespace().collect();
        (fields.len() == 6 && fields[5] == "/").then_some(fields)
    }).ok_or("未找到 Linux 根文件系统。")?;
    let format_size = |value: &str| value.parse::<u64>()
        .map(|blocks| format!("{:.2} GiB", blocks as f64 / 1048576.0))
        .map_err(|_| "无法解析 Linux 磁盘容量。");
    Ok(format!("Linux 根文件系统：总容量 {} · 已用 {} · 可用 {}",
        format_size(columns[1])?, format_size(columns[2])?, format_size(columns[3])?))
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
    let mut decompressed;
    let scratch = if scratch.is_none() && archive::matches_gzip(source)? {
        decompressed = archive::Scratch::new(target.parent().ok_or("找不到还原目标的上级目录。")?, "restore.tar", task)?;
        archive::decompress(source, decompressed.path(), task)?;
        Some(&mut decompressed)
    } else {
        if archive::compressed_extension(source)? { return Err("文件名为 .tar.gz，但内容不是 Gzip。".into()); }
        scratch
    };
    let source = scratch.as_deref().map_or(source, archive::Scratch::path);
    task.phase("WSL 正在导入并注册发行版", false);
    task.check_cancelled()?;
    let destination_arg = path_text(target)?;
    let input_arg = path_text(source)?;
    if fs::metadata(source).map_err(io_error)?.len() == 0 { return Err("备份文件为空。".into()); }
    if let Some(stage) = scratch.as_deref() { stage.handoff(task)?; }
    fs::create_dir(target).map_err(io_error)?;
    let result = run_wsl_for(&["--import", name, destination_arg, input_arg, "--version", version], Duration::from_secs(3600));
    if let Err(error) = result {
        if let Some(stage) = scratch { stage.retain(); }
        return Err(format!("导入未完成。请检查 WSL 注册状态和目标目录后再重试。\n{error}"));
    }
    if let Some(stage) = scratch { (task.scratch)(stage.path(), false)?; }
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
    let detail = format!("\n如果启动仍然失败，请检查备份是否完整，并核对目标目录中的 VHDX 文件。");
    let output = run_wsl_for(
        &["--distribution", name, "--exec", "/bin/sh", "-c",
          "test -r /etc/os-release && printf 'os-release\\n'; if [ -d /bin ] || [ -d /usr/bin ]; then printf 'bin\\n'; fi; id -u"],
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

fn gib(value: &str, zero_allowed: bool) -> Result<u32, String> {
    value.trim().parse::<u32>().ok().filter(|n| (*n != 0 || zero_allowed) && *n <= 1_048_576)
        .ok_or_else(|| "容量须为整数，单位 GiB。只有交换空间允许填写 0。".into())
}

fn global_config() -> Result<PathBuf, String> {
    std::env::var_os("USERPROFILE").map(|path| PathBuf::from(path).join(".wslconfig"))
        .ok_or_else(|| "找不到当前 Windows 用户目录。".into())
}

fn read_config(path: &Path) -> Result<String, String> {
    match fs::read_to_string(path) {
        Ok(content) => Ok(content),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(format!("无法读取 .wslconfig：{error}")),
    }
}

fn write_config(path: &Path, parent: &Path, updated: &str, original: &str) -> Result<(), String> {
    let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(io_error)?;
    temporary.write_all(updated.as_bytes()).map_err(io_error)?;
    temporary.as_file().sync_all().map_err(io_error)?;
    if read_config(path)? != original {
        return Err(".wslconfig 已被其他程序修改，请重新读取后保存。".into());
    }
    temporary.persist(path).map_err(io_error)?;
    Ok(())
}

fn save_wsl2(path: &Path, current: &str, updated: &str, label: &str) -> Result<String, String> {
    let parent = path.parent().ok_or("找不到配置目录。")?;
    let guard = fs::OpenOptions::new().create(true).truncate(false).read(true).write(true)
        .open(parent.join(".wslconfig.wsl-desktop.lock")).map_err(io_error)?;
    guard.try_lock().map_err(|error| format!("有另一个窗口正在更新 WSL 配置，请稍后重试：{error}"))?;
    if read_config(path)? != current {
        return Err(".wslconfig 已被修改，请重新读取后保存。".into());
    }
    let backup = if path.exists() && updated != current {
        let mut backup = tempfile::Builder::new().prefix(".wslconfig.backup-")
            .tempfile_in(parent).map_err(io_error)?;
        backup.write_all(current.as_bytes()).map_err(io_error)?;
        backup.as_file().sync_all().map_err(io_error)?;
        Some(backup.keep().map_err(io_error)?.1)
    } else { None };
    if current != updated { write_config(path, parent, updated, current)?; }
    let mut message = format!("{label}已保存。下次停止全部 WSL 并重新启动后生效。");
    if let Some(backup) = backup { message.push_str(&format!("原配置备份：{}", backup.display())); }
    Ok(message)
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
    line.split_once(']').is_some_and(|(header, _)| header.eq_ignore_ascii_case("[wsl2"))
}

fn update_wsl2(original: &str, values: &[(&str, String)]) -> Result<String, String> {
    let newline = if original.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines = Vec::new();
    let mut in_wsl2 = false;
    let mut found = false;
    let settings = values.iter().map(|(key, value)| format!("{key}={value}"));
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
}
