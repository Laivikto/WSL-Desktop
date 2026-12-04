use std::{io::Read, path::PathBuf, process::{Command, Stdio}, thread, time::{Duration, Instant}};

mod management;
mod managed_child;
pub use managed_child::ManagedChild;
mod archive;
pub mod hermes;
pub use archive::{TaskProgress, TaskReporter};
pub use management::{manage, Management};

#[derive(Debug, PartialEq, Eq)]
pub struct Distribution {
    pub name: String,
    pub version: Option<u8>,
    pub running: Option<bool>,
    pub default: bool,
    pub base_path: Option<String>,
    /// VHDX file length on Windows, distinct from Linux filesystem capacity.
    pub vhdx_bytes: Option<u64>,
}

/// Result of inspecting a distribution's `/etc/os-release`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DistroSystem {
    /// Stable OS identifier, e.g. `ubuntu`, `debian`, `fedora`.
    pub id: String,
    /// Human-readable name, e.g. `Ubuntu 24.04.1 LTS`.
    pub pretty_name: String,
}

#[derive(Clone, Copy)]
pub enum Action {
    Start,
    Install,
    OpenTerminal,
    Stop,
    Shutdown,
    Restart,
    OpenFiles,
}

/// Install an online distribution, optionally at a chosen location.
///
/// `wsl --install --location` needs a directory that does not exist yet, which
/// matches how WSL itself creates the registration folder.
pub fn install_online(name: &str, location: Option<&str>) -> Result<(), String> {
    install_online_with_progress(name, location, &|_| {})
}

/// Install an online distribution, reporting progress lines as they arrive.
///
/// The callback receives each parsed sample so the caller can update a progress
/// bar; it runs on the streaming thread, not the UI thread.
pub fn install_online_with_progress(
    name: &str,
    location: Option<&str>,
    on_progress: &dyn Fn(InstallProgress),
) -> Result<(), String> {
    install_online_cancellable(name, location, on_progress, &|| false)
}

/// Cancel the local WSL installer client. Registration may continue in WSL.
pub fn install_online_cancellable(
    name: &str,
    location: Option<&str>,
    on_progress: &dyn Fn(InstallProgress),
    is_cancelled: &dyn Fn() -> bool,
) -> Result<(), String> {
    if is_cancelled() { return Err("任务已取消，尚未启动 WSL 安装。".into()); }
    if !valid_catalog_id(name) { return Err("在线发行版名称无效。".into()); }
    let timeout = Duration::from_secs(1800);
    let mut arguments = vec!["--install", "--distribution", name, "--no-launch"];
    let mut chosen_location = None;
    if let Some(location) = location.map(str::trim).filter(|value| !value.is_empty()) {
        let path = PathBuf::from(location);
        if !path.is_absolute() { return Err("安装目录须为完整路径。".into()); }
        if path.exists() { return Err("安装目录已存在，请指定一个尚不存在的新目录。".into()); }
        let parent = path.parent().ok_or("无法确定安装目录的上级目录。")?;
        if !parent.is_dir() { return Err("安装目录的上一级目录不存在。".into()); }
        #[cfg(windows)]
        {
            // Fail before a long download rather than after it.
            if crate::archive::free_space(parent).is_ok_and(|available| available < 2 * 1024 * 1024 * 1024) {
                return Err("安装目录所在磁盘可用空间不足 2 GiB，请清理磁盘或更换位置。".into());
            }
        }
        arguments.push("--location");
        chosen_location = Some(location);
    }
    if let Some(location) = chosen_location { arguments.push(location); }
    if is_cancelled() { return Err("任务已取消，尚未启动 WSL 安装。".into()); }
    run_wsl_streaming(&arguments, timeout, &|line| on_progress(parse_install_progress(line)), is_cancelled)?;
    Ok(())
}

fn system_program(name: &str) -> PathBuf {
    #[cfg(windows)]
    {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        return PathBuf::from(root).join("System32").join(name);
    }
    #[cfg(not(windows))]
    PathBuf::from(name)
}

fn decode(bytes: &[u8]) -> String {
    let utf16 = bytes.starts_with(&[255, 254])
        || bytes.chunks_exact(2).take(64).filter(|pair| pair[1] == 0).count() >= 2;
    if utf16 {
        let bytes = bytes.strip_prefix(&[255, 254]).unwrap_or(bytes);
        let units: Vec<_> = bytes.chunks_exact(2).map(|p| u16::from_le_bytes([p[0], p[1]])).collect();
        return String::from_utf16_lossy(&units);
    }
    String::from_utf8_lossy(bytes.strip_prefix(&[239, 187, 191]).unwrap_or(bytes)).into_owned()
}

