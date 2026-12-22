use crate::{platform, AccessPrompt, AppState, Dashboard};
use slint::ComponentHandle;
use std::{
    cell::Cell,
    fs, io,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    rc::Rc,
};

const RELAUNCH: &str = "--elevated-gui";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Ask,
    Standard,
    Admin,
}

impl Mode {
    fn load(path: Option<&Path>) -> Self {
        match path
            .and_then(|p| fs::read_to_string(p).ok())
            .as_deref()
            .map(str::trim)
        {
            Some("standard") => Self::Standard,
            Some("admin") => Self::Admin,
            _ => Self::Ask,
        }
    }

    fn save(self, path: Option<&Path>) -> io::Result<()> {
        let path = path.ok_or(io::ErrorKind::NotFound)?;
        fs::create_dir_all(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
        let text = match self {
            Self::Ask => "ask",
            Self::Standard => "standard",
            Self::Admin => "admin",
        };
        platform::write_text_atomic(path, text)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Start {
    Continue,
    HandedOff,
    Prompt(i32),
}

fn decide(
    elevated: Option<bool>,
    relaunched: bool,
    mode: Mode,
    request: impl FnOnce() -> Start,
) -> Start {
    match (elevated, relaunched, mode) {
        (Some(true), _, _) => Start::Continue,
        (_, true, _) => Start::Prompt(2),
        (None, _, _) | (_, _, Mode::Ask) => Start::Prompt(0),
        (_, _, Mode::Standard) => Start::Continue,
        (_, _, Mode::Admin) => request(),
    }
}

// Ask Windows to elevate only this executable. Never forward a command line,
// a task or an MCP request into the interactive administrator session.
fn request_admin() -> Start {
    use windows_sys::Win32::{
        Foundation::{GetLastError, ERROR_CANCELLED},
        UI::{
            Shell::{ShellExecuteExW, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW},
            WindowsAndMessaging::SW_SHOWNORMAL,
        },
    };
    let Ok(exe) = std::env::current_exe() else {
        return Start::Prompt(2);
    };
    let file: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
    let args: Vec<u16> = RELAUNCH.encode_utf16().chain([0]).collect();
    let mut launch = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC,
        lpVerb: windows_sys::core::w!("runas"),
        lpFile: file.as_ptr(),
        lpParameters: args.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    // SAFETY: all buffers are NUL-terminated and live through the synchronous call.
    if unsafe { ShellExecuteExW(&mut launch) } != 0 {
        Start::HandedOff
    } else if unsafe { GetLastError() } == ERROR_CANCELLED {
        Start::Prompt(1)
    } else {
        Start::Prompt(2)
    }
}

fn choose(
    mode: Mode,
    remember: bool,
    path: Option<&Path>,
    request: impl FnOnce() -> Start,
) -> (Start, bool) {
    let next = match mode {
        Mode::Standard => Start::Continue,
        Mode::Admin => request(),
        Mode::Ask => unreachable!(),
    };
    if matches!(next, Start::Prompt(_)) {
        return (next, false);
    }
    let wanted = if remember { mode } else { Mode::Ask };
    let failed = wanted != Mode::load(path) && wanted.save(path).is_err();
    (next, failed)
}

pub fn prepare(ui: &Dashboard) -> Result<bool, slint::PlatformError> {
    // A portable installation can be shared. Keep consent local to the Windows user.
    let path = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .map(|p| p.join("WSL-Desktop").join("startup-mode.txt"));
    let elevated = wsl_core::process_elevation();
    let app = ui.global::<AppState>();
    app.set_access_level(elevated.map(i32::from).unwrap_or(-1));
    let mode = Mode::load(path.as_deref());
    let relaunched = std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == RELAUNCH);
    match decide(elevated, relaunched, mode, request_admin) {
        Start::Continue => {}
        Start::HandedOff => return Ok(false),
        Start::Prompt(problem) => {
            let prompt = AccessPrompt::new()?;
            prompt.set_dark(ui.get_dark());
            prompt.set_problem(problem);
            prompt.set_unknown(elevated.is_none());
            let weak = prompt.as_weak();
            let result = Rc::new(Cell::new((false, false)));
            let choice = result.clone();
            let target = path.clone();
            prompt.on_choose(move |admin, remember| {
                let Some(dialog) = weak.upgrade() else { return };
                if dialog.get_requesting() {
                    return;
                }
                dialog.set_requesting(true);
                let mode = if admin { Mode::Admin } else { Mode::Standard };
                let (next, failed) = choose(mode, remember, target.as_deref(), request_admin);
                if let Start::Prompt(reason) = next {
                    dialog.set_problem(reason);
                    dialog.set_requesting(false);
                    return;
                }
                choice.set((next == Start::Continue, failed));
                let _ = slint::quit_event_loop();
            });
            prompt.on_cancel(|| {
                let _ = slint::quit_event_loop();
            });
            prompt.run()?;
            let (proceed, failed) = result.get();
            if !proceed {
                return Ok(false);
            }
            app.set_mode_save_failed(failed);
        }
    }

    app.set_startup_mode(Mode::load(path.as_deref()) as i32);
    let weak = ui.as_weak();
    app.on_reset_startup_mode(move || {
        let Some(ui) = weak.upgrade() else { return };
        let app = ui.global::<AppState>();
        let failed = Mode::Ask.save(path.as_deref()).is_err();
        app.set_mode_save_failed(failed);
        if !failed {
            app.set_startup_mode(Mode::Ask as i32);
        }
    });
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_remembered_admin_requests_uac_and_never_loops() {
        let forbidden = || panic!("unexpected elevation");
        assert_eq!(
            decide(Some(false), false, Mode::Ask, forbidden),
            Start::Prompt(0)
        );
        assert_eq!(
            decide(Some(false), false, Mode::Standard, forbidden),
            Start::Continue
        );
        assert_eq!(
            decide(Some(true), true, Mode::Admin, forbidden),
            Start::Continue
        );
        assert_eq!(
            decide(Some(false), true, Mode::Admin, forbidden),
            Start::Prompt(2)
        );
        assert_eq!(
            decide(None, false, Mode::Admin, forbidden),
            Start::Prompt(0)
        );
        assert_eq!(
            decide(Some(false), false, Mode::Admin, || Start::Prompt(1)),
            Start::Prompt(1)
        );
        assert_eq!(
            decide(Some(false), false, Mode::Admin, || Start::HandedOff),
            Start::HandedOff
        );
    }

    #[test]
    fn remember_reset_and_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("startup-mode.txt");
        let path = Some(file.as_path());
        assert_eq!(Mode::load(path), Mode::Ask);
        assert_eq!(
            choose(Mode::Admin, true, path, || Start::Prompt(1)),
            (Start::Prompt(1), false)
        );
        assert!(!file.exists());
        assert_eq!(
            choose(Mode::Admin, true, path, || Start::HandedOff),
            (Start::HandedOff, false)
        );
        assert_eq!(Mode::load(path), Mode::Admin);
        choose(Mode::Standard, false, path, || unreachable!());
        assert_eq!(Mode::load(path), Mode::Ask);
        choose(Mode::Standard, true, path, || unreachable!());
        assert_eq!(Mode::load(path), Mode::Standard);
        Mode::Ask.save(path).unwrap();
        assert_eq!(Mode::load(path), Mode::Ask);
        fs::write(&file, "bad value").unwrap();
        assert_eq!(Mode::load(path), Mode::Ask);
    }
}
