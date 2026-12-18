use crate::{logging, Dashboard};
use slint::ComponentHandle;
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    time::SystemTime,
};

#[cfg(windows)]
use crate::i18n;

pub fn data_dir() -> PathBuf {
    writable_data_dir().0
}

pub fn writable_data_dir() -> (PathBuf, bool) {
    let executable = std::env::current_exe().ok().and_then(|path| path.parent().map(Path::to_owned));
    let writable = |folder: &Path| {
        fs::create_dir_all(folder).is_ok() && tempfile::NamedTempFile::new_in(folder).is_ok()
    };
    if let Some(folder) = executable.filter(|folder| {
        writable(folder) && fs::create_dir_all(folder.join("logs")).is_ok()
    }) {
        return (folder, false);
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).filter(|p| p.is_absolute()) {
        let folder = local.join("WSL-Desktop");
        if writable(&folder) && fs::create_dir_all(folder.join("logs")).is_ok() {
            return (folder, false);
        }
    }
    let temporary = std::env::temp_dir().join("WSL-Desktop");
    if writable(&temporary) && fs::create_dir_all(temporary.join("logs")).is_ok() {
        (temporary, true)
    } else {
        let _ = fs::create_dir_all(std::env::temp_dir().join("logs"));
        (std::env::temp_dir(), true)
    }
}

pub fn write_text_atomic(path: &Path, content: &str) -> std::io::Result<()> {
    let folder = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    let mut file = tempfile::NamedTempFile::new_in(folder)?;
    file.write_all(content.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(windows)]
pub fn pick_path(kind: i32, current: &Path) -> Option<String> {
    let mut dialog = rfd::FileDialog::new();
    if let Some(parent) = current.parent().filter(|path| path.is_absolute() && path.is_dir()) {
        dialog = dialog.set_directory(parent);
    }
    let chosen = match kind {
        0 => dialog
            .set_title(i18n::t("dialog.pick_backup", &[]))
            .add_filter(i18n::t("dialog.filter_backup", &[]), &["tar", "tar.gz", "tgz"])
            .pick_file()?,
        1 => {
            let filename = current
                .file_name()
                .and_then(|part| part.to_str())
                .unwrap_or("wsl-backup.tar.gz");
            let file = dialog
                .set_title(i18n::t("dialog.save_backup", &[]))
                .set_file_name(filename)
                .add_filter(i18n::t("dialog.filter_archive", &[]), &["tar.gz"])
                .add_filter(i18n::t("dialog.filter_tar", &[]), &["tar"])
                .save_file()?;
            let lower = file.file_name().unwrap_or_default().to_string_lossy().to_ascii_lowercase();
            if !lower.ends_with(".tar") && !lower.ends_with(".tar.gz") && !lower.ends_with(".tgz") {
                let mut name = file.into_os_string();
                name.push(".tar.gz");
                PathBuf::from(name)
            } else {
                file
            }
        }
        2 | 3 => {
            let parent = dialog.set_title(i18n::t("dialog.pick_parent", &[])).pick_folder()?;
            let default = i18n::t(if kind == 2 { "dialog.name_move" } else { "dialog.name_new" }, &[]);
            let leaf = current.file_name().and_then(|part| part.to_str()).unwrap_or(&default);
            let mut candidate = parent.join(leaf);
            if candidate.exists() {
                candidate = (2..=1000)
                    .map(|number| parent.join(format!("{leaf}-{number}")))
                    .find(|path| !path.exists())?;
            }
            candidate
        }
        4 => {
            if current.is_dir() {
                dialog = dialog.set_directory(current);
            }
            dialog.set_title(i18n::t("dialog.pick_log_dir", &[])).pick_folder()?
        }
        5 => {
            let parent = dialog.set_title(i18n::t("dialog.pick_install_parent", &[])).pick_folder()?;
            let default = i18n::t("dialog.name_install", &[]);
            let mut candidate = parent.join(&default);
            if candidate.exists() {
                candidate = (2..=1000)
                    .map(|number| parent.join(format!("{default}-{number}")))
                    .find(|path| !path.exists())?;
            }
            candidate
        }
        6 => {
            if current.is_file() {
                if let Some(parent) = current.parent() {
                    dialog = dialog.set_directory(parent);
                }
            }
            dialog
                .set_title(i18n::t("dialog.pick_code", &[]))
                .add_filter(i18n::t("dialog.filter_vscode", &[]), &["exe"])
                .pick_file()?
        }
        _ => return None,
    };
    Some(chosen.to_str()?.to_owned())
}

#[cfg(windows)]
const THEME_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";

#[cfg(windows)]
pub fn windows_prefers_dark() -> Option<bool> {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let key: Vec<u16> = THEME_KEY.encode_utf16().chain([0]).collect();
    let name: Vec<u16> = "AppsUseLightTheme".encode_utf16().chain([0]).collect();
    let mut value = 0u32;
    let mut bytes = size_of::<u32>() as u32;
    let code = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            std::ptr::from_mut(&mut value).cast(),
            &mut bytes,
        )
    };
    (code == 0 && bytes == size_of::<u32>() as u32).then_some(value == 0)
}

#[cfg(not(windows))]
pub fn windows_prefers_dark() -> Option<bool> {
    None
}