/// Run a WSL command while streaming its output, reporting progress as it goes.
///
/// `--install` prints a spinner and a percentage on stdout that changes in
/// place using carriage returns, so the stream is split on both `\r` and `\n`.
/// Each fragment is passed to `on_line`, which may report progress. The complete
/// output is still returned so the existing error classification keeps working.
fn run_wsl_streaming(
    args: &[&str],
    timeout: Duration,
    on_line: &dyn Fn(&str),
    is_cancelled: &dyn Fn() -> bool,
) -> Result<String, String> {
    run_wsl_streaming_inner(args, timeout, on_line, is_cancelled)
}

/// Stream a WSL command's output, calling `on_line` for each fragment.
///
/// The pipe is drained on a separate thread, but that thread only forwards
/// fragments through a channel. `on_line` is therefore invoked on *this* thread,
/// which keeps the callback free of `Send`/`Sync` requirements and lets callers
/// capture ordinary single-threaded state.
fn run_wsl_streaming_inner(
    args: &[&str],
    timeout: Duration,
    on_line: &dyn Fn(&str),
    is_cancelled: &dyn Fn() -> bool,
) -> Result<String, String> {
    let mut child = ManagedChild::spawn(&mut background_wsl(args)).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            "未找到 wsl.exe。请在 Windows 终端运行 wsl --status 检查 WSL 安装情况。".into()
        } else {
            format!("无法启动 wsl.exe：{error}")
        }
    })?;

    let stdout_pipe = child.take_stdout().unwrap();
    let stderr_pipe = child.take_stderr().unwrap();
    let (line_sender, line_receiver) = std::sync::mpsc::channel::<String>();

    // Drains stdout, forwarding each carriage-return/newline delimited fragment.
    let stdout = thread::spawn(move || {
        let mut reader = std::io::BufReader::new(stdout_pipe);
        let mut all = Vec::new();
        let mut fragment = Vec::new();
        let mut buffer = [0; 4096];
        loop {
            let Ok(size) = std::io::Read::read(&mut reader, &mut buffer) else { break };
            if size == 0 { break; }
            for &byte in &buffer[..size] {
                if byte == b'\r' || byte == b'\n' {
                    if !fragment.is_empty() {
                        let text = decode(&fragment);
                        let trimmed = text.trim();
                        if !trimmed.is_empty() {
                            // A closed receiver just means the caller stopped caring.
                            let _ = line_sender.send(trimmed.to_owned());
                        }
                        fragment.clear();
                    }
                } else {
                    fragment.push(byte);
                }
            }
            all.extend_from_slice(&buffer[..size]);
        }
        if !fragment.is_empty() {
            let text = decode(&fragment);
            let trimmed = text.trim();
            if !trimmed.is_empty() { let _ = line_sender.send(trimmed.to_owned()); }
        }
        all
    });
    let stderr = thread::spawn(move || {
        let mut pipe = stderr_pipe;
        let mut data = Vec::new();
        let mut buffer = [0; 4096];
        while let Ok(size) = std::io::Read::read(&mut pipe, &mut buffer) {
            if size == 0 { break; }
            data.extend_from_slice(&buffer[..size]);
        }
        data
    });

    let started = Instant::now();
    loop {
        // Deliver any progress fragments produced so far, on this thread.
        while let Ok(line) = line_receiver.try_recv() {
            on_line(&line);
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                // Drain anything still queued before reporting the result.
                while let Ok(line) = line_receiver.try_recv() {
                    on_line(&line);
                }
                let out = decode(&stdout.join().unwrap_or_default());
                let err = decode(&stderr.join().unwrap_or_default());
                if status.success() { return Ok(out); }
                let detail = if err.trim().is_empty() { out.trim() } else { err.trim() };
                if detail.contains("/E_ACCESSDENIED") {
                    return Err(format!("当前启动环境无法访问 WSL。请从资源管理器直接打开 WSL Desktop，或在 Windows 终端运行 wsl -l -v 核对。\n\n{detail}"));
                }
                if detail.contains("WSL_E_WSL_OPTIONAL_COMPONENT_REQUIRED")
                    || detail.to_ascii_lowercase().contains("0x8007019e")
                    || status.code() == Some(0x8007019e_u32 as i32)
                {
                    return Err(format!("Windows 的 WSL 可选组件尚未启用。请在「启用或关闭 Windows 功能」中检查「适用于 Linux 的 Windows 子系统」。\n\n{detail}"));
                }
                if detail.contains("WSL_E_WSL_NOT_INSTALLED") {
                    return Err(format!("系统尚未安装 WSL。请在 Windows 终端运行 wsl --status 核对。\n\n{detail}"));
                }
                return Err(format!("WSL 命令失败（{}）\n{detail}", status.code().unwrap_or(-1)));
            }
            Ok(None) if is_cancelled() => {
                child.stop();
                return Err("已请求停止安装，暂时无法确认 WSL 是否已完成注册。请在任务中心核对。".into());
            }
            Ok(None) if started.elapsed() < timeout => thread::sleep(Duration::from_millis(40)),
            result => {
                child.stop();
                return Err(match result {
                    Err(e) => format!("无法读取 WSL 命令状态：{e}"),
                    _ => "等待 WSL 响应超时。".into(),
                });
            }
        }
    }
}

