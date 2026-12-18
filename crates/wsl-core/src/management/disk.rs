use super::{
    format_bytes, instance, io_error, path_text, storage, wslconfig::resource_mib,
};
use crate::{
    archive::{self, TaskReporter},
    distributions, run_wsl, run_wsl_cancellable, run_wsl_for, Distribution,
};
use std::{
    fs,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompactMode {
    Offline,
    Sparse,
}

impl CompactMode {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "offline" => Ok(Self::Offline),
            "sparse" => Ok(Self::Sparse),
            other => Err(format!("未知的空间回收模式：{other}")),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Offline => "offline",
            Self::Sparse => "sparse",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VhdxSize {
    pub logical_bytes: u64,
    pub allocated_bytes: u64,
    pub sparse: bool,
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
    pub vhdx_allocated_bytes: Option<u64>,
    pub vhdx_sparse: Option<bool>,
    pub root_usage: Result<Option<RootUsage>, String>,
}

pub fn vhdx_sizes(path: &Path) -> Option<VhdxSize> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let logical_bytes = meta.len();
    #[cfg(windows)]
    {
        use std::os::windows::{ffi::OsStrExt, fs::MetadataExt};
        use windows_sys::Win32::{
            Foundation::GetLastError,
            Storage::FileSystem::{GetCompressedFileSizeW, INVALID_FILE_SIZE},
        };
        const FILE_ATTRIBUTE_SPARSE_FILE: u32 = 0x0000_0200;
        let sparse = (meta.file_attributes() & FILE_ATTRIBUTE_SPARSE_FILE) != 0;
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut high = 0u32;
        let low = unsafe { GetCompressedFileSizeW(wide.as_ptr(), &mut high) };
        let allocated_bytes = if low == INVALID_FILE_SIZE && unsafe { GetLastError() } != 0 {
            logical_bytes
        } else {
            (u64::from(high) << 32) | u64::from(low)
        };
        Some(VhdxSize {
            logical_bytes,
            allocated_bytes,
            sparse,
        })
    }
    #[cfg(not(windows))]
    {
        Some(VhdxSize {
            logical_bytes,
            allocated_bytes: logical_bytes,
            sparse: false,
        })
    }
}

pub fn disk_snapshot(distro: &str) -> Result<DiskSnapshot, String> {
    let row = instance(distro)?;
    disk_snapshot_for(&row)
}

pub fn disk_snapshot_for(row: &Distribution) -> Result<DiskSnapshot, String> {
    let disk = match row.base_path.as_deref() {
        Some(path) if !path.trim().is_empty() => PathBuf::from(path),
        _ => storage(&row.name)?,
    };
    let size = vhdx_sizes(&disk.join("ext4.vhdx"));
    let root_usage = match row.running {
        Some(true) => run_wsl(&["--distribution", &row.name, "--exec", "df", "-Pk", "/"])
            .and_then(|output| parse_root_usage_kib(&output))
            .map(Some),
        _ => Ok(None),
    };
    Ok(DiskSnapshot {
        name: row.name.clone(),
        version: row.version,
        running: row.running,
        storage_path: super::super::display_windows_path(&disk.to_string_lossy()),
        vhdx_bytes: size.map(|s| s.logical_bytes),
        vhdx_allocated_bytes: size.map(|s| s.allocated_bytes),
        vhdx_sparse: size.map(|s| s.sparse),
        root_usage,
    })
}

pub(super) fn format_disk_info(snapshot: &DiskSnapshot) -> Result<String, String> {
    let size = match (snapshot.vhdx_allocated_bytes, snapshot.vhdx_bytes, snapshot.vhdx_sparse) {
        (Some(allocated), Some(logical), Some(sparse)) => {
            let suffix = if sparse { "，稀疏模式" } else { "" };
            format!("{}（逻辑上限 {}{suffix}）", format_bytes(allocated), format_bytes(logical))
        }
        (_, Some(logical), _) => format_bytes(logical),
        _ => "无法读取（可能是 WSL 1 或自定义磁盘）".into(),
    };
    let linux_usage = match (snapshot.running, &snapshot.root_usage) {
        (Some(true), Ok(Some(usage))) => format_root_usage(usage),
        (Some(true), Ok(None)) => "Linux 磁盘用量暂不可用：未找到 Linux 根文件系统。".into(),
        (Some(true), Err(error)) => format!("Linux 磁盘用量暂不可用：{error}"),
        (Some(false), _) => "发行版已停止，启动后可读取 Linux 磁盘用量。".into(),
        (None, _) => "运行状态未知，暂时无法读取 Linux 磁盘用量。".into(),
    };
    Ok(format!("注册目录：{}\n磁盘实际占用：{size}\n{linux_usage}", snapshot.storage_path))
}

fn parse_root_usage_kib(output: &str) -> Result<RootUsage, String> {
    let columns = output
        .lines()
        .find_map(|line| {
            let fields: Vec<_> = line.split_whitespace().collect();
            (fields.len() == 6 && fields[5] == "/").then_some(fields)
        })
        .ok_or("未找到 Linux 根文件系统。")?;
    let parse = |value: &str| value.parse::<u64>().map_err(|_| "无法解析 Linux 磁盘容量。".to_owned());
    Ok(RootUsage {
        total_kib: parse(columns[1])?,
        used_kib: parse(columns[2])?,
        available_kib: parse(columns[3])?,
    })
}

fn format_root_usage(usage: &RootUsage) -> String {
    let gib = |kib: u64| format!("{:.2} GiB", kib as f64 / 1_048_576.0);
    format!(
        "Linux 根文件系统：总容量 {} · 已用 {} · 可用 {}",
        gib(usage.total_kib),
        gib(usage.used_kib),
        gib(usage.available_kib)
    )
}

fn run_fstrim(name: &str, task: &TaskReporter<'_>) -> Result<(), String> {
    let script = "if ! command -v fstrim >/dev/null 2>&1; then printf '__MISSING_FSTRIM__\\n' >&2; exit 127; fi; fstrim -v /";
    match run_wsl_cancellable(
        &["--distribution", name, "--user", "root", "--exec", "/bin/sh", "-c", script],
        Duration::from_secs(600),
        task,
    ) {
        Ok(_) => Ok(()),
        Err(error) if error.starts_with("任务已取消") => Err(error),
        Err(error) if error.contains("__MISSING_FSTRIM__") => Err(
            "发行版内未安装 fstrim，请先安装 util-linux（例如 sudo apt install util-linux）。".into(),
        ),
        Err(error) => Err(format!("执行 fstrim 失败：{error}")),
    }
}

fn stop_distro_and_wait(name: &str) -> Result<(), String> {
    if instance(name)?.running == Some(false) {
        return Ok(());
    }
    run_wsl(&["--terminate", name])?;
    let until = Instant::now() + Duration::from_secs(15);
    loop {
        if instance(name)?.running == Some(false) {
            return Ok(());
        }
        if Instant::now() >= until {
            return Err("发行版尚未确认停止，无法执行空间回收。".into());
        }
        thread::sleep(Duration::from_millis(250));
    }
}

pub(super) fn compact_vhdx(
    distro: &str,
    mode: CompactMode,
    task: &TaskReporter<'_>,
) -> Result<String, String> {
    let row = instance(distro)?;
    if row.version != Some(2) {
        return Err("空间回收需要 WSL 2 发行版。".into());
    }
    let vhdx = storage(&row.name)?.join("ext4.vhdx");
    let before = vhdx_sizes(&vhdx).ok_or_else(|| "找不到该发行版的 VHDX 磁盘文件。".to_owned())?;
    task.check_cancelled()?;

    match mode {
        CompactMode::Sparse => {
            if !before.sparse {
                task.phase("正在停止发行版并启用稀疏 VHDX", false);
                stop_distro_and_wait(&row.name)?;
                run_wsl_for(
                    &["--manage", &row.name, "--set-sparse", "true", "--allow-unsafe"],
                    Duration::from_secs(3600),
                )?;
            }
            task.check_cancelled()?;
            task.phase("正在发行版内释放未使用的数据块（fstrim）", true);
            run_fstrim(&row.name, task)?;
            task.phase("正在停止发行版并核对磁盘占用", false);
            stop_distro_and_wait(&row.name)?;
        }
        CompactMode::Offline => {
            task.phase("正在发行版内释放未使用的数据块（fstrim）", true);
            run_fstrim(&row.name, task)?;
            task.check_cancelled()?;
            task.phase("正在停止发行版以准备离线压缩 VHDX", false);
            stop_distro_and_wait(&row.name)?;
            if !before.sparse {
                task.phase("正在离线压缩虚拟磁盘（VHDX）", false);
                compact_vhdx_offline(&vhdx)?;
            }
        }
    }

    let after = vhdx_sizes(&vhdx).unwrap_or(before);
    Ok(format_compact_result(&row.name, mode, before, after))
}

#[cfg(windows)]
fn compact_vhdx_offline(vhdx: &Path) -> Result<(), String> {
    let target = super::super::display_windows_path(path_text(vhdx)?);
    if target.chars().any(|ch| matches!(ch, '\r' | '\n' | '"') || ch.is_control()) {
        return Err("VHDX 路径包含无法安全传递给压缩工具的字符。".into());
    }
    let stage = tempfile::Builder::new()
        .prefix("wsl-desktop-compact-")
        .tempdir()
        .map_err(io_error)?;
    let target_file = stage.path().join("target.txt");
    let log_file = stage.path().join("output.txt");
    let script_file = stage.path().join("compact.ps1");
    fs::write(&target_file, target.as_bytes()).map_err(io_error)?;

    let ps_script = r#"param(
    [Parameter(Mandatory = $true)][string]$TargetFile,
    [Parameter(Mandatory = $true)][string]$LogFile
)
$ErrorActionPreference = 'Stop'
$vhdx = (Get-Content -Raw -Encoding utf8 $TargetFile).Trim()
$dpScript = Join-Path (Split-Path $TargetFile) 'diskpart.txt'
try {
    if (Get-Command Optimize-VHD -ErrorAction SilentlyContinue) {
        Optimize-VHD -Path $vhdx -Mode Full *>&1 | Out-File -FilePath $LogFile -Encoding utf8
        exit 0
    }
    $lines = @(
        ('select vdisk file="' + $vhdx + '"'),
        'attach vdisk readonly',
        'compact vdisk',
        'detach vdisk'
    )
    [System.IO.File]::WriteAllLines($dpScript, $lines, [System.Text.Encoding]::Default)
    $out = & diskpart.exe /s $dpScript 2>&1
    $code = $LASTEXITCODE
    $out | Out-File -FilePath $LogFile -Encoding utf8
    exit $code
} catch {
    ($_ | Out-String) | Out-File -FilePath $LogFile -Encoding utf8
    exit 1
}
"#;
    let mut ps_bytes = vec![0xEF, 0xBB, 0xBF];
    ps_bytes.extend_from_slice(ps_script.as_bytes());
    fs::write(&script_file, ps_bytes).map_err(io_error)?;

    let exit_code = if is_process_elevated() {
        use std::os::windows::process::CommandExt;
        let output = std::process::Command::new(super::super::system_program("powershell.exe"))
            .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(&script_file)
            .arg("-TargetFile")
            .arg(&target_file)
            .arg("-LogFile")
            .arg(&log_file)
            .creation_flags(0x0800_0000)
            .output()
            .map_err(io_error)?;
        output.status.code().unwrap_or(1) as u32
    } else {
        run_elevated_powershell(&script_file, &target_file, &log_file)?
    };

    if exit_code == 0 {
        return Ok(());
    }
    let log = fs::read_to_string(&log_file).unwrap_or_default();
    let detail = log.trim_start_matches('\u{feff}').trim();
    if detail.is_empty() {
        Err(format!("离线压缩 VHDX 失败（退出码 {exit_code}）。若磁盘仍被占用，请先全部关闭 WSL 后重试。"))
    } else {
        Err(format!("离线压缩 VHDX 失败（退出码 {exit_code}）：\n{detail}"))
    }
}

