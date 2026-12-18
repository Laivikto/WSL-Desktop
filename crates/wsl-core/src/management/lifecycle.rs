use super::{absolute, base_path_of, format_bytes, instance, io_error, path_text};
use crate::{
    archive::{self, TaskReporter},
    distributions, run_wsl, run_wsl_for, run_wsl_tracked, valid_catalog_id,
};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU8, Ordering},
    time::Duration,
};

fn supports_import_in_place() -> bool {
    static CACHED: AtomicU8 = AtomicU8::new(0);
    match CACHED.load(Ordering::Acquire) {
        1 => return false,
        2 => return true,
        _ => {}
    }
    let Ok(help) = run_wsl(&["--help"]) else { return false };
    let supported = help.contains("--import-in-place");
    CACHED.store(if supported { 2 } else { 1 }, Ordering::Release);
    supported
}

pub(super) fn backup_distro(
    distro: &str,
    archive_path: &str,
    level: &str,
    task: &TaskReporter<'_>,
) -> Result<String, String> {
    let row = instance(distro)?;
    if row.running != Some(false) {
        return Err("为获得一致的备份，请先停止该发行版。".into());
    }
    let output = absolute(archive_path)?;
    let compressed = archive::compressed_extension(&output)?;
    if output.try_exists().map_err(io_error)? {
        return Err("备份文件已存在，请换个文件名。".into());
    }
    let level = archive::CompressionLevel::parse(level)?;
    let parent = output.parent().ok_or("无法获得备份目录。")?;
    let mut source_size = None;
    if let Ok(disk) = base_path_of(&row) {
        if let Ok(length) = fs::metadata(disk.join("ext4.vhdx")).map(|meta| meta.len()) {
            source_size = Some(length);
            archive::ensure_space(parent, length, "备份")?;
        }
    }
    let stage = archive::Scratch::new(
        parent,
        if compressed { "backup.tar.gz" } else { "backup.tar" },
        task,
    )?;
    if compressed {
        archive::export_gzip(&row.name, stage.path(), level, task)?;
    } else {
        archive::export_tar(&row.name, stage.path(), "WSL 正在导出发行版", task)?;
    }
    task.phase("正在提交备份文件", false);
    task.check_cancelled()?;
    let output_size = fs::metadata(stage.path()).map_err(io_error)?.len();
    tempfile::TempPath::try_from_path(stage.path())
        .map_err(io_error)?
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

pub(super) fn restore_distro(
    distro: &str,
    archive_path: &str,
    destination: &str,
    version: &str,
    task: &TaskReporter<'_>,
) -> Result<String, String> {
    let (name, version, target) = import_target(distro, version, destination)?;
    let source = absolute(archive_path)?;
    let compressed = archive::compressed_extension(&source)?;
    if let Ok(length) = fs::metadata(&source).map(|meta| meta.len()) {
        archive::ensure_space(
            target.parent().ok_or("找不到还原目标的上级目录。")?,
            if compressed { length.saturating_mul(3) } else { length },
            "还原",
        )?;
    }
    import_archive(name, version, &target, &source, None, task)
}

pub(super) fn clone_distro(
    source: &str,
    name: &str,
    destination: &str,
    task: &TaskReporter<'_>,
) -> Result<String, String> {
    let row = instance(source)?;
    if row.running != Some(false) {
        return Err("请先停止要克隆的发行版。".into());
    }
    let version = match row.version {
        Some(1) => "1",
        Some(2) => "2",
        _ => return Err("无法确认源发行版的 WSL 版本。".into()),
    };
    let (name, version, target) = import_target(name, version, destination)?;
    let disk = base_path_of(&row).ok().map(|directory| directory.join("ext4.vhdx"));
    if let Some(disk_path) = disk.as_deref() {
        if let Ok(length) = fs::metadata(disk_path).map(|meta| meta.len()) {
            archive::ensure_space(
                target.parent().ok_or("找不到克隆目标的上级目录。")?,
                length.saturating_mul(2),
                "克隆",
            )?;
        }
    }
    if version == "2" {
        task.phase("正在检查 WSL 和虚拟磁盘是否支持快速克隆", false);
        if let Some(disk) = disk.filter(|path| path.is_file()) {
            if supports_import_in_place() {
                return clone_virtual_disk(&row.name, name, &target, &disk, task);
            }
        }
    }
    let mut stage = archive::Scratch::new(
        target.parent().ok_or("找不到克隆目标的上级目录。")?,
        "clone.tar",
        task,
    )?;
    archive::export_tar(&row.name, stage.path(), "正在导出克隆源，源发行版会保留", task)?;
    let backup = stage.path().to_owned();
    import_archive(name, version, &target, &backup, Some(&mut stage), task)
}

pub(super) fn migrate_wsl1(
    source: &str,
    name: &str,
    destination: &str,
    task: &TaskReporter<'_>,
) -> Result<String, String> {
    let row = instance(source)?;
    if row.version != Some(1) || row.running != Some(false) {
        return Err("此入口只搬迁已停止的 WSL 1 发行版。".into());
    }
    let (name, version, target) = import_target(name, "1", destination)?;
    let mut stage = archive::Scratch::new(
        target.parent().ok_or("找不到迁移目标的上级目录。")?,
        "migration.tar",
        task,
    )?;
    archive::export_tar(&row.name, stage.path(), "正在导出 WSL 1，原实例会保留", task)?;
    let backup = stage.path().to_owned();
    import_archive(name, version, &target, &backup, Some(&mut stage), task)?;
    Ok(format!("「{name}」已在新位置通过启动校验。原实例「{}」仍保留，请核对文件与默认用户。", row.name))
}

fn clone_virtual_disk(
    source_name: &str,
    name: &str,
    target: &Path,
    source: &Path,
    task: &TaskReporter<'_>,
) -> Result<String, String> {
    let mut access = fs::OpenOptions::new();
    access.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Allow other readers. Prevent writes or a move until the copy is complete.
        access.share_mode(1);
    }
    let mut source_file = access
        .open(source)
        .map_err(|error| format!("无法以只读方式锁定源磁盘，请确认源发行版已停止：{error}"))?;
    if crate::is_distro_running(source_name)? {
        return Err("源发行版已启动或状态不明确，请停止后重试。".into());
    }
    let total = source_file.metadata().map_err(io_error)?.len();
    let mut signature = [0; 8];
    source_file.read_exact(&mut signature).map_err(io_error)?;
    if &signature != b"vhdxfile" {
        return Err("源磁盘文件缺少有效的 VHDX 签名。".into());
    }

    let parent = target.parent().ok_or("找不到克隆目标的上级目录。")?;
    let staging_dir = tempfile::Builder::new()
        .prefix("wsl-desktop-stage-")
        .tempdir_in(parent)
        .map_err(io_error)?;
    let staging = tempfile::Builder::new()
        .prefix("wsl-clone-")
        .suffix(".vhdx.part")
        .tempfile_in(staging_dir.path())
        .map_err(io_error)?
        .into_temp_path();
    (task.scratch)(&staging, false)?;
    archive::copy_virtual_disk(source, &staging, total, task)?;
    drop(source_file);

    task.phase("正在提交克隆磁盘，随后由 WSL 注册", false);
    task.check_cancelled()?;
    let destination = target.join("ext4.vhdx");
    let disk_arg = path_text(&destination)?;
    fs::create_dir(target).map_err(io_error)?;
    match staging.persist_noclobber(&destination) {
        Ok(()) => {}
        Err(error) => {
            let _ = fs::remove_dir(target);
            return Err(format!("无法保存克隆磁盘：{}", error.error));
        }
    }
    run_wsl_for(&["--import-in-place", name, disk_arg], Duration::from_secs(3600)).map_err(|error| {
        format!(
            "导入未完成。克隆磁盘已保留在 {}，请核对注册状态后再处理。\n{error}",
            destination.display()
        )
    })?;
    task.phase("正在核对新发行版和磁盘位置", false);
    verify_disk_clone(name, &destination)?;
    Ok(format!("「{name}」已通过 VHDX 注册为 WSL 2 新发行版。"))
}

