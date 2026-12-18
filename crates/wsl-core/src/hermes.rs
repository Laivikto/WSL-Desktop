use crate::{act, background_wsl, distributions, run_wsl_for, Action, ManagedChild, TaskReporter, WaitOutcome};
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

pub const INSTALL_URL: &str = "https://raw.githubusercontent.com/NousResearch/hermes-agent/2e0157dd930767521e3f9ed1a7f61a7b59a0576d/scripts/install.sh";

const INSTALL: &str = r#"
set -eu
PATH="$(getconf PATH):$HOME/.local/bin:$HOME/.hermes/bin"
export PATH
if command -v hermes >/dev/null 2>&1; then
    exec hermes --version
fi
if ! command -v curl >/dev/null 2>&1 || ! command -v bash >/dev/null 2>&1 || ! command -v flock >/dev/null 2>&1 || ! command -v sha256sum >/dev/null 2>&1; then
    printf '%s\n' 'The guest requires curl, bash, flock and sha256sum.' >&2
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
# Inherit WSL autoProxy unless an explicit endpoint overrides it.
if [ -n "${WSLD_HERMES_PROXY:-}" ]; then
    case "$WSLD_HERMES_PROXY" in
        socks5://*|socks5h://*) export all_proxy="$WSLD_HERMES_PROXY" ALL_PROXY="$WSLD_HERMES_PROXY" ;;
        *) unset all_proxy ALL_PROXY ;;
    esac
    export https_proxy="$WSLD_HERMES_PROXY" HTTPS_PROXY="$WSLD_HERMES_PROXY"
    export http_proxy="$WSLD_HERMES_PROXY" HTTP_PROXY="$WSLD_HERMES_PROXY"
    if [ -n "${WSLD_HERMES_BYPASS:-}" ]; then
        export no_proxy="$WSLD_HERMES_BYPASS" NO_PROXY="$WSLD_HERMES_BYPASS"
    fi
    unset WSLD_HERMES_PROXY WSLD_HERMES_BYPASS