#[cfg(not(windows))]
fn compact_vhdx_offline(_: &Path) -> Result<(), String> {
    Err("离线压缩 VHDX 仅支持 Windows。".into())
}

#[cfg(windows)]
struct HandleGuard(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(self.0);
            }
        }
    }
}

#[cfg(windows)]
fn is_process_elevated() -> bool {
    use windows_sys::Win32::{
        Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY},
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };
    let mut token = std::ptr::null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return false;
    }
    let _guard = HandleGuard(token);
    let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let mut returned = 0u32;
    let ok = unsafe {
        GetTokenInformation(
            token,
            TokenElevation,
            (&mut elevation as *mut TOKEN_ELEVATION).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut returned,
        )
    };
    ok != 0 && elevation.TokenIsElevated != 0
}

#[cfg(windows)]
fn run_elevated_powershell(
    script: &Path,
    target_file: &Path,
    log_file: &Path,
) -> Result<u32, String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::{
        Foundation::{GetLastError, ERROR_CANCELLED, WAIT_OBJECT_0},
        System::Threading::{GetExitCodeProcess, WaitForSingleObject},
        UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW},
    };
    const SW_HIDE: i32 = 0;

    let quote = |p: &Path| format!("\"{}\"", p.to_string_lossy().replace('"', "\"\""));
    let params = format!(
        "-NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy Bypass -File {} -TargetFile {} -LogFile {}",
        quote(script),
        quote(target_file),
        quote(log_file)
    );
    let wide = |text: &std::ffi::OsStr| -> Vec<u16> { text.encode_wide().chain([0]).collect() };
    let verb = wide(std::ffi::OsStr::new("runas"));
    let file_path = super::super::system_program("powershell.exe");
    let file = wide(file_path.as_os_str());
    let args = wide(std::ffi::OsStr::new(&params));

    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS;
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.lpParameters = args.as_ptr();
    info.nShow = SW_HIDE;

    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        let code = unsafe { GetLastError() };
        if code == ERROR_CANCELLED {
            return Err("已取消管理员授权，离线压缩未执行。".into());
        }
        return Err(format!("无法请求管理员权限执行 VHDX 压缩（错误码 {code}）。"));
    }
    let process = HandleGuard(info.hProcess);
    if process.0.is_null() {
        return Err("未能获取离线压缩进程句柄。".into());
    }
    let wait = unsafe { WaitForSingleObject(process.0, 3_600_000) };
    if wait != WAIT_OBJECT_0 {
        return Err("等待离线压缩 VHDX 完成超时。".into());
    }
    let mut exit_code = 1u32;
    if unsafe { GetExitCodeProcess(process.0, &mut exit_code) } == 0 {
        return Err("无法读取离线压缩进程退出状态。".into());
    }
    Ok(exit_code)
}

