use flate2::{write::GzEncoder, Compression};
#[cfg(test)]
use flate2::read::MultiGzDecoder;
#[cfg(test)]
use std::io::BufWriter;
use std::{
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

pub struct TaskProgress {
    pub stage: &'static str,
    pub done: u64,
    pub total: Option<u64>,
    pub can_cancel: bool,
    /// Bytes per second over recent samples; `None` before the first sample.
    pub bytes_per_second: Option<u64>,
}

pub struct TaskReporter<'a> {
    pub cancelled: &'a AtomicBool,
    pub report: &'a dyn Fn(TaskProgress),
    pub scratch: &'a dyn Fn(&Path, bool) -> Result<(), String>,
}

pub(super) struct Scratch {
    directory: Option<tempfile::TempDir>,
    path: PathBuf,
}

impl Scratch {
    pub fn new(parent: &Path, name: &str, task: &TaskReporter<'_>) -> Result<Self, String> {
        let directory = tempfile::Builder::new().prefix("wsl-desktop-stage-").tempdir_in(parent).map_err(archive_error)?;
        let path = directory.path().join(name);
        File::create_new(&path).map_err(archive_error)?;
        (task.scratch)(&path, false)?;
        Ok(Self { directory: Some(directory), path })
    }

    pub fn path(&self) -> &Path { &self.path }

    pub fn retain(&mut self) {
        if let Some(directory) = self.directory.take() { let _ = directory.keep(); }
    }

    pub fn handoff(&self, task: &TaskReporter<'_>) -> Result<(), String> {
        (task.scratch)(&self.path, true)
    }

}

impl TaskReporter<'_> {
    pub fn phase(&self, stage: &'static str, can_cancel: bool) {
        (self.report)(TaskProgress { stage, done: 0, total: None, can_cancel, bytes_per_second: None });
    }

    /// Report a progress sample produced by an external tool.
    ///
    /// Used for `wsl --install`, whose percentage comes from the command's own
    /// output rather than from bytes this crate moved.
    pub fn step(&self, progress: TaskProgress) {
        (self.report)(progress);
    }

    pub fn check_cancelled(&self) -> Result<(), String> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err("任务已取消，未提交输出文件。".into());
        }
        Ok(())
    }
}

/// How hard the gzip stage works. Faster levels trade size for speed, which
/// matters because a 30 GiB distro export takes a long time at maximum.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CompressionLevel {
    Fast,
    Balanced,
    Best,
}

impl CompressionLevel {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "balanced" | "default" => Ok(Self::Balanced),
            "fast" => Ok(Self::Fast),
            "best" => Ok(Self::Best),
            _ => Err("压缩等级须为 fast、balanced 或 best。".into()),
        }
    }

    fn flate(self) -> Compression {
        match self {
            Self::Fast => Compression::fast(),
            Self::Balanced => Compression::default(),
            Self::Best => Compression::best(),
        }
    }
}

pub(super) fn compressed_extension(path: &Path) -> Result<bool, String> {
    let name = path.file_name().and_then(|part| part.to_str()).unwrap_or_default().to_ascii_lowercase();
    if name.ends_with(".tar.gz") || name.ends_with(".tgz") { return Ok(true); }
    if name.ends_with(".tar") { return Ok(false); }
    Err("请选择 .tar、.tar.gz 或 .tgz 文件。".into())
}

pub(super) fn matches_gzip(path: &Path) -> Result<bool, String> {
    let mut bytes = [0; 2];
    let mut file = File::open(path).map_err(archive_error)?;
    // A short file cannot carry the magic number; report that instead of
    // surfacing a raw `failed to fill whole buffer` from read_exact.
    if file.metadata().map_err(archive_error)?.len() < 2 { return Ok(false); }
    file.read_exact(&mut bytes).map_err(archive_error)?;
    Ok(bytes == [0x1f, 0x8b])
}

#[cfg(test)]
fn compress(input: &Path, output: &Path, task: &TaskReporter<'_>) -> Result<(), String> {
    let file = File::open(input).map_err(archive_error)?;
    let total = file.metadata().map_err(archive_error)?.len();
    let mut reader = std::io::BufReader::new(file);
    let mut writer = GzEncoder::new(File::create(output).map_err(archive_error)?, Compression::default());
    transfer(&mut reader, &mut writer, "正在压缩备份", Some(total), task)?;
    writer.finish().and_then(|file| file.sync_all()).map_err(archive_error)
}

pub(super) fn export_gzip(name: &str, output: &Path, level: CompressionLevel, task: &TaskReporter<'_>) -> Result<(), String> {
    let file = File::create(output).map_err(archive_error)?;
    let mut encoder = GzEncoder::new(file, level.flate());
    export_tar_stream(name, &mut encoder, "WSL 正在流式导出并压缩", task)?;
    encoder.finish().and_then(|file| file.sync_all()).map_err(archive_error)
}