fi
# Hermes v1.0.0, immutable upstream revision and SHA-256 of scripts/install.sh.
installer="@INSTALL_URL@"
revision=${installer%/scripts/install.sh}
revision=${revision##*/}
curl --disable --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
    --connect-timeout 15 --max-time 120 --output "$script" \
    "$installer" || {
    printf '%s\n' 'Could not download the pinned Hermes installer.' >&2
    exit 1
}
if ! printf '%s  %s\n' 834210f073bf44b46d7831cb909287a5582de9dcad322c76e8fd7a70339faa39 "$script" | sha256sum --check --status; then
    printf '%s\n' 'The Hermes installer did not match the pinned SHA-256.' >&2
    exit 1
fi
bash "$script" --commit "$revision" --non-interactive --skip-browser --skip-computer-use --no-gateway-service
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

pub fn install(task: &TaskReporter<'_>, proxy: Option<(&str, &str)>) -> Result<String, String> {
    let name = target()?;
    if let Some(version) = version(&name)? {
        return Ok(format!("Hermes 已安装 · {version}"));
    }
    task.phase("正在专用实例中安装 Hermes，可能需要几分钟", true);
    if proxy.is_some_and(|(address, _)| address.contains('@')) {
        return Err("Hermes 不接受带凭据的代理地址。".into());
    }
    let script = INSTALL.replace("@INSTALL_URL@", INSTALL_URL);
    let install = guest(&name, &script);
    // The install can legitimately take many minutes, so let the caller cancel
    // it instead of blocking for the full timeout with no way out.
    let timeout = Duration::from_secs(1800);
    let mut command = background_wsl(&install);
    command.env_remove("WSLD_HERMES_PROXY").env_remove("WSLD_HERMES_BYPASS");
    if let Some((address, bypass)) = proxy {
        let mut wslenv = std::env::var("WSLENV").unwrap_or_default();
        if !wslenv.is_empty() { wslenv.push(':'); }
        wslenv.push_str("WSLD_HERMES_PROXY/u:WSLD_HERMES_BYPASS/u");
        command.env("WSLENV", wslenv).env("WSLD_HERMES_PROXY", address).env("WSLD_HERMES_BYPASS", bypass);
    }
    let mut child = ManagedChild::spawn(&mut command).map_err(|error| format!("无法启动 Hermes 安装：{error}"))?;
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
    let status = match child.wait_exit(timeout, Some(task.cancelled)) {
        Ok(WaitOutcome::Exited(status)) => status,
        Ok(WaitOutcome::Cancelled) => {
            child.stop();
            let _ = stdout_thread.join();
            let _ = stderr_thread.join();
            return Err("已请求停止 Hermes 安装。已下载的脚本可能已部分执行，请到专用终端核对。".into());
        }
        Ok(WaitOutcome::TimedOut) => {
            child.stop();
            let _ = stdout_thread.join();
            let _ = stderr_thread.join();
            return Err("等待 Hermes 安装超时。".into());
        }
        Err(error) => {
            child.stop();
            let _ = stdout_thread.join();
            let _ = stderr_thread.join();
            return Err(error.to_string());
        }
    };
    let _ = stdout_thread.join();
    let _ = stderr_thread.join();
    let mut detail = tail.lock().map(|kept| String::from_utf8_lossy(&kept).trim().to_owned()).unwrap_or_default();
    if let Some((address, _)) = proxy {
        detail = detail.replace(address, "[proxy]");
        if is_loopback_proxy(address) {
            detail.push_str("\nWSL 2 NAT 模式下，回环地址指向 Linux。请核对代理是否可从 WSL 访问，或使用镜像网络。");
        }
    }
    if !status.success() {
        return Err(format!("Hermes 安装未完成。安装日志位于该实例当前用户的 ~/.hermes/logs/install.log。\n{detail}"));
    }
    let version = version(&name)?.ok_or("安装程序已退出，但尚未找到 Hermes 启动器。")?;
    Ok(format!("Hermes 已安装 · {version}"))
}

fn is_loopback_proxy(address: &str) -> bool {
    let authority = address.trim().split_once("://").map_or(address.trim(), |(_, rest)| rest);
    let authority = authority.split('/').next().unwrap_or("");
    let authority = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    let host = if let Some(rest) = authority.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    };
    let lower = host.to_ascii_lowercase();
    lower == "localhost" || lower == "::1" || lower == "0.0.0.0" || lower.starts_with("127.")
}

pub fn terminal() -> Result<(), String> { act(&target()?, Action::OpenTerminal) }

pub fn dashboard(port: u16) -> Result<(crate::ManagedChild, std::sync::mpsc::Receiver<String>), String> {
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
    let mut child = crate::ManagedChild::spawn(&mut command)
        .map_err(|error| format!("不能启动 Hermes 配置面板：{error}"))?;
    let pipe = child.take_stderr().ok_or("无法读取 Hermes 配置面板输出。")?;
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || { let _ = send.send(dashboard_error(pipe)); });
    Ok((child, receive))
}

/// Read whatever the panel wrote to stderr so a failure carries a reason.
fn dashboard_error(mut pipe: impl Read) -> String {
    let mut kept = Vec::new();
    let mut buffer = [0; 4096];
    loop {
        match pipe.read(&mut buffer) {
            Ok(0) => break,
            Ok(size) => {
                kept.extend_from_slice(&buffer[..size]);
                if kept.len() > 8192 { let drop = kept.len() - 8192; kept.drain(..drop); }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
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

    #[test]
    fn detects_loopback_proxies_and_exports_socks5h_all_proxy() {
        assert!(INSTALL.contains("socks5://*|socks5h://*)"));
        for address in ["http://localhost", "http://LOCALHOST:7890", "http://[::1]", "http://[::1]:7890", "socks5h://127.0.0.1:1080"] {
            assert!(is_loopback_proxy(address), "{address}");
        }
        assert!(!is_loopback_proxy("http://192.168.1.2:7890"));
    }
}