/// One parsed progress sample from an `--install` output line.
#[derive(Debug, PartialEq, Eq)]
pub struct InstallProgress {
    pub percent: Option<u8>,
    /// Bytes downloaded/extracted when the line mentions a sized transfer.
    pub bytes: Option<u64>,
    /// The line is informational rather than a progress update.
    pub note: Option<String>,
}

/// Extract progress from a single line of `wsl --install` output.
///
/// WSL prints lines such as `Downloading: 42%` and
/// `Installing: 120.5 MB / 500 MB`. Anything unrecognised is returned as a
/// plain note so the interface can still show that something is happening.
pub fn parse_install_progress(line: &str) -> InstallProgress {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return InstallProgress { percent: None, bytes: None, note: None };
    }

    // Percentages: "42%", "[====>     ] 42%", plus localized variants.
    if let Some(percent) = find_percent(trimmed) {
        return InstallProgress { percent: Some(percent), bytes: None, note: None };
    }
    if let Some(bytes) = find_transfer_bytes(trimmed) {
        return InstallProgress { percent: None, bytes: Some(bytes), note: None };
    }
    InstallProgress { percent: None, bytes: None, note: Some(trimmed.to_owned()) }
}

fn find_percent(line: &str) -> Option<u8> {
    let bytes = line.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'%' {
            index += 1;
            continue;
        }
        // Walk back over the digits that precede the '%'.
        let end = index;
        let mut start = end;
        while start > 0 && bytes[start - 1].is_ascii_digit() { start -= 1; }
        if start < end {
            if let Ok(value) = line[start..end].parse::<u8>() {
                return Some(value.min(100));
            }
        }
        index += 1;
    }
    None
}

/// Parse a size such as `120.5 MB` or `1.2GB` into bytes.
fn find_transfer_bytes(line: &str) -> Option<u64> {
    let lower = line.to_ascii_lowercase();
    for unit in ["gb", "mb", "kb"] {
        if let Some(position) = lower.find(unit) {
            // Take the number immediately before the unit, allowing the spaces
            // that `wsl --install` puts between the number and the unit.
            let prefix = lower[..position].trim_end();
            let number: String = prefix
                .chars()
                .rev()
                .take_while(|c| c.is_ascii_digit() || *c == '.')
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            if number.is_empty() { continue; }
            let value: f64 = number.parse().ok()?;
            let multiplier = match unit {
                "gb" => 1024.0 * 1024.0 * 1024.0,
                "mb" => 1024.0 * 1024.0,
                _ => 1024.0,
            };
            return Some((value * multiplier) as u64);
        }
    }
    None
}

fn run_wsl(args: &[&str]) -> Result<String, String> {
    let seconds = if args.first() == Some(&"--install") { 1800 } else { 20 };
    run_wsl_for(args, Duration::from_secs(seconds))
}

fn background_wsl(args: &[&str]) -> Command {
    let mut command = Command::new(system_program("wsl.exe"));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command.args(args).env("WSL_UTF8", "1")
        .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    command
}

