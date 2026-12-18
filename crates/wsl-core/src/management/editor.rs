use super::{instance, io_error};
use crate::run_wsl;
use std::{
    ffi::OsStr,
    io::Read,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorInfo {
    pub id: &'static str,
    pub name: &'static str,
    pub wsl_extension: &'static str,
    pub path: PathBuf,
}

#[derive(Debug, Clone, Copy)]
struct EditorSpec {
    id: &'static str,
    name: &'static str,
    folder: &'static str,
    exe: &'static str,
    shim: &'static str,
    wsl_extension: &'static str,
}

const SUPPORTED_EDITORS: &[EditorSpec] = &[
    EditorSpec {
        id: "vscode",
        name: "VS Code",
        folder: "Microsoft VS Code",
        exe: "Code.exe",
        shim: "code.cmd",
        wsl_extension: "ms-vscode-remote.remote-wsl",
    },
    EditorSpec {
        id: "vscode-insiders",
        name: "VS Code Insiders",
        folder: "Microsoft VS Code Insiders",
        exe: "Code - Insiders.exe",
        shim: "code-insiders.cmd",
        wsl_extension: "ms-vscode-remote.remote-wsl",
    },
    EditorSpec {
        id: "cursor",
        name: "Cursor",
        folder: "cursor",
        exe: "Cursor.exe",
        shim: "cursor.cmd",
        wsl_extension: "anysphere.remote-wsl",
    },
    EditorSpec {
        id: "windsurf",
        name: "Windsurf",
        folder: "Windsurf",
        exe: "Windsurf.exe",
        shim: "windsurf.cmd",
        wsl_extension: "ms-vscode-remote.remote-wsl",
    },
    EditorSpec {
        id: "vscodium",
        name: "VSCodium",
        folder: "VSCodium",
        exe: "VSCodium.exe",
        shim: "codium.cmd",
        wsl_extension: "jeanp413.open-remote-wsl",
    },
    EditorSpec {
        id: "antigravity",
        name: "Antigravity",
        folder: "Antigravity",
        exe: "Antigravity.exe",
        shim: "antigravity.cmd",
        wsl_extension: "google.antigravity-remote-wsl",
    },
];

fn editor_install_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        roots.push(PathBuf::from(local).join("Programs"));
    }
    if let Some(programs) = std::env::var_os("ProgramFiles") {
        roots.push(PathBuf::from(programs));
    }
    if let Some(programs) = std::env::var_os("ProgramFiles(x86)") {
        roots.push(PathBuf::from(programs));
    }
    roots
}

fn spec_for_exe(name: &OsStr) -> Option<EditorSpec> {
    let lower = name.to_str()?.to_ascii_lowercase();
    SUPPORTED_EDITORS
        .iter()
        .copied()
        .find(|spec| spec.exe.eq_ignore_ascii_case(&lower))
}

pub fn editor_display_name(path: &Path) -> Option<&'static str> {
    Some(spec_for_exe(path.file_name()?)?.name)
}

pub fn detected_editors() -> Vec<EditorInfo> {
    let roots = editor_install_roots();
    let mut found = Vec::new();
    for &spec in SUPPORTED_EDITORS {
        if let Some(path) = roots
            .iter()
            .map(|root| root.join(spec.folder).join(spec.exe))
            .find(|candidate| candidate.is_file())
        {
            found.push(EditorInfo {
                id: spec.id,
                name: spec.name,
                wsl_extension: spec.wsl_extension,
                path,
            });
        }
    }
    found
}

pub(super) fn open_in_editor(distro: &str, override_path: Option<&str>) -> Result<String, String> {
    let row = instance(distro)?;
    let explicit = override_path.is_some_and(|value| !value.trim().is_empty());
    let (executable, spec) = code_executable(override_path)?;
    // Warn about the missing WSL extension before launching, because the
    // window opens but then fails to connect with a confusing error.
    let extension = ensure_wsl_extension(&executable, spec);
    let uri = code_home_uri(&row.name)?;
    Command::new(&executable)
        .arg("--folder-uri")
        .arg(uri)
        .spawn()
        .map_err(io_error)?;
    Ok(format_editor_launch_result(
        explicit.then_some(&executable),
        spec,
        extension,
    ))
}