fn format_compact_result(
    name: &str,
    mode: CompactMode,
    before: VhdxSize,
    after: VhdxSize,
) -> String {
    let mode_label = match mode {
        CompactMode::Offline => "离线安全压缩",
        CompactMode::Sparse => "稀疏模式",
    };
    if after.allocated_bytes < before.allocated_bytes {
        format!(
            "「{name}」空间回收已完成（{mode_label}）：磁盘实际占用 {} → {}（释放 {}，逻辑上限 {}）。",
            format_bytes(before.allocated_bytes),
            format_bytes(after.allocated_bytes),
            format_bytes(before.allocated_bytes - after.allocated_bytes),
            format_bytes(after.logical_bytes),
        )
    } else {
        format!(
            "「{name}」已完成{mode_label}：磁盘实际占用 {}（逻辑上限 {}，暂无可立即释放的空闲空间）。",
            format_bytes(after.allocated_bytes),
            format_bytes(after.logical_bytes),
        )
    }
}

pub(super) fn move_distro(
    distro: &str,
    destination: &str,
    task: &TaskReporter<'_>,
) -> Result<String, String> {
    let row = instance(distro)?;
    if row.version != Some(2) || row.running != Some(false) {
        return Err("移动需要已停止的 WSL 2 发行版。".into());
    }
    let target = super::lifecycle::new_directory(destination)?;
    // The VHDX is copied before the old one is dropped, so the target
    // volume must hold the whole disk; fail now, not after the copy.
    if let Ok(disk) = storage(&row.name) {
        if let Some(sizes) = vhdx_sizes(&disk.join("ext4.vhdx")) {
            archive::ensure_space(
                target.parent().ok_or("找不到移动目标的上级目录。")?,
                sizes.allocated_bytes.max(sizes.logical_bytes),
                "移动",
            )?;
        }
    }
    task.phase("正在移动发行版，由 WSL 管理磁盘文件", false);
    run_wsl_for(
        &["--manage", &row.name, "--move", path_text(&target)?],
        Duration::from_secs(3600),
    )?;
    Ok(format!(
        "移动已完成。当前注册目录：{}",
        super::super::display_windows_path(&storage(&row.name)?.to_string_lossy())
    ))
}

