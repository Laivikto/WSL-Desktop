use crate::{act, background_wsl, distributions, run_wsl_for, Action, ManagedChild, TaskReporter};
use std::{io::Read, time::Duration};

pub const DISTRO: &str = "Hermes-Agent";

const LAUNCHER: &str = r#"
PATH="$(getconf PATH):$HOME/.local/bin:$HOME/.hermes/bin"
export PATH
if ! command -v hermes >/dev/null 2>&1; then
    printf 'WSLD_HERMES_MISSING\n'
    exit 0
fi
exec hermes "$@"
"#;

const INSTALL: &str = r#"
set -eu
PATH="$(getconf PATH):$HOME/.local/bin:$HOME/.hermes/bin"
export PATH
if command -v hermes >/dev/null 2>&1; then
    exec hermes --version
fi
if ! command -v curl >/dev/null 2>&1 || ! command -v bash >/dev/null 2>&1 || ! command -v flock >/dev/null 2>&1; then
    printf '%s\n' 'The guest requires curl, bash and flock.' >&2
    exit 1
fi
exec 9>"$HOME/.wsl-desktop-hermes-install.lock"
if ! flock -n 9; then
    printf '%s\n' 'A Hermes installation is already running for this user.' >&2
    exit 1
fi
if command -v hermes >/dev/null 2>&1; then
    exec hermes --version
fi
script=$(mktemp)
trap 'rm -f -- "$script"' EXIT
# Honour the proxy the user configured for this app; without this the download
# ignores a working corporate proxy and fails with a bare curl error.
proxy=${HTTPS_PROXY:-${https_proxy:-}}
if [ -n "$proxy" ]; then
    set -- --proxy "$proxy"
else
    set --
fi
curl --disable "$@" --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
    --connect-timeout 15 --max-time 120 --output "$script" https://hermes-agent.nousresearch.com/install.sh
# The upstream installer is fetched over TLS but not signed, so at least refuse
# a response that is not a shell script and record its digest for auditing.
if ! head -c 4096 "$script" | grep -q '^#!.*sh' 2>/dev/null; then
    printf '%s\n' 'The downloaded installer is not a shell script; refusing to run it.' >&2
    exit 1
fi
if command -v sha256sum >/dev/null 2>&1; then
    printf 'installer sha256: %s\n' "$(sha256sum "$script" | cut -d' ' -f1)"
fi
bash "$script" --non-interactive --skip-browser --skip-computer-use
"#;

fn target() -> Result<String, String> {
    let rows = distributions()?;
    let row = rows.iter().find(|row| row.name.eq_ignore_ascii_case(DISTRO))
        .ok_or("还没有 Hermes 专用实例。请先使用可信的 Linux TAR 创建 Hermes-Agent。")?;
    if row.version != Some(2) {
        return Err("Hermes-Agent 须为 WSL 2 发行版。".into());
    }
    Ok(row.name.clone())
}

fn guest<'a>(name: &'a str, script: &'a str) -> [&'a str; 8] {
    ["--distribution", name, "--cd", "~", "--exec", "/bin/sh", "-c", script]
}

fn version(name: &str) -> Result<Option<String>, String> {
    let mut args = guest(name, LAUNCHER).to_vec();
    args.extend(["wsl-desktop-hermes", "--version"]);
    let output = run_wsl_for(&args, Duration::from_secs(30))?;
    parse_version(&output)
}

fn parse_version(output: &str) -> Result<Option<String>, String> {
    if output.lines().any(|line| line.trim() == "WSLD_HERMES_MISSING") {
        return Ok(None);
    }
    let line = output.lines().map(str::trim).find(|line| !line.is_empty())
        .ok_or("Hermes 没有返回版本信息。")?;
    Ok(Some(line.chars().filter(|ch| !ch.is_control()).take(120).collect()))
}

pub fn status() -> Result<Option<String>, String> { version(&target()?) }