pub(super) fn export_tar(
    name: &str, output: &Path, stage: &'static str, task: &TaskReporter<'_>,
) -> Result<(), String> {
    let mut file = File::create(output).map_err(archive_error)?;
    export_tar_stream(name, &mut file, stage, task)?;
    file.sync_all().map_err(archive_error)
}

fn export_tar_stream(
    name: &str, output: &mut impl Write, stage: &'static str, task: &TaskReporter<'_>,
) -> Result<(), String> {
    task.check_cancelled()?;
    let mut child = super::ManagedChild::spawn(&mut super::background_wsl(&["--export", name, "-"])).map_err(|error| format!("无法启动 WSL 流式导出：{error}"))?;
    let mut stream = child.take_stdout().unwrap();
    let mut diagnostics = child.take_stderr().unwrap();
    let aborted = AtomicBool::new(false);
    let cancelled = task.cancelled;
    thread::scope(|scope| {
        let watchdog = scope.spawn(|| {
            let started = Instant::now();
            loop {
                if cancelled.load(Ordering::Acquire) || aborted.load(Ordering::Acquire)
                    || started.elapsed() >= Duration::from_secs(3600)
                {
                    child.stop();
                    if cancelled.load(Ordering::Acquire) {
                        return Err("任务已取消，未提交输出文件。".to_owned());
                    }
                    return Err("WSL 流式导出已中断或超时。".to_owned());
                }
                match child.try_wait() {
                    Ok(Some(status)) => return Ok(status),
                    Ok(None) => thread::sleep(Duration::from_millis(80)),
                    Err(error) => {
                        child.stop();
                        return Err(format!("无法读取 WSL 导出进程：{error}"));
                    }
                }
            }
        });
        let stderr = scope.spawn(|| {
            let mut retained = Vec::new();
            (&mut diagnostics).take(16_384).read_to_end(&mut retained)?;
            std::io::copy(&mut diagnostics, &mut std::io::sink())?;
            Ok::<_, std::io::Error>(retained)
        });
        let copied = transfer(&mut stream, output, stage, None, task);
        if copied.is_err() { aborted.store(true, Ordering::Release); }
        drop(stream);
        let status = watchdog.join().map_err(|_| "无法回收 WSL 导出进程。")?;
        let diagnostics = stderr.join().map_err(|_| "无法读取 WSL 导出错误。")?
            .map_err(archive_error)?;
        task.check_cancelled()?;
        let length = copied?;
        if !status?.success() {
            return Err(format!("WSL 流式导出失败。{}", super::decode(&diagnostics).trim()));
        }
        if length == 0 { return Err("WSL 返回了空备份。".into()); }
        Ok(())
    })
}

#[cfg(test)]
fn decompress(input: &Path, output: &Path, task: &TaskReporter<'_>) -> Result<(), String> {
    let mut reader = MultiGzDecoder::new(File::open(input).map_err(archive_error)?);
    let mut writer = BufWriter::new(File::create(output).map_err(archive_error)?);
    transfer(&mut reader, &mut writer, "正在解压备份", None, task)?;
    writer.flush().map_err(archive_error)?;
    writer.get_ref().sync_all().map_err(archive_error)
}

pub(super) fn copy_virtual_disk(source: &mut File, destination: &mut File, task: &TaskReporter<'_>) -> Result<(), String> {
    let total = source.metadata().map_err(archive_error)?.len();
    transfer(source, destination, "正在复制 VHDX 磁盘", Some(total), task)?;
    destination.sync_all().map_err(archive_error)
}

fn transfer(
    source: &mut impl Read, destination: &mut impl Write, stage: &'static str,
    total: Option<u64>, task: &TaskReporter<'_>,
) -> Result<u64, String> {
    let mut buffer = vec![0; 256 * 1024];
    let mut done = 0;
    (task.report)(TaskProgress { stage, done, total, can_cancel: true, bytes_per_second: None });
    let mut previous = Instant::now();
    // Speed is measured between reports, so it reflects the last 150 ms window
    // rather than an average since the job started.
    let mut last_reported = 0u64;
    loop {
        task.check_cancelled()?;
        let size = source.read(&mut buffer).map_err(archive_error)?;
        if size == 0 { break; }
        destination.write_all(&buffer[..size]).map_err(archive_error)?;
        done += size as u64;
        let elapsed = previous.elapsed();
        if elapsed >= Duration::from_millis(150) {
            let speed = ((done - last_reported) as f64 / elapsed.as_secs_f64()) as u64;
            (task.report)(TaskProgress { stage, done, total, can_cancel: true, bytes_per_second: Some(speed) });
            previous = Instant::now();
            last_reported = done;
        }
    }
    task.check_cancelled()?;
    Ok(done)
}