pub(super) fn resize_distro(
    distro: &str,
    size: &str,
    task: &TaskReporter<'_>,
) -> Result<String, String> {
    let row = instance(distro)?;
    if row.version != Some(2) || distributions()?.iter().any(|d| d.running != Some(false)) {
        return Err("扩容前请先关闭全部 WSL 发行版。所选发行版须为 WSL 2。".into());
    }
    let mb = resource_mib(size)
        .filter(|n| *n > 0)
        .ok_or("请输入大于 0 的有效磁盘容量（如 64 GiB、256GB 或 1TB）。")?;
    let size = format!("{mb}MB");
    task.phase("正在扩展虚拟磁盘，由 WSL 调整文件系统", false);
    run_wsl(&["--shutdown"])?;
    run_wsl_for(&["--manage", &row.name, "--resize", &size], Duration::from_secs(3600))?;
    Ok("虚拟磁盘扩容命令已完成。".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_linux_root_usage_from_posix_df() {
        let output = "文件系统 1024-块 已用 可用 容量 挂载点\n/dev/sdc 8388608 2097152 5242880 29% /\n";
        let usage = parse_root_usage_kib(output).unwrap();
        assert_eq!(
            format_root_usage(&usage),
            "Linux 根文件系统：总容量 8.00 GiB · 已用 2.00 GiB · 可用 5.00 GiB"
        );
        assert!(parse_root_usage_kib("/dev/sdc broken 1 1 29% /").is_err());
    }

    #[test]
    fn formats_compact_results_and_modes() {
        assert_eq!(CompactMode::parse("").unwrap(), CompactMode::Offline);
        assert_eq!(CompactMode::parse("offline").unwrap(), CompactMode::Offline);
        assert_eq!(CompactMode::parse("SPARSE").unwrap(), CompactMode::Sparse);
        assert!(CompactMode::parse("invalid").is_err());

        let before = VhdxSize {
            logical_bytes: 20 * 1024 * 1024 * 1024,
            allocated_bytes: 10 * 1024 * 1024 * 1024,
            sparse: false,
        };
        let after = VhdxSize {
            logical_bytes: 12 * 1024 * 1024 * 1024,
            allocated_bytes: 6 * 1024 * 1024 * 1024,
            sparse: false,
        };
        let shrunk = format_compact_result("Ubuntu", CompactMode::Offline, before, after);
        assert!(shrunk.contains("离线安全压缩"), "{shrunk}");
        assert!(shrunk.contains("释放 4.00 GiB"), "{shrunk}");
        assert!(shrunk.contains("逻辑上限 12.00 GiB"), "{shrunk}");

        // Sparse VHDX often keeps identical logical length while dropping allocated bytes.
        let sparse_after = VhdxSize {
            logical_bytes: 20 * 1024 * 1024 * 1024,
            allocated_bytes: 5 * 1024 * 1024 * 1024,
            sparse: true,
        };
        let sparse_shrunk =
            format_compact_result("Ubuntu", CompactMode::Sparse, before, sparse_after);
        assert!(sparse_shrunk.contains("稀疏模式"), "{sparse_shrunk}");
        assert!(sparse_shrunk.contains("释放 5.00 GiB"), "{sparse_shrunk}");

        let same = format_compact_result("Ubuntu", CompactMode::Sparse, after, after);
        assert!(same.contains("暂无可立即释放的空闲空间"), "{same}");
    }

    #[test]
    fn vhdx_sizes_and_stopped_disk_snapshot_avoid_extra_wsl_calls() {
        let dir = tempfile::tempdir().unwrap();
        let vhdx = dir.path().join("ext4.vhdx");
        fs::write(&vhdx, vec![7u8; 8192]).unwrap();
        let size = vhdx_sizes(&vhdx).unwrap();
        assert_eq!(size.logical_bytes, 8192);
        assert!(size.allocated_bytes > 0);
        assert!(!size.sparse);

        let row = Distribution {
            name: "StoppedDemo".into(),
            version: Some(2),
            running: Some(false),
            default: false,
            base_path: Some(dir.path().to_string_lossy().into_owned()),
            vhdx_bytes: Some(8192),
            vhdx_allocated_bytes: Some(size.allocated_bytes),
        };
        // Stopped distribution snapshot uses row.base_path without calling wsl.exe at all.
        let snap = disk_snapshot_for(&row).unwrap();
        assert_eq!(snap.vhdx_bytes, Some(8192));
        assert_eq!(snap.vhdx_allocated_bytes, Some(size.allocated_bytes));
        assert!(matches!(snap.root_usage, Ok(None)));
        let formatted = format_disk_info(&snap).unwrap();
        assert!(formatted.contains("磁盘实际占用："), "{formatted}");
        assert_eq!(
            super::super::super::display_windows_path(r"\\?\D:\WSL\Ubuntu\ext4.vhdx"),
            r"D:\WSL\Ubuntu\ext4.vhdx"
        );
    }
}
