use std::{io::Read, path::PathBuf, process::{Command, Stdio}, sync::Arc, thread, time::{Duration, Instant}};

mod management;
mod managed_child;
pub use managed_child::{CancelToken, ManagedChild, WaitOutcome};
use managed_child::{AutoResetEvent, StreamWait};
mod archive;
pub mod hermes;
pub use archive::{TaskProgress, TaskReporter};
#[cfg(windows)]
pub use management::disk::process_elevation;
pub use management::{
    detected_editors, disk_snapshot, disk_snapshot_for, editor_display_name, format_bytes,
    format_wsl2_advanced, manage, read_wsl2_config, resource_mib, vhdx_sizes, CompactMode,
    DiskSnapshot, EditorInfo, Management, RootUsage, VhdxSize, Wsl2Config,
};

#[derive(Debug, PartialEq, Eq)]
pub struct Distribution {
    pub name: String,
    pub version: Option<u8>,
    pub running: Option<bool>,
    pub default: bool,
    pub base_path: Option<String>,
    pub vhd_file_name: Option<String>,
    /// VHDX file length on Windows, distinct from Linux filesystem capacity.
    pub vhdx_bytes: Option<u64>,
    /// Physical bytes allocated on disk for `ext4.vhdx` (differs from `vhdx_bytes` for sparse disks).
    pub vhdx_allocated_bytes: Option<u64>,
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
    OpenTerminal,
    Stop,
    Shutdown,
    Restart,
}

/// Cancel the local WSL installer client. Registration may continue in WSL.
pub fn install_online_cancellable(
    name: &str,
    location: Option<&str>,
    on_progress: &dyn Fn(InstallProgress),
    cancelled: &CancelToken,
) -> Result<(), String> {
    if cancelled.is_cancelled() { return Err("任务已取消，尚未启动 WSL 安装。".into()); }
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
    if cancelled.is_cancelled() { return Err("任务已取消，尚未启动 WSL 安装。".into()); }
    run_wsl_streaming(&arguments, timeout, &|line| on_progress(parse_install_progress(line)), cancelled)?;
    Ok(())
}

pub fn system_program(name: &str) -> PathBuf {
    #[cfg(windows)]
    {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        if name.eq_ignore_ascii_case("explorer.exe") {
            PathBuf::from(root).join(name)
        } else if name.eq_ignore_ascii_case("powershell.exe") {
            PathBuf::from(root).join(r"System32\WindowsPowerShell\v1.0").join(name)
        } else {
            PathBuf::from(root).join("System32").join(name)
        }
    }
    #[cfg(not(windows))]
    PathBuf::from(name)
}

pub fn lock_file_with_backoff(file: &std::fs::File) -> std::io::Result<()> {
    for delay in [5, 10, 20, 40, 80, 160, 320] {
        match file.try_lock() {
            Ok(()) => return Ok(()),
            Err(std::fs::TryLockError::WouldBlock) => thread::sleep(Duration::from_millis(delay)),
            Err(std::fs::TryLockError::Error(error)) => return Err(error),
        }
    }
    file.try_lock().map_err(Into::into)
}

fn decode(bytes: &[u8]) -> String {
    decode_as(bytes, bytes.starts_with(&[255, 254]) || looks_utf16(bytes))
}

fn decode_as(bytes: &[u8], utf16: bool) -> String {
    if utf16 {
        let bytes = bytes.strip_prefix(&[255, 254]).unwrap_or(bytes);
        return String::from_utf16_lossy(&utf16_units(bytes));
    }
    String::from_utf8_lossy(bytes.strip_prefix(&[239, 187, 191]).unwrap_or(bytes)).into_owned()
}

/// Interpret `bytes` as little-endian UTF-16 code units, dropping a trailing
/// odd byte rather than panicking on a truncated stream.
fn utf16_units(bytes: &[u8]) -> Vec<u16> {
    bytes.as_chunks::<2>().0.iter().map(|pair| u16::from_le_bytes(*pair)).collect()
}

/// Does this buffer look like UTF-16LE? Two NUL high bytes early on are the
/// signal; ASCII-only UTF-8 output never produces them.
fn looks_utf16(bytes: &[u8]) -> bool {
    bytes.as_chunks::<2>().0.iter().take(64).filter(|pair| pair[1] == 0).count() >= 2
}

fn stream_encoding(bytes: &[u8], eof: bool) -> Option<bool> {
    if bytes.starts_with(&[0xff, 0xfe]) || looks_utf16(bytes) {
        return Some(true);
    }
    if bytes.starts_with(&[0xef, 0xbb, 0xbf]) {
        return Some(false);
    }
    // A wide newline disambiguates a BOM-less stream that starts in CJK.
    if bytes.as_chunks::<2>().0.iter().any(|pair| matches!(pair, [b'\r' | b'\n', 0])) {
        return Some(true);
    }
    let text = std::str::from_utf8(bytes);
    if eof || bytes.len() >= 64 {
        return Some(text.is_err_and(|error| error.error_len().is_some()));
    }
    // Wait for one more byte when CR/LF could be half of a wide code unit.
    (text.is_ok() && bytes.iter().take(bytes.len().saturating_sub(1))
        .any(|byte| matches!(byte, b'\r' | b'\n'))).then_some(false)
}