fn archive_error(error: std::io::Error) -> String { format!("归档读写失败：{error}") }

/// Free bytes available on the volume that holds `path`.
#[cfg(windows)]
pub(super) fn free_space(path: &Path) -> Result<u64, String> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetDiskFreeSpaceExW(directory: *const u16, available: *mut u64, total: *mut u64, free: *mut u64) -> i32;
    }
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if !wide.ends_with(&[0]) { wide.push(0); }
    let (mut available, mut total, mut free) = (0u64, 0u64, 0u64);
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut available, &mut total, &mut free) };
    if ok == 0 { return Err(format!("无法读取 {} 所在磁盘的可用空间。", path.display())); }
    Ok(available)
}

#[cfg(not(windows))]
pub(super) fn free_space(_: &Path) -> Result<u64, String> { Err("仅支持 Windows。".into()) }

/// Ensure `needed` bytes fit in the volume holding `target`, leaving a margin.
pub(super) fn ensure_space(target: &Path, needed: u64, label: &str) -> Result<(), String> {
    let available = free_space(target)?;
    // Keep 512 MiB headroom so the volume does not fill to the byte.
    let margin = 512 * 1024 * 1024;
    if available < needed.saturating_add(margin) {
        return Err(format!(
            "{label}需要约 {:.2} GiB，但 {} 所在磁盘仅剩 {:.2} GiB 可用。请清理磁盘或选择其他位置。",
            needed as f64 / 1073741824.0, target.display(), available as f64 / 1073741824.0
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn interrupted_import_retains_only_its_own_stage() {
        let dir = tempfile::tempdir().unwrap();
        let cancelled = AtomicBool::new(false);
        let task = TaskReporter { cancelled: &cancelled, scratch: &|_, _| Ok(()), report: &|_| {} };
        for interrupted in [true, false] {
            let mut stage = Scratch::new(dir.path(), "clone.tar", &task).unwrap();
            let path = stage.path().to_owned();
            stage.handoff(&task).unwrap();
            if interrupted { stage.retain(); }
            drop(stage);
            assert_eq!(path.exists(), interrupted);
        }
    }

    #[test]
    fn disk_copy_reports_total_and_honors_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.vhdx");
        let data = vec![0x42; 700_000];
        fs::write(&source, &data).unwrap();
        let mut input = File::open(&source).unwrap();
        let mut stage = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
        let cancelled = AtomicBool::new(false);
        let event_seen = AtomicBool::new(false);
        let task = TaskReporter { cancelled: &cancelled, scratch: &|_, _| Ok(()), report: &|event| {
            assert_eq!(event.total, Some(data.len() as u64));
            assert!(event.can_cancel);
            event_seen.store(true, Ordering::Release);
        }};
        copy_virtual_disk(&mut input, stage.as_file_mut(), &task).unwrap();
        assert!(event_seen.load(Ordering::Acquire));
        assert_eq!(fs::read(stage.path()).unwrap(), data);
        let mut input = File::open(&source).unwrap();
        let mut stage = tempfile::NamedTempFile::new_in(dir.path()).unwrap();
        cancelled.store(true, Ordering::Release);
        assert!(copy_virtual_disk(&mut input, stage.as_file_mut(), &task).unwrap_err().contains("取消"));
        assert_eq!(stage.as_file().metadata().unwrap().len(), 0);
        assert_eq!(fs::read(source).unwrap(), data);
    }

    #[test]
    fn gzip_round_trip_and_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let data = vec![0xA5; 800_000];
        let tar = dir.path().join("source.tar");
        let gzip = dir.path().join("source.tar.gz");
        let restored = dir.path().join("restored.tar");
        fs::write(&tar, &data).unwrap();
        let cancelled = AtomicBool::new(false);
        let task = TaskReporter { cancelled: &cancelled, report: &|_| {}, scratch: &|_, _| Ok(()) };
        compress(&tar, &gzip, &task).unwrap();
        assert!(matches_gzip(&gzip).unwrap());
        decompress(&gzip, &restored, &task).unwrap();
        assert_eq!(fs::read(&restored).unwrap(), data);
        let cancel_on_progress = TaskReporter { cancelled: &cancelled, scratch: &|_, _| Ok(()), report: &|_| {
            cancelled.store(true, Ordering::Release);
        }};
        assert!(decompress(&gzip, &restored, &cancel_on_progress).unwrap_err().contains("取消"));
    }
}
