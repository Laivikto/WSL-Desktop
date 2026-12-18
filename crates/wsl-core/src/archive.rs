use crate::{CancelToken, WaitOutcome};
use flate2::{write::GzEncoder, Compression};
#[cfg(test)]
use flate2::read::MultiGzDecoder;
use std::{
    fs::{File, OpenOptions},
    io::{BufWriter, Read, Write},
    path::{Path, PathBuf},
    sync::mpsc,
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
    pub cancelled: &'a CancelToken,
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
        if self.cancelled.is_cancelled() {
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

struct PipelinedGzipWriter {
    chunks: Option<mpsc::SyncSender<Vec<u8>>>,
    pool: mpsc::Receiver<Vec<u8>>,
    worker: Option<thread::JoinHandle<Result<(), String>>>,
}

impl PipelinedGzipWriter {
    fn new(output: &Path, level: CompressionLevel) -> Result<Self, String> {
        let file = File::create(output).map_err(archive_error)?;
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(4);
        let (ret_tx, ret_rx) = mpsc::sync_channel::<Vec<u8>>(6);
        for _ in 0..4 {
            let _ = ret_tx.try_send(Vec::with_capacity(1024 * 1024));
        }
        let worker = thread::spawn(move || {
            let writer = BufWriter::with_capacity(1024 * 1024, file);
            let mut encoder = GzEncoder::new(writer, level.flate());
            while let Ok(mut buf) = rx.recv() {
                if let Err(error) = encoder.write_all(&buf) {
                    return Err(archive_error(error));
                }
                buf.clear();
                let _ = ret_tx.try_send(buf);
            }
            let writer = encoder.finish().map_err(archive_error)?;
            let file = writer.into_inner().map_err(|e| archive_error(e.into_error()))?;
            file.sync_all().map_err(archive_error)
        });
        Ok(Self {
            chunks: Some(tx),
            pool: ret_rx,
            worker: Some(worker),
        })
    }

    fn finish(mut self) -> Result<(), String> {
        drop(self.chunks.take());
        match self.worker.take() {
            Some(handle) => handle.join().map_err(|_| "压缩线程异常退出。".to_owned())?,
            None => Ok(()),
        }
    }
}

impl Write for PipelinedGzipWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let Some(tx) = &self.chunks else {
            return Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "压缩流已关闭"));
        };
        let mut buf = self.pool.try_recv().unwrap_or_else(|_| Vec::with_capacity(data.len()));
        buf.clear();
        buf.extend_from_slice(data);
        tx.send(buf).map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "压缩线程已终止"))?;
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for PipelinedGzipWriter {
    fn drop(&mut self) {
        drop(self.chunks.take());
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

pub(super) fn export_gzip(name: &str, output: &Path, level: CompressionLevel, task: &TaskReporter<'_>) -> Result<(), String> {
    let mut writer = PipelinedGzipWriter::new(output, level)?;
    let stream_result = export_tar_stream(name, &mut writer, "WSL 正在流式导出并压缩", task);
    let finish_result = writer.finish();
    stream_result?;
    finish_result
}

pub(super) fn export_tar(
    name: &str, output: &Path, stage: &'static str, task: &TaskReporter<'_>,
) -> Result<(), String> {
    let file = File::create(output).map_err(archive_error)?;
    let mut writer = BufWriter::with_capacity(1024 * 1024, file);
    export_tar_stream(name, &mut writer, stage, task)?;
    writer.flush().map_err(archive_error)?;
    let file = writer.into_inner().map_err(|e| archive_error(e.into_error()))?;
    file.sync_all().map_err(archive_error)
}

fn export_tar_stream(
    name: &str, output: &mut impl Write, stage: &'static str, task: &TaskReporter<'_>,
) -> Result<(), String> {
    task.check_cancelled()?;
    let mut child = super::ManagedChild::spawn(&mut super::background_wsl(&["--export", name, "-"])).map_err(|error| format!("无法启动 WSL 流式导出：{error}"))?;
    let mut stream = child.take_stdout().unwrap();
    let mut diagnostics = child.take_stderr().unwrap();
    let aborted = CancelToken::new();
    let cancelled = task.cancelled;
    thread::scope(|scope| {
        let watchdog = scope.spawn(|| {
            match child.wait_exit_any(Duration::from_secs(3600), &[cancelled, &aborted]) {
                Ok(WaitOutcome::Exited(status)) => Ok(status),
                Ok(WaitOutcome::Cancelled) => {
                    child.stop();
                    if cancelled.is_cancelled() {
                        Err("任务已取消，未提交输出文件。".to_owned())
                    } else {
                        Err("WSL 流式导出已中断或超时。".to_owned())
                    }
                }
                Ok(WaitOutcome::TimedOut) => {
                    child.stop();
                    Err("WSL 流式导出已中断或超时。".to_owned())
                }
                Err(error) => {
                    child.stop();
                    Err(format!("无法读取 WSL 导出进程：{error}"))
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
        if copied.is_err() { aborted.cancel(); }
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

#[cfg(windows)]
pub(super) fn copy_virtual_disk(
    source: &Path,
    destination: &Path,
    total: u64,
    task: &TaskReporter<'_>,
) -> Result<(), String> {
    use std::{
        ffi::c_void,
        os::windows::ffi::OsStrExt,
        panic::{catch_unwind, AssertUnwindSafe},
        ptr,
    };
    use windows_sys::Win32::{
        Foundation::{ERROR_REQUEST_ABORTED, E_INVALIDARG},
        Storage::FileSystem::{
            CopyFile2, COPYFILE2_CALLBACK_CHUNK_FINISHED, COPYFILE2_EXTENDED_PARAMETERS,
            COPYFILE2_MESSAGE, COPYFILE2_MESSAGE_ACTION, COPYFILE2_PROGRESS_CANCEL,
            COPYFILE2_PROGRESS_CONTINUE, COPY_FILE_ENABLE_SPARSE_COPY,
        },
    };

    const STAGE: &str = "正在复制 VHDX 磁盘";
    task.check_cancelled()?;
    (task.report)(TaskProgress {
        stage: STAGE,
        done: 0,
        total: Some(total),
        can_cancel: true,
        bytes_per_second: None,
    });

    struct CopyState<'a> {
        task: &'a TaskReporter<'a>,
        total: u64,
        previous: Instant,
        last_reported: u64,
    }

    unsafe extern "system" fn on_progress(
        message: *const COPYFILE2_MESSAGE,
        context: *const c_void,
    ) -> COPYFILE2_MESSAGE_ACTION {
        let state = &mut *(context as *mut CopyState<'_>);
        let result = catch_unwind(AssertUnwindSafe(|| {
            if state.task.cancelled.is_cancelled() {
                return COPYFILE2_PROGRESS_CANCEL;
            }
            let msg = &*message;
            if msg.Type == COPYFILE2_CALLBACK_CHUNK_FINISHED {
                let chunk = msg.Info.ChunkFinished;
                let done = chunk.uliTotalBytesTransferred;
                let total = (chunk.uliTotalFileSize > 0)
                    .then_some(chunk.uliTotalFileSize)
                    .or(Some(state.total));
                let elapsed = state.previous.elapsed();
                if elapsed >= Duration::from_millis(150) {
                    let speed = ((done.saturating_sub(state.last_reported)) as f64
                        / elapsed.as_secs_f64()) as u64;
                    (state.task.report)(TaskProgress {
                        stage: STAGE,
                        done,
                        total,
                        can_cancel: true,
                        bytes_per_second: Some(speed),
                    });
                    state.previous = Instant::now();
                    state.last_reported = done;
                }
            }
            COPYFILE2_PROGRESS_CONTINUE
        }));
        result.unwrap_or(COPYFILE2_PROGRESS_CANCEL)
    }

    let wide = |p: &Path| -> Vec<u16> { p.as_os_str().encode_wide().chain([0]).collect() };
    let src_wide = wide(source);
    let dst_wide = wide(destination);
    let mut pb_cancel: i32 = 0;
    let mut state = CopyState {
        task,
        total,
        previous: Instant::now(),
        last_reported: 0,
    };
    let mut params = COPYFILE2_EXTENDED_PARAMETERS {
        dwSize: size_of::<COPYFILE2_EXTENDED_PARAMETERS>() as u32,
        dwCopyFlags: COPY_FILE_ENABLE_SPARSE_COPY,
        pfCancel: &mut pb_cancel,
        pProgressRoutine: Some(on_progress),
        pvCallbackContext: ptr::from_mut(&mut state).cast(),
    };
    let mut hr = unsafe { CopyFile2(src_wide.as_ptr(), dst_wide.as_ptr(), &params) };
    if hr == E_INVALIDARG {
        params.dwCopyFlags = 0;
        hr = unsafe { CopyFile2(src_wide.as_ptr(), dst_wide.as_ptr(), &params) };
    }
    if hr < 0 {
        let aborted_hr = (0x8007_0000_u32 | ERROR_REQUEST_ABORTED) as i32;
        if task.cancelled.is_cancelled() || hr == aborted_hr {
            return Err("任务已取消，未提交输出文件。".into());
        }
        return Err(archive_error(std::io::Error::from_raw_os_error(hr)));
    }
    task.check_cancelled()?;
    OpenOptions::new()
        .write(true)
        .open(destination)
        .and_then(|file| file.sync_all())
        .map_err(archive_error)
}

#[cfg(not(windows))]
pub(super) fn copy_virtual_disk(
    source: &Path,
    destination: &Path,
    total: u64,
    task: &TaskReporter<'_>,
) -> Result<(), String> {
    let mut input = File::open(source).map_err(archive_error)?;
    let mut output = File::create(destination).map_err(archive_error)?;
    transfer(&mut input, &mut output, "正在复制 VHDX 磁盘", Some(total), task)?;
    output.sync_all().map_err(archive_error)
}

fn transfer(
    source: &mut impl Read, destination: &mut impl Write, stage: &'static str,
    total: Option<u64>, task: &TaskReporter<'_>,
) -> Result<u64, String> {
    let mut buffer = vec![0; 1024 * 1024];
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
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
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
        let cancelled = CancelToken::new();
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
        use std::sync::atomic::{AtomicBool, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.vhdx");
        let data = vec![0x42; 700_000];
        fs::write(&source, &data).unwrap();
        let stage = tempfile::Builder::new()
            .prefix("wsl-clone-")
            .suffix(".vhdx.part")
            .tempfile_in(dir.path())
            .unwrap()
            .into_temp_path();
        let cancelled = CancelToken::new();
        let event_seen = AtomicBool::new(false);
        let task = TaskReporter { cancelled: &cancelled, scratch: &|_, _| Ok(()), report: &|event| {
            assert_eq!(event.total, Some(data.len() as u64));
            assert!(event.can_cancel);
            event_seen.store(true, Ordering::Release);
        }};
        copy_virtual_disk(&source, &stage, data.len() as u64, &task).unwrap();
        assert!(event_seen.load(Ordering::Acquire));
        assert_eq!(fs::read(&stage).unwrap(), data);

        let stage_cancel = tempfile::Builder::new()
            .prefix("wsl-clone-")
            .suffix(".vhdx.part")
            .tempfile_in(dir.path())
            .unwrap()
            .into_temp_path();
        cancelled.cancel();
        assert!(copy_virtual_disk(&source, &stage_cancel, data.len() as u64, &task).unwrap_err().contains("取消"));
        assert_eq!(fs::read(&source).unwrap(), data);
    }

    #[cfg(windows)]
    #[test]
    fn disk_copy_preserves_sparse_allocation() {
        use std::{io::Seek, os::windows::io::AsRawHandle};
        use windows_sys::Win32::System::{Ioctl::FSCTL_SET_SPARSE, IO::DeviceIoControl};

        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("sparse.vhdx");
        {
            let mut file = File::create(&source).unwrap();
            let mut returned = 0u32;
            let ok = unsafe {
                DeviceIoControl(
                    file.as_raw_handle(),
                    FSCTL_SET_SPARSE,
                    std::ptr::null(),
                    0,
                    std::ptr::null_mut(),
                    0,
                    &mut returned,
                    std::ptr::null_mut(),
                )
            };
            assert_ne!(ok, 0, "temp dir filesystem should support sparse files");
            file.set_len(16 * 1024 * 1024).unwrap();
            file.seek(std::io::SeekFrom::End(-4096)).unwrap();
            file.write_all(&[0x5A; 4096]).unwrap();
            file.sync_all().unwrap();
        }
        let stage = tempfile::Builder::new()
            .prefix("wsl-clone-")
            .suffix(".vhdx.part")
            .tempfile_in(dir.path())
            .unwrap()
            .into_temp_path();
        let cancelled = CancelToken::new();
        let task = TaskReporter { cancelled: &cancelled, scratch: &|_, _| Ok(()), report: &|_| {} };
        copy_virtual_disk(&source, &stage, 16 * 1024 * 1024, &task).unwrap();
        let sizes = crate::vhdx_sizes(&stage).unwrap();
        assert_eq!(sizes.logical_bytes, 16 * 1024 * 1024);
        assert!(sizes.sparse, "cloned disk must preserve sparse attribute");
        assert!(sizes.allocated_bytes < sizes.logical_bytes, "allocated={} logical={}", sizes.allocated_bytes, sizes.logical_bytes);
    }

    #[test]
    fn gzip_round_trip_and_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let data = vec![0xA5; 800_000];
        let gzip = dir.path().join("source.tar.gz");
        let cancelled = CancelToken::new();
        let task = TaskReporter { cancelled: &cancelled, report: &|_| {}, scratch: &|_, _| Ok(()) };
        {
            let mut encoder = GzEncoder::new(BufWriter::new(File::create(&gzip).unwrap()), Compression::default());
            let mut slice = &data[..];
            transfer(&mut slice, &mut encoder, "WSL 正在流式导出并压缩", Some(data.len() as u64), &task).unwrap();
            let writer = encoder.finish().unwrap();
            writer.into_inner().unwrap().sync_all().unwrap();
        }
        assert!(matches_gzip(&gzip).unwrap());
        let mut decoder = MultiGzDecoder::new(File::open(&gzip).unwrap());
        let mut restored = Vec::new();
        decoder.read_to_end(&mut restored).unwrap();
        assert_eq!(restored, data);

        let cancel_on_progress = TaskReporter { cancelled: &cancelled, scratch: &|_, _| Ok(()), report: &|_| {
            cancelled.cancel();
        }};
        let mut slice = &data[..];
        let mut sink = std::io::sink();
        assert!(transfer(&mut slice, &mut sink, "WSL 正在流式导出并压缩", None, &cancel_on_progress).unwrap_err().contains("取消"));
    }
}