pub fn install(task: &TaskReporter<'_>) -> Result<String, String> {
    let name = target()?;
    if let Some(version) = version(&name)? {
        return Ok(format!("Hermes 已安装 · {version}"));
    }
    task.phase("正在专用实例中安装 Hermes，可能需要几分钟", true);
    let install = guest(&name, INSTALL);
    // The install can legitimately take many minutes, so let the caller cancel
    // it instead of blocking for the full timeout with no way out.
    let timeout = Duration::from_secs(1800);
    let mut child = ManagedChild::spawn(&mut background_wsl(&install)).map_err(|error| format!("无法启动 Hermes 安装：{error}"))?;
    let stdout = child.take_stdout().ok_or("无法读取 Hermes 安装输出。")?;
    let stderr = child.take_stderr().ok_or("无法读取 Hermes 安装错误输出。")?;
    let tail = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let capture = |mut pipe: Box<dyn std::io::Read + Send>, tail: std::sync::Arc<std::sync::Mutex<Vec<u8>>>| {
        std::thread::spawn(move || {
            let mut buffer = [0; 4096];
            loop {
                match pipe.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(size) => {
                        if let Ok(mut kept) = tail.lock() {
                            kept.extend_from_slice(&buffer[..size]);
                            // Keep only the tail; an installer can log for minutes.
                            if kept.len() > 16_384 { let drop = kept.len() - 16_384; kept.drain(..drop); }
                        }
                    }
                }
            }
        })
    };
    let stdout_thread = capture(Box::new(stdout), std::sync::Arc::clone(&tail));
    let stderr_thread = capture(Box::new(stderr), std::sync::Arc::clone(&tail));
    let started = std::time::Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|error| error.to_string())? { break status; }
        if task.cancelled.load(std::sync::atomic::Ordering::Acquire) {
            child.stop();
            let _ = stdout_thread.join();
            let _ = stderr_thread.join();
            return Err("已请求停止 Hermes 安装。已下载的脚本可能已部分执行，请到专用终端核对。".into());
        }
        if started.elapsed() >= timeout {
            child.stop();
            let _ = stdout_thread.join();
            let _ = stderr_thread.join();
            return Err("等待 Hermes 安装超时。".into());
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    let _ = stdout_thread.join();
    let _ = stderr_thread.join();
    let detail = tail.lock().map(|kept| String::from_utf8_lossy(&kept).trim().to_owned()).unwrap_or_default();
    if !status.success() {
        return Err(format!("Hermes 安装未完成。安装日志位于该实例当前用户的 ~/.hermes/logs/install.log。\n{detail}"));
    }
    let version = version(&name)?.ok_or("安装程序已退出，但尚未找到 Hermes 启动器。")?;
    Ok(format!("Hermes 已安装 · {version}"))
}

pub fn terminal() -> Result<(), String> { act(&target()?, Action::OpenTerminal) }

pub fn dashboard(port: u16) -> Result<crate::ManagedChild, String> {
    let name = target()?;
    if version(&name)?.is_none() {
        return Err("请先安装 Hermes，再打开配置面板。".into());
    }
    let port = port.to_string();
    let mut args = guest(&name, LAUNCHER).to_vec();
    args.extend(["wsl-desktop-hermes", "dashboard", "--host", "127.0.0.1", "--port", &port, "--no-open"]);
    let mut command = background_wsl(&args);
    // Keep stderr: the panel is a background service, and a silent null here
    // made every startup failure impossible to diagnose.
    command.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped());
    crate::ManagedChild::spawn(&mut command).map_err(|error| format!("不能启动 Hermes 配置面板：{error}"))
}

/// Read whatever the panel wrote to stderr so a failure carries a reason.
pub fn dashboard_error(child: &mut crate::ManagedChild) -> String {
    let Some(mut pipe) = child.take_stderr() else { return String::new() };
    let mut kept = Vec::new();
    let mut buffer = [0; 4096];
    while let Ok(size) = pipe.read(&mut buffer) {
        if size == 0 { break; }
        kept.extend_from_slice(&buffer[..size]);
        if kept.len() > 8192 { let drop = kept.len() - 8192; kept.drain(..drop); }
    }
    String::from_utf8_lossy(&kept).trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_launcher_presence_without_confusing_empty_output_with_missing() {
        assert_eq!(parse_version("WSLD_HERMES_MISSING\r\n").unwrap(), None);
        assert_eq!(parse_version("\nHermes Agent 1.0\n").unwrap().as_deref(), Some("Hermes Agent 1.0"));
        assert!(parse_version(" \n").is_err());
        assert_eq!(guest(DISTRO, LAUNCHER)[1], "Hermes-Agent");
    }
}