fn verify_disk_clone(name: &str, destination: &Path) -> Result<(), String> {
    let verified = (|| {
        let row = super::registered_instance(name)?;
        let registered = base_path_of(&row)?.join("ext4.vhdx").canonicalize().map_err(io_error)?;
        let expected = destination.canonicalize().map_err(io_error)?;
        Ok::<_, String>(row.version == Some(2) && registered == expected)
    })();
    if !matches!(verified, Ok(true)) {
        return Err(format!(
            "无法确认「{name}」的注册位置或 WSL 版本。克隆磁盘已保留在 {}。",
            destination.display()
        ));
    }
    Ok(())
}

fn import_target<'a>(
    name: &'a str,
    version: &'a str,
    destination: &str,
) -> Result<(&'a str, &'a str, PathBuf), String> {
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
    name: &str,
    version: &str,
    target: &Path,
    source: &Path,
    scratch: Option<&mut archive::Scratch>,
    task: &TaskReporter<'_>,
) -> Result<String, String> {
    task.phase("正在读取备份格式", false);
    if !source.is_file() {
        return Err("找不到指定的备份文件。".into());
    }
    if fs::metadata(source).map_err(io_error)?.len() == 0 {
        return Err("备份文件为空。".into());
    }
    if archive::compressed_extension(source)? && !archive::matches_gzip(source)? {
        return Err("文件名为 .tar.gz，但内容不是 Gzip。".into());
    }
    let source = scratch.as_deref().map_or(source, archive::Scratch::path);
    task.phase("WSL 正在导入并注册发行版", false);
    task.check_cancelled()?;
    let destination_arg = path_text(target)?;
    let input_arg = path_text(source)?;
    if fs::metadata(source).map_err(io_error)?.len() == 0 {
        return Err("备份文件为空。".into());
    }
    fs::create_dir(target).map_err(io_error)?;
    if let Some(stage) = scratch.as_deref() {
        if let Err(error) = stage.handoff(task) {
            let _ = fs::remove_dir(target);
            return Err(error);
        }
    }
    let mut interrupted = false;
    let result = run_wsl_tracked(
        &["--import", name, destination_arg, input_arg, "--version", version],
        Duration::from_secs(3600),
        &mut interrupted,
    );
    if !interrupted && result.is_err() {
        let _ = fs::remove_dir(target);
    }
    let mut warning = String::new();
    if let Some(stage) = scratch {
        if interrupted {
            stage.retain();
        } else if let Err(error) = (task.scratch)(stage.path(), false) {
            warning = format!("\n更新临时归档记录失败：{error}");
        }
    }
    result.map_err(|error| {
        format!("导入未完成。请检查 WSL 注册状态和目标目录后再重试。\n{error}{warning}")
    })?;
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

fn verify_restored(name: &str) -> Result<(), String> {
    let detail = "\n如果启动仍然失败，请检查备份是否完整，并核对目标目录中的 VHDX 文件。";
    let output = run_wsl_for(
        &[
            "--distribution",
            name,
            "--user",
            "root",
            "--exec",
            "/bin/sh",
            "-c",
            "{ test -r /etc/os-release || test -r /usr/lib/os-release; } && printf 'os-release\\n'; if [ -d /bin ] || [ -d /usr/bin ]; then printf 'bin\\n'; fi; id -u",
        ],
        Duration::from_secs(180),
    )
    .map_err(|error| format!("「{name}」已注册，但启动校验失败。{detail}\n{error}"))?;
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

pub(super) fn new_directory(value: &str) -> Result<PathBuf, String> {
    let path = absolute(value)?;
    if path.exists() || !path.parent().is_some_and(Path::is_dir) || path.file_name().is_none() {
        return Err("目标须是尚不存在的目录，且上一级目录已存在。".into());
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    #[test]
    fn rejects_mismatched_unregister_confirmation() {
        let error = super::super::super::unregister("Ubuntu-24.04", "ubuntu-24.04").unwrap_err();
        assert!(error.contains("不一致"), "unexpected: {error}");
    }

    #[test]
    fn accepts_valid_default_user_names() {
        for name in ["alice", "bob_2", "dev-user", "user.name"] {
            assert!(
                name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)),
                "{name}"
            );
        }
        assert!(super::super::super::valid_instance_name("Ubuntu-24.04"));
    }
}