fn read_tail(mut pipe: impl Read) -> String {
    let mut bytes = Vec::new();
    let mut encoding = None;
    let mut block = [0; 4096];
    loop {
        match pipe.read(&mut block) {
            Ok(0) => break,
            Ok(n) => bytes.extend_from_slice(&block[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
        encoding = encoding.or_else(|| stream_encoding(&bytes, false));
        if let Some(wide) = encoding { trim_stream_tail(&mut bytes, wide); }
    }
    decode_as(&bytes, encoding.or_else(|| stream_encoding(&bytes, true)).unwrap_or(false))
}

fn trim_stream_tail(bytes: &mut Vec<u8>, utf16: bool) {
    let excess = bytes.len().saturating_sub(128 * 1024);
    if excess == 0 { return; }
    let mut start = excess;
    if utf16 {
        start = (start + 1) & !1;
    } else {
        while bytes.get(start).is_some_and(|byte| byte & 0b1100_0000 == 0b1000_0000) {
            start += 1;
        }
    }
    bytes.drain(..start);
}

fn stream_fragments(pending: &mut Vec<u8>, utf16: bool, final_chunk: bool) -> Vec<String> {
    let mut result = Vec::new();
    let step = if utf16 { 2 } else { 1 };
    let mut start = 0;
    let mut i = 0;
    while i + step <= pending.len() {
        let delimiter = if utf16 { pending[i + 1] == 0 && (pending[i] == b'\r' || pending[i] == b'\n') }
            else { pending[i] == b'\r' || pending[i] == b'\n' };
        if delimiter {
            let part = &pending[start..i];
            let text = if utf16 {
                let units: Vec<_> = utf16_units(part).into_iter().filter(|&u| u != 0xfeff).collect();
                String::from_utf16_lossy(&units)
            } else { String::from_utf8_lossy(part).into_owned() };
            if !text.trim().is_empty() { result.push(text.trim().to_owned()); }
            start = i + step;
        }
        i += step;
    }
    if final_chunk && start < pending.len() {
        let part = &pending[start..];
        let text = if utf16 {
            let units: Vec<_> = utf16_units(part).into_iter().filter(|&u| u != 0xfeff).collect();
            String::from_utf16_lossy(&units)
        } else { String::from_utf8_lossy(part).into_owned() };
        if !text.trim().is_empty() { result.push(text.trim().to_owned()); }
        start = pending.len();
    }
    pending.drain(..start);
    result
}

fn classify_wsl_failure(status: std::process::ExitStatus, out: &str, err: &str) -> String {
    let detail = if err.trim().is_empty() { out.trim() } else { err.trim() };
    if detail.contains("/E_ACCESSDENIED") {
        return format!("当前启动环境无法访问 WSL。请从资源管理器直接打开 WSL Desktop，或在 Windows 终端运行 wsl -l -v 核对。\n\n{detail}");
    }
    if detail.contains("WSL_E_WSL_OPTIONAL_COMPONENT_REQUIRED")
        || detail.to_ascii_lowercase().contains("0x8007019e")
        || status.code() == Some(0x8007019e_u32 as i32)
    {
        return format!("Windows 的 WSL 可选组件尚未启用。请在「启用或关闭 Windows 功能」中检查「适用于 Linux 的 Windows 子系统」。\n\n{detail}");
    }
    if detail.contains("WSL_E_WSL_NOT_INSTALLED") {
        return format!("系统尚未安装 WSL。请在 Windows 终端运行 wsl --status 核对。\n\n{detail}");
    }
    format!("WSL 命令失败（{}）\n{detail}", status.code().unwrap_or(-1))
}

fn spawn_wsl(args: &[&str]) -> Result<ManagedChild, String> {
    ManagedChild::spawn(&mut background_wsl(args)).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            "未找到 wsl.exe。请在 Windows 终端运行 wsl --status 检查 WSL 安装情况。".into()
        } else {
            format!("无法启动 wsl.exe：{error}")
        }
    })
}

