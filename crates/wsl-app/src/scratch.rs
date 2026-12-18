use serde_json::{json, Value};
use std::{fs, path::Path};

pub fn capture(path: &Path) -> Result<Value, String> {
    let path = path.canonicalize().map_err(error_text)?;
    let (parent, _) = paths(&path)?;
    let directory = windows::open(parent, true, false).map_err(error_text)?;
    let file = windows::open(&path, false, false).map_err(error_text)?;
    Ok(json!({
        "path": path, "directory_id": windows::identity(&directory, true).map_err(error_text)?,
        "file_id": windows::identity(&file, false).map_err(error_text)?,
        "handed_off": false,
    }))
}

pub fn recover(record: &Value) -> Result<bool, String> {
    let path = record["path"].as_str().map(Path::new).ok_or("临时文件记录缺少路径。")?;
    let (parent, _) = paths(path)?;
    let directory = match windows::open(parent, true, true) {
        Ok(handle) => handle,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error_text(error)),
    };
    if record["directory_id"] != windows::identity(&directory, true).map_err(error_text)? {
        return Err("临时目录身份已变化，已保留。".into());
    }
    let mut removed = false;
    match windows::open(path, false, true) {
        Ok(file) => {
            if record["file_id"] != windows::identity(&file, false).map_err(error_text)? {
                return Err("临时文件身份已变化，已保留。".into());
            }
            windows::remove(&file).map_err(error_text)?;
            removed = true;
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error_text(error)),
    }
    let owned_stage = parent.file_name().and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("wsl-desktop-stage-"));
    if owned_stage && fs::read_dir(parent).map_err(error_text)?.next().is_none() {
        windows::remove(&directory).map_err(error_text)?;
        removed = true;
    }
    Ok(removed)
}

fn paths(path: &Path) -> Result<(&Path, &str), String> {
    let parent = path.parent().ok_or("找不到临时目录。")?;
    let leaf = path.file_name().and_then(|value| value.to_str()).unwrap_or_default();
    if !path.is_absolute() || !is_managed_leaf(leaf) {
        return Err("路径不符合应用临时归档的规则。".into());
    }
    Ok((parent, leaf))
}

/// Staged archives live in a `wsl-desktop-stage-*` directory; a fast-clone
/// staging disk is created next to the clone target instead, so both shapes
/// are accepted while anything else stays refused.
fn is_managed_leaf(leaf: &str) -> bool {
    if matches!(leaf, "backup.tar" | "backup.tar.gz" | "clone.tar" | "migration.tar" | "restore.tar") {
        return true;
    }
    leaf.starts_with("wsl-clone-") && leaf.ends_with(".vhdx.part") && leaf.len() > "wsl-clone-.vhdx.part".len()
}

fn error_text(error: impl std::fmt::Display) -> String { format!("无法安全回收临时归档：{error}") }

#[cfg(all(test, windows))]
#[test]
fn recovers_legacy_clone_file_without_removing_its_parent() {
    let parent = tempfile::tempdir().unwrap();
    let disk = parent.path().join("wsl-clone-test.vhdx.part");
    fs::write(&disk, b"partial clone").unwrap();
    let record = capture(&disk).unwrap();
    assert!(recover(&record).unwrap());
    assert!(!disk.exists());
    assert!(parent.path().is_dir());
}

#[cfg(all(test, windows))]
#[test]
fn copy_file_2_overwrite_preserves_scratch_identity_for_recovery() {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        CopyFile2, COPYFILE2_EXTENDED_PARAMETERS, COPY_FILE_ENABLE_SPARSE_COPY,
    };

    let parent = tempfile::tempdir().unwrap();
    let src = parent.path().join("src.vhdx");
    fs::write(&src, b"vhdxfile-payload").unwrap();
    let staging = tempfile::Builder::new()
        .prefix("wsl-clone-")
        .suffix(".vhdx.part")
        .tempfile_in(parent.path())
        .unwrap()
        .into_temp_path();
    let record = capture(&staging).unwrap();
    let wide = |p: &Path| -> Vec<u16> { p.as_os_str().encode_wide().chain([0]).collect() };
    let params = COPYFILE2_EXTENDED_PARAMETERS {
        dwSize: size_of::<COPYFILE2_EXTENDED_PARAMETERS>() as u32,
        dwCopyFlags: COPY_FILE_ENABLE_SPARSE_COPY,
        ..Default::default()
    };
    let hr = unsafe { CopyFile2(wide(&src).as_ptr(), wide(&staging).as_ptr(), &params) };
    assert!(hr >= 0, "CopyFile2 hr={hr:#x}");
    assert!(recover(&record).unwrap(), "CopyFile2 must preserve file identity for scratch recovery");
    assert!(!staging.exists());
}

#[cfg(windows)]
mod windows {
    use std::{fs::{File, OpenOptions}, io, os::windows::{fs::OpenOptionsExt, io::AsRawHandle}, path::Path};
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, SetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
        DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        FILE_SHARE_READ, FILE_SHARE_WRITE, FileDispositionInfo,
    };

    pub fn open(path: &Path, directory: bool, delete: bool) -> io::Result<File> {
        let flags = FILE_FLAG_OPEN_REPARSE_POINT | if directory { FILE_FLAG_BACKUP_SEMANTICS } else { 0 };
        let access = FILE_READ_ATTRIBUTES | if delete { DELETE } else { 0 };
        OpenOptions::new().access_mode(access).share_mode(if delete && !directory { 0 } else { FILE_SHARE_READ | FILE_SHARE_WRITE })
            .custom_flags(flags).open(path)
    }

    pub fn identity(file: &File, directory: bool) -> io::Result<String> {
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
            || (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0) != directory
            || (info.nFileIndexHigh == 0 && info.nFileIndexLow == 0)
        {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "路径类型异常或存储卷无法提供文件身份"));
        }
        Ok(format!("{:08x}:{:08x}{:08x}:{:08x}{:08x}", info.dwVolumeSerialNumber,
            info.nFileIndexHigh, info.nFileIndexLow, info.ftCreationTime.dwHighDateTime, info.ftCreationTime.dwLowDateTime))
    }

    pub fn remove(file: &File) -> io::Result<()> {
        let info = FILE_DISPOSITION_INFO { DeleteFile: true };
        if unsafe { SetFileInformationByHandle(file.as_raw_handle(), FileDispositionInfo,
            (&raw const info).cast(), size_of::<FILE_DISPOSITION_INFO>() as u32) } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(not(windows))]
mod windows {
    use std::{fs::File, io, path::Path};
    pub fn open(_: &Path, _: bool, _: bool) -> io::Result<File> { Err(io::ErrorKind::Unsupported.into()) }
    pub fn identity(_: &File, _: bool) -> io::Result<String> { Err(io::ErrorKind::Unsupported.into()) }
    pub fn remove(_: &File) -> io::Result<()> { Err(io::ErrorKind::Unsupported.into()) }
}