fn run_wsl_for(args: &[&str], timeout: Duration) -> Result<String, String> {
    let mut child = ManagedChild::spawn(&mut background_wsl(args)).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                "未找到 wsl.exe。请在 Windows 终端运行 wsl --status 检查 WSL 安装情况。".into()
            } else {
                format!("无法启动 wsl.exe：{error}")
            }
        })?;
    let collect = |mut pipe: Box<dyn Read + Send>| {
        thread::spawn(move || {
            let mut buffer = [0; 4096];
            let mut data = Vec::new();
            while let Ok(n) = pipe.read(&mut buffer) {
                if n == 0 { break; }
                let remaining = (128usize * 1024).saturating_sub(data.len());
                data.extend_from_slice(&buffer[..n.min(remaining)]);
            }
            data
        })
    };
    let stdout = collect(Box::new(child.take_stdout().unwrap()));
    let stderr = collect(Box::new(child.take_stderr().unwrap()));
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let out = decode(&stdout.join().unwrap_or_default());
                let err = decode(&stderr.join().unwrap_or_default());
                if status.success() { return Ok(out); }
                let detail = if err.trim().is_empty() { out.trim() } else { err.trim() };
                if detail.contains("/E_ACCESSDENIED") {
                    return Err(format!("当前启动环境无法访问 WSL。请从资源管理器直接打开 WSL Desktop，或在 Windows 终端运行 wsl -l -v 核对。\n\n{detail}"));
                }
                if detail.contains("WSL_E_WSL_OPTIONAL_COMPONENT_REQUIRED")
                    || detail.to_ascii_lowercase().contains("0x8007019e")
                    || status.code() == Some(0x8007019e_u32 as i32)
                {
                    return Err(format!("Windows 的 WSL 可选组件尚未启用。请在「启用或关闭 Windows 功能」中检查「适用于 Linux 的 Windows 子系统」。\n\n{detail}"));
                }
                if detail.contains("WSL_E_WSL_NOT_INSTALLED") {
                    return Err(format!("系统尚未安装 WSL。请在 Windows 终端运行 wsl --status 核对。\n\n{detail}"));
                }
                return Err(format!("WSL 命令失败（{}）\n{detail}", status.code().unwrap_or(-1)));
            }
            Ok(None) if started.elapsed() < timeout => thread::sleep(Duration::from_millis(40)),
            result => {
                child.stop();
                return Err(match result {
                    Err(e) => format!("无法读取 WSL 命令状态：{e}"),
                    _ => "等待 WSL 响应超时。".into(),
                });
            }
        }
    }
}

fn names(value: &str) -> impl Iterator<Item = &str> {
    value.lines().map(str::trim).filter(|line| !line.is_empty())
}

fn listed(name: &str, verbose: &str) -> (Option<u8>, bool) {
    for line in verbose.lines() {
        let line = line.trim();
        let is_default = line.starts_with('*');
        let row = line.trim_start_matches('*').trim_start();
        if let Some(tail) = row.strip_prefix(name) {
            if tail.starts_with(char::is_whitespace) && tail.split_whitespace().count() >= 2 {
                let version = tail.split_whitespace().last().and_then(|v| v.parse::<u8>().ok()).filter(|v| matches!(v, 1 | 2));
                return (version, is_default);
            }
        }
    }
    (None, false)
}