/// Stream a WSL command's output, calling `on_line` for each fragment.
///
/// `--install` prints a spinner and a percentage on stdout that changes in
/// place using carriage returns, so the stream is split on both `\r` and `\n`.
/// The pipe is drained on a separate thread, but that thread only forwards
/// fragments through a channel. `on_line` is therefore invoked on *this* thread,
/// which keeps the callback free of `Send`/`Sync` requirements and lets callers
/// capture ordinary single-threaded state.
fn run_wsl_streaming(
    args: &[&str],
    timeout: Duration,
    on_line: &dyn Fn(&str),
    cancelled: &CancelToken,
) -> Result<String, String> {
    let mut child = spawn_wsl(args)?;
    let stdout_pipe = child.take_stdout().unwrap();
    let stderr_pipe = child.take_stderr().unwrap();
    let (line_sender, line_receiver) = std::sync::mpsc::channel::<String>();
    let line_event = AutoResetEvent::new().map(Arc::new);
    let signal_line = line_event.as_ref().map(Arc::clone);

    // Drains stdout, forwarding each carriage-return/newline delimited fragment.
    let stdout = thread::spawn(move || {
        let mut reader = std::io::BufReader::new(stdout_pipe);
        let mut all = Vec::new();
        let mut fragment = Vec::new();
        let mut encoding = None;
        let mut buffer = [0; 4096];
        let emit = |line: String| {
            if line_sender.send(line).is_ok() {
                if let Some(ev) = &signal_line {
                    ev.signal();
                }
            }
        };
        while let Ok(size) = std::io::Read::read(&mut reader, &mut buffer) {
            if size == 0 { break; }
            fragment.extend_from_slice(&buffer[..size]);
            if encoding.is_none() {
                encoding = stream_encoding(&fragment, false);
            }
            if let Some(utf16) = encoding {
                for line in stream_fragments(&mut fragment, utf16, false) { emit(line); }
                trim_stream_tail(&mut fragment, utf16);
            }
            all.extend_from_slice(&buffer[..size]);
            if let Some(utf16) = encoding { trim_stream_tail(&mut all, utf16); }
        }
        let utf16 = encoding.or_else(|| stream_encoding(&fragment, true)).unwrap_or(false);
        for line in stream_fragments(&mut fragment, utf16, true) { emit(line); }
        decode_as(&all, utf16)
    });
    let stderr = thread::spawn(move || read_tail(stderr_pipe));

    let started = Instant::now();
    loop {
        while let Ok(line) = line_receiver.try_recv() {
            on_line(&line);
        }
        let remaining = timeout.saturating_sub(started.elapsed());
        match child.wait_stream(remaining, Some(cancelled), line_event.as_deref()) {
            Ok(StreamWait::Signaled) => continue,
            Ok(StreamWait::Exited(status)) => {
                let out = stdout.join().unwrap_or_default();
                while let Ok(line) = line_receiver.try_recv() {
                    on_line(&line);
                }
                let err = stderr.join().unwrap_or_default();
                if status.success() { return Ok(out); }
                return Err(classify_wsl_failure(status, &out, &err));
            }
            Ok(StreamWait::Cancelled) => {
                child.stop();
                let _ = stdout.join();
                let _ = stderr.join();
                return Err("已请求停止安装，暂时无法确认 WSL 是否已完成注册。请在任务中心核对。".into());
            }
            Ok(StreamWait::TimedOut) => {
                child.stop();
                let _ = stdout.join();
                let _ = stderr.join();
                return Err("等待 WSL 响应超时。".into());
            }
            Err(e) => {
                child.stop();
                let _ = stdout.join();
                let _ = stderr.join();
                return Err(format!("无法读取 WSL 命令状态：{e}"));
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
        let end = index;
        let mut start = end;
        while start > 0 && (bytes[start - 1].is_ascii_digit() || bytes[start - 1] == b'.') { start -= 1; }
        if start < end && bytes[end - 1].is_ascii_digit() {
            if let Ok(value) = line[start..end].parse::<f64>() {
                return Some(value.clamp(0.0, 100.0) as u8);
            }
        }
        index += 1;
    }
    None
}

/// Parse a size such as `120.5 MB` or `1.2GB` into bytes.
fn find_transfer_bytes(line: &str) -> Option<u64> {
    let lower = line.to_ascii_lowercase();
    for (position, _) in lower.char_indices() {
        for unit in ["gb", "mb", "kb", "gib", "mib", "kib"] {
        if lower[position..].starts_with(unit) && lower[position + unit.len()..].chars().next().is_none_or(|c| !c.is_ascii_alphabetic()) {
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
            let Ok(value) = number.parse::<f64>() else { continue };
            let multiplier = match unit {
                "gb" | "gib" => 1024.0 * 1024.0 * 1024.0,
                "mb" | "mib" => 1024.0 * 1024.0,
                _ => 1024.0,
            };
            return Some((value * multiplier) as u64);
        }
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
    run_wsl_tracked(args, timeout, &mut false)
}

pub(crate) fn run_wsl_cancellable(args: &[&str], timeout: Duration, task: &TaskReporter<'_>) -> Result<String, String> {
    run_wsl_inner(args, timeout, &mut false, Some(task.cancelled))
}

// A stopped client does not guarantee that the WSL service stopped importing.
fn run_wsl_tracked(args: &[&str], timeout: Duration, interrupted: &mut bool) -> Result<String, String> {
    run_wsl_inner(args, timeout, interrupted, None)
}

fn run_wsl_inner(
    args: &[&str],
    timeout: Duration,
    interrupted: &mut bool,
    cancelled: Option<&CancelToken>,
) -> Result<String, String> {
    let mut child = spawn_wsl(args)?;
    let out_pipe = child.take_stdout().unwrap();
    let err_pipe = child.take_stderr().unwrap();
    let stdout = thread::spawn(move || read_tail(out_pipe));
    let stderr = thread::spawn(move || read_tail(err_pipe));
    match child.wait_exit(timeout, cancelled) {
        Ok(WaitOutcome::Exited(status)) => {
            let out = stdout.join().unwrap_or_default();
            let err = stderr.join().unwrap_or_default();
            if status.success() { return Ok(out); }
            Err(classify_wsl_failure(status, &out, &err))
        }
        Ok(WaitOutcome::Cancelled) => {
            *interrupted = true;
            child.stop();
            let _ = stdout.join();
            let _ = stderr.join();
            Err("任务已取消，已中断当前操作。".into())
        }
        Ok(WaitOutcome::TimedOut) => {
            *interrupted = true;
            child.stop();
            let _ = stdout.join();
            let _ = stderr.join();
            Err("等待 WSL 响应超时。".into())
        }
        Err(e) => {
            *interrupted = true;
            child.stop();
            let _ = stdout.join();
            let _ = stderr.join();
            Err(format!("无法读取 WSL 命令状态：{e}"))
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
            if tail.chars().take_while(|c| c.is_whitespace()).count() >= 2 && tail.split_whitespace().count() >= 2 {
                let version = tail.split_whitespace().last().and_then(|v| v.parse::<u8>().ok()).filter(|v| matches!(v, 1 | 2));
                return (version, is_default);
            }
        }
    }
    (None, false)
}

#[cfg(windows)]
fn registered_from_registry() -> Result<Vec<Distribution>, String> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::System::Registry::*;
    struct Key(HKEY);
    impl Drop for Key { fn drop(&mut self) { unsafe { RegCloseKey(self.0); } } }
    fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain([0]).collect() }
    fn open(parent: HKEY, name: &str) -> Result<Key, u32> {
        let mut key = null_mut();
        let code = unsafe { RegOpenKeyExW(parent, wide(name).as_ptr(), 0, KEY_READ, &mut key) };
        if code != 0 { return Err(code); }
        Ok(Key(key))
    }
    fn value(key: &Key, name: &str) -> Option<(u32, Vec<u8>)> {
        let name = wide(name);
        let mut kind = 0;
        let mut size = 0;
        if unsafe { RegQueryValueExW(key.0, name.as_ptr(), null(), &mut kind, null_mut(), &mut size) } != 0 || size > 1_048_576 { return None; }
        let mut bytes = vec![0; size as usize];
        if unsafe { RegQueryValueExW(key.0, name.as_ptr(), null(), &mut kind, bytes.as_mut_ptr(), &mut size) } != 0 { return None; }
        bytes.truncate(size as usize);
        Some((kind, bytes))
    }
    fn string(key: &Key, name: &str) -> Option<String> {
        let (kind, bytes) = value(key, name)?;
        if !matches!(kind, REG_SZ | REG_EXPAND_SZ) || bytes.len() % 2 != 0 { return None; }
        let units: Vec<u16> = utf16_units(&bytes).into_iter().take_while(|&c| c != 0).collect();
        if kind == REG_EXPAND_SZ {
            use windows_sys::Win32::System::Environment::ExpandEnvironmentStringsW;
            let source: Vec<_> = units.into_iter().chain([0]).collect();
            let size = unsafe { ExpandEnvironmentStringsW(source.as_ptr(), null_mut(), 0) };
            if size == 0 || size > 524288 { return None; }
            let mut dest = vec![0; size as usize];
            let used = unsafe { ExpandEnvironmentStringsW(source.as_ptr(), dest.as_mut_ptr(), size) };
            if used == 0 || used > size { return None; }
            return String::from_utf16(&dest[..used as usize - 1]).ok();
        }
        String::from_utf16(&units).ok()
    }
    let root = match open(HKEY_CURRENT_USER, r"Software\Microsoft\Windows\CurrentVersion\Lxss") {
        Ok(key) => key,
        Err(2 | 3) => return Ok(Vec::new()),
        Err(code) => return Err(format!("读取 WSL 注册表失败（{code}）。")),
    };
    let default = string(&root, "DefaultDistribution");
    let mut rows = Vec::new();
    for index in 0.. {
        let mut name = [0u16; 256];
        let mut len = name.len() as u32;
        let code = unsafe { RegEnumKeyExW(root.0, index, name.as_mut_ptr(), &mut len, null(), null_mut(), null_mut(), null_mut()) };
        if code == 259 { break; }
        if code != 0 { return Err(format!("枚举 WSL 注册表失败（{code}）。")); }
        let id = String::from_utf16(&name[..len as usize]).map_err(|_| "注册表键名编码无效。")?;
        let Ok(key) = open(root.0, &id) else { continue };
        let Some(name) = string(&key, "DistributionName") else { continue };
        let version = value(&key, "Version").and_then(|(kind, bytes)| {
            if kind != REG_DWORD || bytes.len() != 4 { return None; }
            let n = u32::from_le_bytes(bytes.try_into().ok()?);
            u8::try_from(n).ok().filter(|v| matches!(v, 1 | 2))
        });
        rows.push(Distribution { name, version, running: None, base_path: string(&key, "BasePath"),
            vhd_file_name: string(&key, "VhdFileName"), vhdx_bytes: None,
            vhdx_allocated_bytes: None,
            default: default.as_ref().is_some_and(|d| d.eq_ignore_ascii_case(&id)) });
    }
    Ok(rows)
}

#[cfg(windows)]
pub fn registered_only() -> Result<Vec<Distribution>, String> {
    registered_from_registry().map(|mut rows| {
        for row in &mut rows {
            let (logical, allocated) = disk_file_sizes(row);
            row.vhdx_bytes = logical;
            row.vhdx_allocated_bytes = allocated;
        }
        rows
    })
}

impl Distribution {
    pub fn vhdx_path(&self) -> Option<PathBuf> {
        if self.version != Some(2) { return None; }
        let base = self.base_path.as_deref().filter(|s| !s.is_empty())?;
        let name = self.vhd_file_name.as_deref().filter(|s| !s.is_empty()).unwrap_or("ext4.vhdx");
        Some(PathBuf::from(base).join(name))
    }
}

fn disk_file_sizes(row: &Distribution) -> (Option<u64>, Option<u64>) {
    let Some(file) = row.vhdx_path() else { return (None, None); };
    match vhdx_sizes(&file) {
        Some(sizes) => (Some(sizes.logical_bytes), Some(sizes.allocated_bytes)),
        None => (None, None),
    }
}

/// Query WSL without starting or changing any distribution.
pub fn environment_report() -> [(&'static str, Result<String, String>); 2] {
    thread::scope(|scope| {
        let version = scope.spawn(|| run_wsl(&["--version"]));
        let status = scope.spawn(|| run_wsl(&["--status"]));
        [
            ("--version", version.join().unwrap_or_else(|_| Err("检查线程异常退出。".into()))),
            ("--status", status.join().unwrap_or_else(|_| Err("检查线程异常退出。".into()))),
        ]
    })
}

pub fn is_distro_running(name: &str) -> Result<bool, String> {
    let target = name.trim();
    if !valid_instance_name(target) {
        return Err("发行版名称无效。".into());
    }
    let running = match run_wsl(&["--list", "--running", "--quiet"]) {
        Err(err) if err.contains("WSL_E_DISTRO_NOT_FOUND") => return Ok(false),
        result => result?,
    };
    let found = names(&running).any(|line| line.eq_ignore_ascii_case(target));
    Ok(found)
}

pub fn distributions() -> Result<Vec<Distribution>, String> {
    #[cfg(windows)]
    if let Ok(mut rows) = registered_from_registry() {
        if !rows.is_empty() {
            let running = match run_wsl(&["--list", "--running", "--quiet"]) {
                Err(err) if err.contains("WSL_E_DISTRO_NOT_FOUND") => Some(String::new()),
                result => Some(result?),
            };
            let verbose = if rows.iter().any(|row| row.version.is_none()) {
                run_wsl(&["--list", "--verbose"]).unwrap_or_default()
            } else {
                String::new()
            };
            for row in &mut rows {
                if row.version.is_none() && !verbose.is_empty() {
                    let (version, is_default) = listed(&row.name, &verbose);
                    row.version = version;
                    if is_default { row.default = true; }
                }
                let (vhdx_bytes, vhdx_allocated_bytes) = disk_file_sizes(row);
                row.vhdx_bytes = vhdx_bytes;
                row.vhdx_allocated_bytes = vhdx_allocated_bytes;
                row.running = running.as_ref().map(|list| names(list).any(|line| line.eq_ignore_ascii_case(&row.name)));
            }
            rows.sort_by_key(|row| !row.default);
            return Ok(rows);
        }
    }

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
        let mut row = Distribution {
            name: name.into(),
            version,
            default: if verbose.is_empty() { entry.is_some_and(|row| row.default) } else { default },
            base_path,
            vhd_file_name: entry.and_then(|row| row.vhd_file_name.clone()),
            vhdx_bytes: None,
            vhdx_allocated_bytes: None,
            running: running.as_ref().map(|list| names(list).any(|line| line.eq_ignore_ascii_case(name))),
        };
        (row.vhdx_bytes, row.vhdx_allocated_bytes) = disk_file_sizes(&row);
        row
    }).collect())
}