fn format_editor_launch_result(
    explicit_path: Option<&Path>,
    spec: EditorSpec,
    extension: Result<bool, String>,
) -> String {
    let editor = spec.name;
    let ext = spec.wsl_extension;
    if let Some(path) = explicit_path {
        let display = path.display();
        match extension {
            Ok(true) => format!("已用 {display} 向 {editor} 发出连接请求，WSL 扩展已安装。"),
            Ok(false) => format!(
                "已用 {display} 向 {editor} 发出连接请求，但尚未安装 WSL 扩展。请在扩展面板安装 {ext}，否则无法连接。"
            ),
            Err(error) => {
                format!("已用 {display} 向 {editor} 发出连接请求。无法确认 WSL 扩展：{error}")
            }
        }
    } else {
        match extension {
            Ok(true) => format!("已向 {editor} 发出连接请求，WSL 扩展已安装。"),
            Ok(false) => format!(
                "已向 {editor} 发出连接请求，但尚未安装 WSL 扩展。请在扩展面板安装 {ext}，否则无法连接。"
            ),
            Err(error) => format!("已向 {editor} 发出连接请求。无法确认 WSL 扩展：{error}"),
        }
    }
}

fn code_home_uri(name: &str) -> Result<String, String> {
    let home = run_wsl(&["--distribution", name, "--exec", "/bin/sh", "-c", "printf '%s' \"$HOME\""])?;
    if !home.starts_with('/') || home.chars().any(char::is_control) {
        return Err("无法读取 Linux 主目录。".into());
    }
    let encode = |text: &str| {
        text.bytes()
            .map(|b| {
                if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                    char::from(b).to_string()
                } else {
                    format!("%{b:02X}")
                }
            })
            .collect::<String>()
    };
    Ok(format!(
        "vscode-remote://wsl+{}{}",
        encode(name),
        home.split('/').map(encode).collect::<Vec<_>>().join("/")
    ))
}

/// Locate an editor executable: an explicit override wins, otherwise the usual
/// per-user and machine-wide install locations are probed.
fn code_executable(override_path: Option<&str>) -> Result<(PathBuf, EditorSpec), String> {
    if let Some(value) = override_path.filter(|value| !value.trim().is_empty()) {
        let path = PathBuf::from(value.trim());
        if !path.is_file() {
            return Err(format!("指定的编辑器可执行文件不存在：{}", path.display()));
        }
        let Some(spec) = path.file_name().and_then(spec_for_exe) else {
            return Err(
                "请选择受支持的编辑器可执行文件（VS Code、Cursor、Windsurf、VSCodium 或 Antigravity）。"
                    .into(),
            );
        };
        return Ok((path, spec));
    }
    let roots = editor_install_roots();
    for &spec in SUPPORTED_EDITORS {
        for root in &roots {
            let path = root.join(spec.folder).join(spec.exe);
            if path.is_file() {
                return Ok((path, spec));
            }
        }
    }
    Err(
        "未在常用安装路径找到受支持的编辑器（VS Code、Cursor、Windsurf、VSCodium 或 Antigravity）。请手动指定编辑器路径。"
            .into(),
    )
}

fn has_wsl_extension(listing: &str) -> bool {
    listing.lines().any(|line| {
        let id = line.trim().split('@').next().unwrap_or("").to_ascii_lowercase();
        id.ends_with("remote-wsl")
    })
}