#[cfg(windows)]
fn registered_from_registry() -> Result<Vec<Distribution>, String> {
    use std::os::windows::process::CommandExt;
    let output = Command::new(system_program("reg.exe"))
        .args(["query", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Lxss", "/s"])
        .creation_flags(0x0800_0000)
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() { return Err("无法读取当前用户的发行版注册信息。".into()); }
    let bytes = output.stdout;
    // reg.exe emits the console code page when redirected. Reject lossy names
    // rather than passing a substituted distribution name into an action.
    let text = if bytes.starts_with(&[255, 254]) || bytes.get(1) == Some(&0) {
        decode(&bytes)
    } else {
        String::from_utf8(bytes).map_err(|_| "无法无损解码发行版注册信息。".to_owned())?
    };
    Ok(parse_registered(&text))
}

fn parse_registered(text: &str) -> Vec<Distribution> {
    let default = text.lines().find_map(|line| {
        let field = line.trim().strip_prefix("DefaultDistribution")?;
        Some(field.split_once("REG_SZ")?.1.trim())
    });
    text.split("\nHKEY_").filter_map(|key| {
        let (_, path) = key.lines().next()?.rsplit_once('\\')?;
        if !path.starts_with('{') || !path.ends_with('}') { return None; }
        let name = key.lines().find_map(|line| {
            let field = line.trim().strip_prefix("DistributionName")?;
            Some(field.split_once("REG_SZ")?.1.trim())
        })?;
        let version = key.lines().find_map(|line| {
            let field = line.trim().strip_prefix("Version")?;
            let digits = field.split_once("REG_DWORD")?.1.trim().strip_prefix("0x")?;
            u8::from_str_radix(digits, 16).ok().filter(|v| matches!(v, 1 | 2))
        });
        let base_path = key.lines().find_map(|line| {
            let field = line.trim().strip_prefix("BasePath")?;
            Some(field.split_once("REG_SZ")?.1.trim().to_owned())
        });
        Some(Distribution { name: name.into(), version, running: None, base_path, vhdx_bytes: None,
            default: default.is_some_and(|id| id.eq_ignore_ascii_case(path.trim())) })
    }).collect()
}

#[cfg(windows)]
pub fn registered_only() -> Result<Vec<Distribution>, String> {
    registered_from_registry().map(|mut rows| {
        for row in &mut rows {
            row.vhdx_bytes = disk_file_length(row.version, row.base_path.as_deref());
        }
        rows
    })
}

fn disk_file_length(version: Option<u8>, base_path: Option<&str>) -> Option<u64> {
    if version != Some(2) { return None; }
    let file = PathBuf::from(base_path?).join("ext4.vhdx");
    let metadata = std::fs::metadata(file).ok()?;
    metadata.is_file().then_some(metadata.len())
}

/// Query WSL without starting or changing any distribution.
pub fn environment_report() -> [(&'static str, Result<String, String>); 2] {
    [
        ("--version", run_wsl(&["--version"])),
        ("--status", run_wsl(&["--status"])),
    ]
}

pub fn distributions() -> Result<Vec<Distribution>, String> {
    let registered = match run_wsl(&["--list", "--quiet"]) {
        Err(err) if err.contains("WSL_E_DISTRO_NOT_FOUND") => return Ok(Vec::new()),
        result => result?,
    };
    if names(&registered).next().is_none() { return Ok(Vec::new()); }
    let running = match run_wsl(&["--list", "--running", "--quiet"]) {
        Err(err) if err.contains("WSL_E_DISTRO_NOT_FOUND") => Some(String::new()),
        result => result.ok(),
    };
    let verbose = run_wsl(&["--list", "--verbose"]).unwrap_or_default();
    #[cfg(windows)]
    let metadata = registered_from_registry().unwrap_or_default();
    #[cfg(not(windows))]
    let metadata: Vec<Distribution> = Vec::new();
    Ok(names(&registered).map(|name| {
        let (version, default) = listed(name, &verbose);
        let entry = metadata.iter().find(|row| row.name.eq_ignore_ascii_case(name));
        let version = version.or_else(|| entry.and_then(|row| row.version));
        let base_path = entry.and_then(|row| row.base_path.clone());
        let vhdx_bytes = disk_file_length(version, base_path.as_deref());
        Distribution {
            name: name.into(),
            version,
            default: if verbose.is_empty() { entry.is_some_and(|row| row.default) } else { default },
            base_path,
            vhdx_bytes,
            running: running.as_ref().map(|list| names(list).any(|line| line == name)),
        }
    }).collect())
}

pub fn online_distributions() -> Result<Vec<(String, String)>, String> {
    parse_online(&run_wsl(&["--list", "--online"])?)
}

/// Make a registered distribution the default one.
pub fn set_default(name: &str) -> Result<(), String> {
    if !valid_instance_name(name) {
        return Err("发行版名称无法用于该操作。".into());
    }
    let exists = distributions()?.iter().any(|row| row.name.eq_ignore_ascii_case(name.trim()));
    if !exists { return Err(format!("找不到发行版「{}」。", name.trim())); }
    run_wsl(&["--set-default", name])?;
    let confirmed = distributions()?.iter().any(|row| row.default && row.name.eq_ignore_ascii_case(name.trim()));
    if !confirmed { return Err("设置命令已完成，但未能确认默认发行版已变更。请刷新后核对。".into()); }
    Ok(())
}

/// Format the filesystem of a distribution. Requires the instance to be stopped.
///
/// WSL exposes no `--format` verb (checked against the `--manage` help text), so
/// this is intentionally unsupported rather than guessing at an undocumented
/// command that could destroy data without doing what the user expects.
pub fn format_distro(_name: &str) -> Result<(), String> {
    Err("当前 WSL 版本没有提供格式化命令。请安装系统盘镜像来获得全新的发行版，或手动处理 VHDX 文件。".into())
}

/// Unregister (delete) a distribution. The caller must pass the exact name
/// back, mirroring the confirmation prompt shown in the UI.
pub fn unregister(name: &str, confirmation: &str) -> Result<(), String> {
    if !valid_instance_name(name) {
        return Err("发行版名称无法用于该操作。".into());
    }
    if name.trim() != confirmation.trim() {
        return Err("确认名称与发行版名称不一致，已取消注销。".into());
    }
    let row = distributions()?.into_iter().find(|row| row.name.eq_ignore_ascii_case(name.trim()))
        .ok_or_else(|| format!("找不到发行版「{}」。", name.trim()))?;
    if row.running == Some(true) {
        run_wsl(&["--terminate", &row.name])?;
    }
    run_wsl(&["--unregister", &row.name])?;
    if distributions()?.iter().any(|row| row.name.eq_ignore_ascii_case(name.trim())) {
        return Err("注销命令已完成，但发行版仍在列表中。请刷新后核对。".into());
    }
    Ok(())
}

/// Read the configured default Linux user.
///
/// Prefers `/etc/wsl.conf`, which is what WSL actually consults at launch.
pub fn default_user(name: &str) -> Result<Option<String>, String> {
    let raw = run_wsl(&["--distribution", name, "--user", "root", "--exec", "/bin/sh", "-c",
        "if [ -r /etc/wsl.conf ]; then cat /etc/wsl.conf; fi"])?;
    Ok(parse_wsl_conf_user(&raw))
}

/// Write the default Linux user for a distribution.
///
/// Uses `wsl --manage --set-default-user` when the installed WSL supports it,
/// because WSL then keeps `/etc/wsl.conf` consistent itself. Falls back to
/// editing `/etc/wsl.conf` in place for older builds.
pub fn set_default_user(name: &str, user: &str) -> Result<(), String> {
    let user = user.trim();
    if user.is_empty() || !user.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)) {
        return Err("用户名只能包含字母、数字、下划线、连字符和点。".into());
    }
    let verify = run_wsl(&["--distribution", name, "--user", "root", "--exec", "/bin/sh", "-c",
        &format!("id -u {user}")])?;
    if verify.trim().is_empty() { return Err(format!("发行版中不存在用户「{user}」。")); }

    if run_wsl(&["--help"]).is_ok_and(|help| help.contains("--set-default-user")) {
        run_wsl(&["--manage", name, "--set-default-user", user])?;
        return Ok(());
    }

    let script = r#"conf=/etc/wsl.conf
user=__USER__
if [ ! -f "$conf" ]; then
  printf '[user]\ndefault=%s\n' "$user" > "$conf"
  exit 0
fi
cp "$conf" "$conf.wsl-desktop.bak"
awk -v u="$user" '
BEGIN { inuser = 0; done = 0 }
/^\[user\]/ { inuser = 1; print; if (!done) { print "default=" u; done = 1 } next }
/^\[/ { inuser = 0 }
inuser && /^[[:space:]]*default[[:space:]]*=/ { if (!done) { print "default=" u; done = 1 } next }
{ print }
END { if (!done) { print ""; print "[user]"; print "default=" u } }
' "$conf" > "$conf.tmp" && mv "$conf.tmp" "$conf""#
        .replace("__USER__", user);
    run_wsl(&["--distribution", name, "--user", "root", "--exec", "/bin/sh", "-c", &script])?;
    match default_user(name)? {
        Some(found) if found == user => Ok(()),
        Some(found) => Err(format!("写入后读回的用户是「{found}」，与预期不一致。")),
        None => Err("写入后未能从 /etc/wsl.conf 读到默认用户。".into()),
    }
}

fn parse_wsl_conf_user(text: &str) -> Option<String> {
    let mut in_user = false;
    for line in text.lines() {
        let line = line.trim();
        if let Some(header) = line.strip_prefix('[').and_then(|rest| rest.split_once(']')) {
            in_user = header.0.trim().eq_ignore_ascii_case("user");
            continue;
        }
        if in_user {
            if let Some((key, value)) = line.split_once('=') {
                if key.trim().eq_ignore_ascii_case("default") {
                    let value = value.split(['#', ';']).next().unwrap_or_default().trim().trim_matches('"');
                    return Some(value.to_owned()).filter(|value| !value.is_empty());
                }
            }
        }
    }
    None
}

fn parse_online(output: &str) -> Result<Vec<(String, String)>, String> {
    let rows: Vec<_> = output.lines()
        .skip_while(|line| !line.trim_start().starts_with("NAME"))
        .skip(1)
        .filter_map(|line| {
            let (id, label) = line.trim().split_once(char::is_whitespace)?;
            let label = label.trim();
            (valid_catalog_id(id) && !label.is_empty()).then(|| (id.into(), label.into()))
        })
        .collect();
    if rows.is_empty() { return Err("WSL 没有返回可识别的在线发行版。".into()); }
    Ok(rows)
}

fn valid_catalog_id(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
}

pub fn act(name: &str, action: Action) -> Result<(), String> {
    if matches!(action, Action::Shutdown) {
        run_wsl(&["--shutdown"])?;
        return Ok(());
    }
    if !valid_instance_name(name) {
        return Err("发行版名称无法用于该操作。".into());
    }
    match action {
        Action::Start => { run_wsl(&["--distribution", name, "--exec", "/bin/true"])?; }
        Action::Install => {
            install_online(name, None)?;
        }
        Action::Stop => { run_wsl(&["--terminate", name])?; }
        Action::Shutdown => unreachable!(),
        Action::Restart => {
            let current = distributions()?.into_iter().find(|row| row.name == name)
                .ok_or("未找到发行版。")?;
            if current.running == Some(true) {
                run_wsl(&["--terminate", name])?;
                let until = Instant::now() + Duration::from_secs(15);
                loop {
                    if distributions()?.iter().any(|row| row.name == name && row.running == Some(false)) {
                        break;
                    }
                    if Instant::now() >= until { return Err("发行版尚未确认停止，已取消重启。".into()); }
                    thread::sleep(Duration::from_millis(250));
                }
            } else if current.running.is_none() {
                return Err("无法读取发行版状态，请刷新后重试。".into());
            }
            run_wsl(&["--distribution", name, "--exec", "/bin/true"])?;
        }
        Action::OpenTerminal => {
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                Command::new(system_program("wsl.exe")).args(["--distribution", name])
                    .creation_flags(0x10).spawn().map_err(|e| format!("无法打开终端：{e}"))?;
            }
            #[cfg(not(windows))]
            return Err("终端入口需要在 Windows 上运行。".into());
        }
        Action::OpenFiles => {
            Command::new(system_program("explorer.exe")).arg(format!(r"\\wsl.localhost\{name}\"))
                .spawn().map_err(|e| format!("无法打开资源管理器：{e}"))?;
        }
    }
    Ok(())
}

fn valid_instance_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('-')
        && !name.contains(['\\', '/', '\0', '\r', '\n']) && !matches!(name, "." | "..")
}

/// Probe `/etc/os-release` inside a distribution. WSL auto-starts stopped
/// distributions for the probe.
pub fn probe_system(name: &str) -> Result<DistroSystem, String> {
    if name.is_empty() || name.contains(['\\', '/', '\0', '\r', '\n']) || matches!(name, "." | "..") {
        return Err("发行版名称无法用于探测。".into());
    }
    let raw = run_wsl(&[
        "--distribution", name, "--exec", "/bin/sh", "-c",
        "if [ -r /etc/os-release ]; then cat /etc/os-release; elif [ -r /usr/lib/os-release ]; then cat /usr/lib/os-release; fi",
    ])?;
    Ok(parse_os_release(&raw))
}

/// Open an arbitrary path inside a distribution via Windows Explorer.
pub fn open_files_at(name: &str, path: &str) -> Result<(), String> {
    if name.is_empty() || name.contains(['\\', '\0', '\r', '\n']) {
        return Err("发行版名称无法用于该操作。".into());
    }
    let clean = sanitize_linux_path(path);
    let target = if clean.is_empty() {
        format!(r"\\wsl.localhost\{name}\")
    } else {
        let trimmed = clean.trim_start_matches('/');
        format!(r"\\wsl.localhost\{name}\{trimmed}")
    };
    Command::new(system_program("explorer.exe"))
        .arg(target)
        .spawn()
        .map_err(|e| format!("无法打开资源管理器：{e}"))?;
    Ok(())
}

/// Keep only safe path characters and normalise separators.
fn sanitize_linux_path(path: &str) -> String {
    let replaced = path.replace('\\', "/");
    let mut cleaned: String = replaced
        .chars()
        .filter(|c| matches!(c, 'a'..='z' | 'A'..='Z' | '0'..='9') || "/._-~ @".contains(*c))
        .collect();
    while cleaned.contains("//") { cleaned = cleaned.replace("//", "/"); }
    cleaned.trim().to_string()
}

fn parse_os_release(text: &str) -> DistroSystem {
    let mut id = String::new();
    let mut pretty = String::new();
    let mut name_field = String::new();
    for line in text.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("ID=") { id = unquote(rest).to_ascii_lowercase(); }
        else if let Some(rest) = line.strip_prefix("PRETTY_NAME=") { pretty = unquote(rest); }
        else if let Some(rest) = line.strip_prefix("NAME=") { name_field = unquote(rest); }
    }
    if pretty.is_empty() { pretty = name_field; }
    if id.is_empty() { id = "linux".into(); }
    DistroSystem { id, pretty_name: pretty }
}

fn unquote(value: &str) -> String {
    value.trim().trim_matches('"').trim_matches('\'').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn decodes_wsl_output() {
        let utf16: Vec<_> = "Ubuntu\r\n我的发行版\r\n".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(names(&decode(&utf16)).collect::<Vec<_>>(), ["Ubuntu", "我的发行版"]);
        assert_eq!(decode("测试".as_bytes()), "测试");
    }

    #[test]
    fn finds_version_without_english_state_names() {
        let list = "  NAME          STATE      VERSION\n* 我的 Linux    正在运行   2\n  Ubuntu-24     已停止     1";
        assert_eq!(listed("我的 Linux", list), (Some(2), true));
        assert_eq!(listed("Ubuntu-24", list), (Some(1), false));
        assert_eq!(listed("Ubuntu", list), (None, false));
    }

    #[test]
    fn reads_catalog_names_and_labels() {
        let output = "以下是可安装的发行版。\nNAME       FRIENDLY NAME\nDebian     Debian GNU/Linux\n--bad      Invalid\nUbuntu-24.04   Ubuntu 24.04 LTS";
        assert_eq!(parse_online(output).unwrap(), [
            ("Debian".into(), "Debian GNU/Linux".into()),
            ("Ubuntu-24.04".into(), "Ubuntu 24.04 LTS".into()),
        ]);
        assert!(parse_online("连接失败").is_err());
    }

    #[test]
    fn parses_os_release_fields() {
        let sample = "NAME=\"Ubuntu\"\nID=ubuntu\nPRETTY_NAME=\"Ubuntu 24.04.1 LTS\"\nVERSION_ID=\"24.04\"\n";
        let info = parse_os_release(sample);
        assert_eq!(info.id, "ubuntu");
        assert_eq!(info.pretty_name, "Ubuntu 24.04.1 LTS");
    }

    #[test]
    fn falls_back_to_name_when_pretty_missing() {
        let sample = "ID=alpine\nNAME='Alpine Linux'\n";
        let info = parse_os_release(sample);
        assert_eq!(info.id, "alpine");
        assert_eq!(info.pretty_name, "Alpine Linux");
    }

    #[test]
    fn sanitises_linux_paths() {
        assert_eq!(sanitize_linux_path("/home/user/docs"), "/home/user/docs");
        assert_eq!(sanitize_linux_path("\\home\\user"), "/home/user");
        assert_eq!(sanitize_linux_path("/etc//passwd"), "/etc/passwd");
        assert_eq!(sanitize_linux_path("/etc/passwd;rm -rf /"), "/etc/passwdrm -rf /");
    }

    #[test]
    fn reads_default_user_from_real_wsl_conf() {
        // Shape taken from an actual Ubuntu wsl.conf on this machine.
        let sample = "[boot]\nsystemd=true\n\n[user]\ndefault=laivikto\n";
        assert_eq!(parse_wsl_conf_user(sample).as_deref(), Some("laivikto"));
        // The [boot] section must not be mistaken for [user].
        assert_eq!(parse_wsl_conf_user("[boot]\ndefault=wrong\n").as_deref(), None);
        // Quoted and commented values are tolerated.
        let quoted = "[user]\ndefault = \"alice\" # primary\n";
        assert_eq!(parse_wsl_conf_user(quoted).as_deref(), Some("alice"));
        assert_eq!(parse_wsl_conf_user("").as_deref(), None);
    }

    #[test]
    fn parses_install_progress_percentages() {
        // Shapes produced by `wsl --install` on this machine's WSL 2.7.
        let sample = parse_install_progress("Downloading: 42%");
        assert_eq!(sample.percent, Some(42));
        assert_eq!(sample.bytes, None);

        // A decorated progress bar still yields the percentage.
        assert_eq!(parse_install_progress("[==========>          ] 61%").percent, Some(61));
        // Values above 100 are clamped rather than rejected.
        assert_eq!(parse_install_progress("Installing 250%").percent, Some(100));
        // A bare percent sign without digits is not progress.
        assert_eq!(parse_install_progress("done %").percent, None);
    }

    #[test]
    fn parses_install_progress_byte_counts() {
        // `120.5 MB` is read as a size; the number is the text just before the unit.
        assert_eq!(parse_install_progress("Downloading 120.5 MB").bytes, Some((120.5 * 1048576.0) as u64));
        assert_eq!(parse_install_progress("1.5GB downloaded").bytes, Some((1.5 * 1073741824.0) as u64));
        assert_eq!(parse_install_progress("512 KB").bytes, Some(512 * 1024));
        // A unit with no number before it carries no size.
        assert_eq!(parse_install_progress("MB").bytes, None);
        // A percentage line is reported as progress, not as a byte count.
        assert_eq!(parse_install_progress("Downloading 42%").bytes, None);
    }

    #[test]
    fn unknown_install_lines_become_notes() {
        let sample = parse_install_progress("正在注册发行版");
        assert_eq!(sample.percent, None);
        assert_eq!(sample.bytes, None);
        assert_eq!(sample.note.as_deref(), Some("正在注册发行版"));
        // Blank lines produce nothing at all, so the UI is not spammed.
        let blank = parse_install_progress("   ");
        assert!(blank.note.is_none() && blank.percent.is_none() && blank.bytes.is_none());
    }
}