pub fn online_distributions() -> Result<Vec<(String, String)>, String> {
    parse_online(&run_wsl(&["--list", "--online"])?)
}

fn canonical_registered_name(name: &str) -> Result<String, String> {
    let trimmed = name.trim();
    #[cfg(windows)]
    if let Ok(rows) = registered_from_registry() {
        if let Some(row) = rows.into_iter().find(|r| r.name.eq_ignore_ascii_case(trimmed)) {
            return Ok(row.name);
        }
    }
    distributions()?
        .into_iter()
        .find(|row| row.name.eq_ignore_ascii_case(trimmed))
        .map(|row| row.name)
        .ok_or_else(|| format!("找不到发行版「{trimmed}」。"))
}

/// Make a registered distribution the default one.
pub fn set_default(name: &str) -> Result<(), String> {
    if !valid_instance_name(name) {
        return Err("发行版名称无法用于该操作。".into());
    }
    let canonical = canonical_registered_name(name)?;
    run_wsl(&["--set-default", &canonical])?;
    #[cfg(windows)]
    if registered_from_registry()
        .is_ok_and(|rows| rows.iter().any(|row| row.default && row.name.eq_ignore_ascii_case(&canonical)))
    {
        return Ok(());
    }
    let confirmed = distributions()?.iter().any(|row| row.default && row.name.eq_ignore_ascii_case(&canonical));
    if !confirmed { return Err("设置命令已完成，但未能确认默认发行版已变更。请刷新后核对。".into()); }
    Ok(())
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
    let canonical = canonical_registered_name(name)?;
    if is_distro_running(&canonical)? {
        run_wsl(&["--terminate", &canonical])?;
    }
    run_wsl(&["--unregister", &canonical])?;
    #[cfg(windows)]
    if let Ok(rows) = registered_from_registry() {
        if !rows.iter().any(|row| row.name.eq_ignore_ascii_case(&canonical)) {
            return Ok(());
        }
    }
    if distributions()?.iter().any(|row| row.name.eq_ignore_ascii_case(&canonical)) {
        return Err("注销命令已完成，但发行版仍在列表中。请刷新后核对。".into());
    }
    Ok(())
}