/// Ask the editor whether a Remote-WSL extension is installed.
fn ensure_wsl_extension(executable: &Path, spec: EditorSpec) -> Result<bool, String> {
    // GUI-subsystem binaries can pop a window or hang on CLI queries; use the
    // headless `bin\*.cmd` shim beside the executable when available.
    let query = cli_shim(executable, spec).unwrap_or_else(|| executable.to_path_buf());
    let mut command = Command::new(&query);
    command
        .args(["--list-extensions", "--show-versions"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let editor = spec.name;
    let mut child = crate::ManagedChild::spawn(&mut command)
        .map_err(|error| format!("无法运行 {editor} 扩展查询：{error}"))?;
    let mut pipe = child
        .take_stdout()
        .ok_or_else(|| format!("无法读取 {editor} 扩展列表。"))?;
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = pipe.read_to_end(&mut bytes);
        bytes
    });
    let start = std::time::Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(io_error)? {
            break status;
        }
        if start.elapsed() >= Duration::from_secs(15) {
            child.stop();
            let _ = reader.join();
            return Err(format!("{editor} 扩展查询超时。"));
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let bytes = reader.join().unwrap_or_default();
    if !status.success() {
        return Err(format!("{editor} 扩展查询没有成功返回。"));
    }
    let listing = String::from_utf8_lossy(&bytes);
    Ok(has_wsl_extension(&listing))
}

/// Locate the command-line shim (`bin\*.cmd`) that ships beside the editor binary.
fn cli_shim(executable: &Path, spec: EditorSpec) -> Option<PathBuf> {
    let folder = executable.parent()?;
    let preferred = folder.join("bin").join(spec.shim);
    if preferred.is_file() {
        return Some(preferred);
    }
    SUPPORTED_EDITORS
        .iter()
        .map(|entry| folder.join("bin").join(entry.shim))
        .find(|path| path.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_all_supported_editors_and_extension_ids() {
        for (exe, expected_name, expected_ext) in [
            ("Code.exe", "VS Code", "ms-vscode-remote.remote-wsl"),
            ("Code - Insiders.exe", "VS Code Insiders", "ms-vscode-remote.remote-wsl"),
            ("Cursor.exe", "Cursor", "anysphere.remote-wsl"),
            ("Windsurf.exe", "Windsurf", "ms-vscode-remote.remote-wsl"),
            ("VSCodium.exe", "VSCodium", "jeanp413.open-remote-wsl"),
            ("Antigravity.exe", "Antigravity", "google.antigravity-remote-wsl"),
        ] {
            let spec = spec_for_exe(OsStr::new(exe)).expect(exe);
            assert_eq!(spec.name, expected_name);
            assert_eq!(spec.wsl_extension, expected_ext);
            assert_eq!(editor_display_name(Path::new(exe)), Some(expected_name));
            let missing_ext_msg = format_editor_launch_result(
                Some(Path::new(exe)),
                spec,
                Ok(false),
            );
            assert!(missing_ext_msg.contains(expected_name), "{missing_ext_msg}");
            assert!(missing_ext_msg.contains(expected_ext), "{missing_ext_msg}");
        }
        assert!(spec_for_exe(OsStr::new("notepad.exe")).is_none());
        assert_eq!(editor_display_name(Path::new("notepad.exe")), None);
        assert!(has_wsl_extension("anysphere.remote-wsl@1.0.0\n"));
        assert!(has_wsl_extension("google.antigravity-remote-wsl@0.1.0\n"));
        assert!(has_wsl_extension("jeanp413.open-remote-wsl@0.2.0\n"));
        assert!(!has_wsl_extension("ms-python.python@2026.1.0\n"));
    }

    #[test]
    fn rejects_unsupported_or_missing_override_path() {
        let missing = code_executable(Some(r"Z:\__missing__\Cursor.exe")).unwrap_err();
        assert!(missing.contains("指定的编辑器可执行文件不存在"), "{missing}");

        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("notepad.exe");
        std::fs::write(&fake, b"stub").unwrap();
        let unsupported = code_executable(fake.to_str()).unwrap_err();
        assert!(unsupported.contains("受支持的编辑器"), "{unsupported}");
    }
}