#[cfg(windows)]
pub fn copy_to_clipboard(text: &str) -> Result<(), String> {
    #[link(name = "user32")]
    extern "system" {
        fn OpenClipboard(owner: *mut core::ffi::c_void) -> i32;
        fn EmptyClipboard() -> i32;
        fn CloseClipboard() -> i32;
        fn SetClipboardData(format: u32, memory: *mut core::ffi::c_void) -> *mut core::ffi::c_void;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalAlloc(flags: u32, bytes: usize) -> *mut core::ffi::c_void;
        fn GlobalLock(memory: *mut core::ffi::c_void) -> *mut core::ffi::c_void;
        fn GlobalUnlock(memory: *mut core::ffi::c_void) -> i32;
        fn GlobalFree(memory: *mut core::ffi::c_void) -> *mut core::ffi::c_void;
    }
    const GMEM_MOVEABLE: u32 = 0x0002;
    const CF_UNICODETEXT: u32 = 13;
    let mut units: Vec<u16> = text.encode_utf16().collect();
    units.push(0);
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return Err("剪贴板正被其他程序占用。".into());
        }
        let result = (|| {
            if EmptyClipboard() == 0 {
                return Err("无法清空剪贴板。".into());
            }
            let bytes = units.len() * 2;
            let memory = GlobalAlloc(GMEM_MOVEABLE, bytes);
            if memory.is_null() {
                return Err("无法分配剪贴板内存。".into());
            }
            let target = GlobalLock(memory);
            if target.is_null() {
                GlobalFree(memory);
                return Err("无法写入剪贴板内存。".into());
            }
            std::ptr::copy_nonoverlapping(units.as_ptr() as *const u8, target as *mut u8, bytes);
            GlobalUnlock(memory);
            if SetClipboardData(CF_UNICODETEXT, memory).is_null() {
                GlobalFree(memory);
                return Err("无法设置剪贴板内容。".into());
            }
            Ok::<(), String>(())
        })();
        CloseClipboard();
        result
    }
}

#[cfg(not(windows))]
pub fn copy_to_clipboard(_: &str) -> Result<(), String> {
    Err("仅支持 Windows。".into())
}

#[cfg(windows)]
pub fn watch_theme(ui: slint::Weak<Dashboard>) {
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegNotifyChangeKeyValue, RegOpenKeyExW, HKEY_CURRENT_USER, KEY_NOTIFY,
        REG_NOTIFY_CHANGE_LAST_SET,
    };
    std::thread::spawn(move || {
        let path: Vec<u16> = THEME_KEY.encode_utf16().chain([0]).collect();
        let mut key = std::ptr::null_mut();
        unsafe {
            if RegOpenKeyExW(HKEY_CURRENT_USER, path.as_ptr(), 0, KEY_NOTIFY, &mut key) != 0 {
                return;
            }
            while RegNotifyChangeKeyValue(key, 0, REG_NOTIFY_CHANGE_LAST_SET, std::ptr::null_mut(), 0) == 0 {
                if ui
                    .upgrade_in_event_loop(|window| {
                        if window.get_theme_mode() != "system" {
                            return;
                        }
                        if let Some(dark) = windows_prefers_dark() {
                            window.set_dark(dark);
                            apply_dark_titlebar(&window, dark);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
            RegCloseKey(key);
        }
    });
}

#[cfg(windows)]
fn window_handle(ui: &Dashboard) -> Option<windows_sys::Win32::Foundation::HWND> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match ui.window().window_handle().window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get() as _),
        _ => None,
    }
}

#[cfg(windows)]
pub fn apply_dark_titlebar(ui: &Dashboard, dark: bool) {
    #[link(name = "dwmapi")]
    extern "system" {
        fn DwmSetWindowAttribute(
            hwnd: *mut core::ffi::c_void,
            attribute: u32,
            value: *const core::ffi::c_void,
            size: u32,
        ) -> i32;
    }
    let Some(hwnd) = window_handle(ui) else { return };
    let value: i32 = if dark { 1 } else { 0 };
    for attribute in [20u32, 19u32] {
        let result = unsafe {
            DwmSetWindowAttribute(hwnd, attribute, &value as *const i32 as *const core::ffi::c_void, 4)
        };
        if result == 0 {
            break;
        }
    }
}

#[cfg(not(windows))]
pub fn apply_dark_titlebar(_: &Dashboard, _: bool) {}

#[cfg(windows)]
pub fn window_is_attended(ui: &Dashboard) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, IsIconic};
    let Some(hwnd) = window_handle(ui) else { return false };
    unsafe { GetForegroundWindow() == hwnd && IsIconic(hwnd) == 0 }
}

#[cfg(not(windows))]
pub fn window_is_attended(_: &Dashboard) -> bool {
    true
}

pub fn append_log(folder: &Path, status: &str) {
    let data = folder.parent().unwrap_or(folder);
    if let Err(error) = logging::append(data, status) {
        let fallback = folder.join("wsl-desktop.log");
        if let Ok(mut log) = OpenOptions::new().create(true).append(true).open(fallback) {
            let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
            let _ = writeln!(log, "{} [WARN] {status}\\n日志目录不可写：{error}", now.as_secs());
        }
    }
}