/// Read the configured default Linux user.
///
/// Prefers `/etc/wsl.conf`, which is what WSL actually consults at launch.
pub fn default_user(name: &str) -> Result<Option<String>, String> {
    if !valid_instance_name(name) { return Err("发行版名称无效。".into()); }
    let raw = run_wsl(&[
        "--distribution", name, "--exec", "/bin/sh", "-c",
        "if [ -r /etc/wsl.conf ]; then printf 'WSLD_CONF\\n'; cat /etc/wsl.conf; elif [ -e /etc/wsl.conf ]; then printf 'WSLD_UNREADABLE\\n'; fi; printf '\\nWSLD_ID\\n'; id -un",
    ])?;
    match parse_default_user_probe(&raw) {
        DefaultUserProbe::Conf(Some(user)) => Ok(Some(user)),
        DefaultUserProbe::Unreadable => {
            if let Some(user) = configured_user_root(name)? {
                return Ok(Some(user));
            }
            let id_user = raw.split("WSLD_ID\n").nth(1).map(str::trim).filter(|s| !s.is_empty());
            Ok(id_user.map(str::to_owned))
        }
        DefaultUserProbe::Conf(None) | DefaultUserProbe::Id(None) => Ok(None),
        DefaultUserProbe::Id(Some(user)) => Ok(Some(user)),
    }
}

