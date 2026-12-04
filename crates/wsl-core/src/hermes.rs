use crate::{act, background_wsl, distributions, run_wsl_for, Action, TaskReporter};
use std::{time::Duration};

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
curl --disable --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
    --connect-timeout 15 --max-time 120 --output "$script" https://hermes-agent.nousresearch.com/install.sh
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
    task.phase("正在专用实例中安装 Hermes，可能需要几分钟", false);
    run_wsl_for(&guest(&name, INSTALL), Duration::from_secs(1800)).map_err(|error| {
        format!("Hermes 安装未完成。安装日志位于该实例当前用户的 ~/.hermes/logs/install.log。\n{error}")
    })?;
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
    command.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    crate::ManagedChild::spawn(&mut command).map_err(|error| format!("不能启动 Hermes 配置面板：{error}"))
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