#[derive(Debug, PartialEq, Eq)]
enum DefaultUserProbe {
    Conf(Option<String>),
    Unreadable,
    Id(Option<String>),
}

fn parse_default_user_probe(raw: &str) -> DefaultUserProbe {
    let normalised = raw.replace("\r\n", "\n");
    let (head, id_tail) = normalised.split_once("WSLD_ID\n").unwrap_or((&normalised, ""));
    if let Some(conf) = head.strip_prefix("WSLD_CONF\n") {
        if let Some(user) = parse_wsl_conf_user(conf) {
            return DefaultUserProbe::Conf(Some(user));
        }
    } else if head.contains("WSLD_UNREADABLE") {
        return DefaultUserProbe::Unreadable;
    }
    let id_user = id_tail.lines().map(str::trim).find(|line| !line.is_empty()).map(str::to_owned);
    DefaultUserProbe::Id(id_user)
}

fn configured_user_root(name: &str) -> Result<Option<String>, String> {
    if !valid_instance_name(name) { return Err("发行版名称无效。".into()); }
    let raw = run_wsl(&["--distribution", name, "--user", "root", "--exec", "/bin/sh", "-c",
        "if [ -r /etc/wsl.conf ]; then cat /etc/wsl.conf; fi"])?;
    Ok(parse_wsl_conf_user(&raw))
}

/// Write the default Linux user for a distribution.
///
/// Writes `/etc/wsl.conf`, the same source used by `default_user`.
pub fn set_default_user(name: &str, user: &str) -> Result<(), String> {
    if !valid_instance_name(name) { return Err("发行版名称无效。".into()); }
    let user = user.trim();
    if !user.bytes().next().is_some_and(|b| b.is_ascii_alphabetic() || b == b'_') || !user.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)) {
        return Err("用户名只能包含字母、数字、下划线、连字符和点。".into());
    }
    let script = r#"user=$1
if ! id -u -- "$user" >/dev/null 2>&1; then
  printf 'WSLD_NO_USER\n'
  exit 0
fi
conf=/etc/wsl.conf
if [ ! -f "$conf" ]; then
  printf '[user]\ndefault=%s\n' "$user" > "$conf"
else
  cp "$conf" "$conf.wsl-desktop.bak"
  bom=$(printf '\357\273\277')
  awk -v u="$user" -v bom="$bom" '
  BEGIN { inuser = 0; done = 0 }
  NR == 1 && index($0, bom) == 1 { $0 = substr($0, length(bom) + 1) }
  { sub(/\r$/, "") }
  tolower($0) ~ /^[[:space:]]*\[[[:space:]]*user[[:space:]]*\][[:space:]]*([#;].*)?$/ { inuser = 1; print; if (!done) { print "default=" u; done = 1 } next }
  /^[[:space:]]*\[/ { inuser = 0 }
  inuser && tolower($0) ~ /^[[:space:]]*default[[:space:]]*=/ { if (!done) { print "default=" u; done = 1 } next }
  { print }
  END { if (!done) { print ""; print "[user]"; print "default=" u } }
  ' "$conf" > "$conf.tmp" && mv "$conf.tmp" "$conf"
fi
printf 'WSLD_CONF\n'
cat "$conf""#;
    let output = run_wsl(&["--distribution", name, "--user", "root", "--exec", "/bin/sh", "-c", script, "sh", user])?;
    parse_set_default_user_output(&output, user)
}

fn parse_set_default_user_output(output: &str, user: &str) -> Result<(), String> {
    let normalised = output.replace("\r\n", "\n");
    if normalised.lines().any(|line| line.trim() == "WSLD_NO_USER") {
        return Err(format!("发行版中不存在用户「{user}」。"));
    }
    let conf = normalised.split_once("WSLD_CONF\n").map(|(_, body)| body).unwrap_or("");
    match parse_wsl_conf_user(conf) {
        Some(found) if found == user => Ok(()),
        Some(found) => Err(format!("写入后读回的用户是「{found}」，与预期不一致。")),
        None => Err("写入后未能从 /etc/wsl.conf 读到默认用户。".into()),
    }
}

fn parse_wsl_conf_user(text: &str) -> Option<String> {
    let mut in_user = false;
    for line in text.trim_start_matches('\u{feff}').lines() {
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
        Action::Stop => { run_wsl(&["--terminate", name])?; }
        Action::Shutdown => unreachable!(),
        Action::Restart => {
            let canonical = canonical_registered_name(name)?;
            if is_distro_running(&canonical)? {
                run_wsl(&["--terminate", &canonical])?;
                let until = Instant::now() + Duration::from_secs(15);
                loop {
                    if !is_distro_running(&canonical)? {
                        break;
                    }
                    if Instant::now() >= until { return Err("发行版尚未确认停止，已取消重启。".into()); }
                    thread::sleep(Duration::from_millis(250));
                }
            }
            run_wsl(&["--distribution", &canonical, "--exec", "/bin/true"])?;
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
    }
    Ok(())
}

pub fn display_windows_path(path: &str) -> String {
    if let Some(unc) = path.strip_prefix(r"\\?\UNC\") { return format!(r"\\{unc}"); }
    path.strip_prefix(r"\\?\").filter(|rest| rest.as_bytes().get(1) == Some(&b':'))
        .unwrap_or(path).to_owned()
}

pub fn valid_instance_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('-')
        && !name.contains(['\\', '/', '\0', '\r', '\n']) && !matches!(name, "." | "..")
}

/// Probe `/etc/os-release` inside a distribution. WSL auto-starts stopped
/// distributions for the probe.
pub fn probe_system(name: &str) -> Result<DistroSystem, String> {
    if !valid_instance_name(name) {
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
    if !valid_instance_name(name) {
        return Err("发行版名称无法用于该操作。".into());
    }
    let clean = sanitize_linux_path(path)?;
    let target = if clean.is_empty() {
        format!(r"\\wsl.localhost\{name}\")
    } else {
        let trimmed = clean.trim_start_matches('/').replace('/', "\\");
        format!(r"\\wsl.localhost\{name}\{trimmed}")
    };
    Command::new(system_program("explorer.exe"))
        .arg(target)
        .spawn()
        .map_err(|e| format!("无法打开资源管理器：{e}"))?;
    Ok(())
}

/// Validate the path and normalise separators without losing Unicode characters.
fn sanitize_linux_path(path: &str) -> Result<String, String> {
    let replaced = path.replace('\\', "/");
    if replaced.chars().any(|c| c.is_control() || matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|')) || replaced.split('/').any(|part| part == "..") {
        return Err("路径包含不支持的字符或上级目录。".into());
    }
    Ok(replaced.split('/').filter(|part| !part.is_empty() && *part != ".").collect::<Vec<_>>().join("/"))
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
    fn preserves_output_tail_and_transfer_units() {
        let text = "测".repeat(50000) + "末尾";
        assert!(read_tail(text.as_bytes()).ends_with("末尾"));
        assert!(!read_tail(text.as_bytes()).contains('�'));
        let wide: Vec<_> = ("\u{feff}".to_owned() + &text).encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert!(read_tail(&wide[..]).ends_with("末尾"));
        assert_eq!(find_transfer_bytes("1.5 GiB"), Some(1610612736));
        assert_eq!(find_transfer_bytes("2 MiB"), Some(2097152));
        assert_eq!(find_transfer_bytes("4 KiB"), Some(4096));
        assert!(probe_system("--help").is_err());
    }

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
        assert_eq!(sanitize_linux_path("/home/用户/docs").unwrap(), "home/用户/docs");
        assert_eq!(sanitize_linux_path("\\home\\user").unwrap(), "home/user");
        assert_eq!(sanitize_linux_path("/etc//passwd").unwrap(), "etc/passwd");
        assert!(sanitize_linux_path("/home/../etc").is_err());
    }

    #[test]
    fn splits_utf16_stream_on_code_units_across_chunks() {
        let bytes: Vec<u8> = "上 42%\r\n完成".encode_utf16().flat_map(u16::to_le_bytes).collect();
        let mut pending = bytes[..5].to_vec();
        assert!(stream_fragments(&mut pending, true, false).is_empty());
        pending.extend_from_slice(&bytes[5..]);
        assert_eq!(stream_fragments(&mut pending, true, false), vec!["上 42%"]);
        assert_eq!(stream_fragments(&mut pending, true, true), vec!["完成"]);
    }

    #[test]
    fn waits_for_encoding_after_a_bomless_chinese_prefix() {
        let bytes: Vec<u8> = "正在下载\r\n完成".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(stream_encoding(&bytes[..4], false), None);
        assert_eq!(stream_encoding(&bytes, false), Some(true));
        assert_eq!(stream_encoding("正在下载\r完成".as_bytes(), false), Some(false));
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
        assert_eq!(parse_wsl_conf_user("\u{feff}[user]\r\ndefault=bob\r\n").as_deref(), Some("bob"));
        assert_eq!(parse_wsl_conf_user("").as_deref(), None);
    }

    #[test]
    fn parses_install_progress_percentages() {
        // Shapes produced by `wsl --install` on this machine's WSL 2.7.
        let sample = parse_install_progress("Downloading: 42%");
        assert_eq!(sample.percent, Some(42));
        assert_eq!(parse_install_progress("Downloading: 42.5%").percent, Some(42));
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

    #[test]
    fn parses_combined_default_user_and_set_user_outputs() {
        assert_eq!(
            parse_default_user_probe("WSLD_CONF\n[user]\ndefault=alice\n\nWSLD_ID\nroot\n"),
            DefaultUserProbe::Conf(Some("alice".into()))
        );
        assert_eq!(
            parse_default_user_probe("WSLD_UNREADABLE\n\nWSLD_ID\nbob\n"),
            DefaultUserProbe::Unreadable
        );
        assert_eq!(
            parse_default_user_probe("\nWSLD_ID\nbob\n"),
            DefaultUserProbe::Id(Some("bob".into()))
        );
        assert!(parse_set_default_user_output("WSLD_NO_USER\n", "alice").unwrap_err().contains("不存在用户"));
        assert!(parse_set_default_user_output("WSLD_CONF\n[user]\ndefault=alice\n", "alice").is_ok());
        assert!(parse_set_default_user_output("WSLD_CONF\n[user]\ndefault=bob\n", "alice").unwrap_err().contains("不一致"));
    }
}



