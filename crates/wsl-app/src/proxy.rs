use percent_encoding::percent_decode_str;
use serde_json::{json, Value};
use std::{
    fs,
    io::{Read, Write},
    net::{Ipv4Addr, Ipv6Addr},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    time::Instant,
};

const DEFAULT_TEST_URL: &str = "https://www.microsoft.com/";

pub struct Profile {
    pub mode: i32,
    pub address: String,
    pub username: String,
    pub password: String,
    pub bypass: String,
    pub test_url: String,
}

impl Profile {
    pub fn hermes_proxy(&self) -> Result<Option<String>, String> {
        match self.mode {
            0 => Ok(None),
            1 => {
                // Resolve PAC and bypass rules for the pinned installer URL.
                let mut cmd = background(wsl_core::system_program("powershell.exe"));
                cmd.args(["-NoProfile", "-NonInteractive", "-Command", r#"
                    $ErrorActionPreference = 'Stop'
                    $url = [Uri]'@INSTALL_URL@'
                    $proxy = [Net.WebRequest]::GetSystemWebProxy()
                    if (!$proxy.IsBypassed($url)) {
                        $endpoint = $proxy.GetProxy($url)
                        if ($endpoint.UserInfo) { exit 2 }
                        [Console]::Write(('{0}://{1}:{2}' -f $endpoint.Scheme,$endpoint.Host,$endpoint.Port))
                    }"#.replace("@INSTALL_URL@", wsl_core::hermes::INSTALL_URL).as_str()]).stdout(Stdio::piped()).stderr(Stdio::piped());
                let mut child = wsl_core::ManagedChild::spawn(&mut cmd).map_err(|e| e.to_string())?;
                let output = wait_bounded(&mut child, std::time::Duration::from_secs(12))?;
                if output.status.code() == Some(2) { return Err("为保护凭据，Hermes 安装不传递代理账号或密码。请使用无认证代理或直连。".into()); }
                if !output.status.success() { return Err("无法解析 Windows 系统代理。".into()); }
                let endpoint = String::from_utf8_lossy(&output.stdout);
                if endpoint.trim().is_empty() { Ok(None) } else { proxy_endpoint(endpoint.trim()).map(Some) }
            }
            2 if self.username.is_empty() && self.password.is_empty() => proxy_endpoint(&self.address).map(Some),
            _ => Err("为保护凭据，Hermes 安装不传递代理账号或密码。请使用无认证代理或直连。".into()),
        }
    }

    pub fn from_inputs(mode: i32, address: &str, username: &str, password: &str, bypass: &str, test_url: &str) -> Result<Self, String> {
        let test_url = parse_test_url(test_url)?;
        let mut profile = Self {
            mode, address: String::new(), username: String::new(), password: String::new(),
            bypass: String::new(), test_url,
        };
        match mode {
            0 | 1 => {}
            2 => {
                let address = address.trim();
                let (scheme, authority) = address.split_once("://").ok_or("请输入 http://、https:// 或 socks5:// 地址。")?;
                let (username, password) = if let Some((userinfo, endpoint)) = authority.rsplit_once('@') {
                    if !username.is_empty() || !password.is_empty() {
                        return Err("请使用地址内的凭据或下方的账号和密码输入框。".into());
                    }
                    let (user, secret) = userinfo.split_once(':')
                        .unwrap_or((userinfo, ""));
                    profile.address = proxy_endpoint(&format!("{scheme}://{endpoint}"))?;
                    (decode_credential(user)?, decode_credential(secret)?)
                } else {
                    profile.address = proxy_endpoint(address)?;
                    (username.into(), password.into())
                };
                if username.len() > 512 || password.len() > 2048 || username.contains(':')
                    || username.chars().chain(password.chars()).any(char::is_control)
                    || (username.is_empty() && !password.is_empty())
                {
                    return Err("代理凭据格式无效。请填写账号，账号不可含冒号，凭据不可含控制字符。".into());
                }
                profile.username = username;
                profile.password = password;
                profile.bypass = normalize_bypass(bypass)?;
            }
            _ => return Err("请选择代理模式。".into()),
        }
        Ok(profile)
    }

    pub fn load(data: &Path) -> Result<Self, String> {
        match fs::read(data.join("proxy.json")) {
            Ok(raw) => {
                let profile: Value = serde_json::from_slice(&raw).map_err(|error| error.to_string())?;
                let mode = profile["mode"].as_i64().and_then(|mode| i32::try_from(mode).ok()).unwrap_or(-1);
                let password = match profile.get("encrypted_password") {
                    Some(value) => {
                        let encrypted: Vec<u8> = serde_json::from_value(value.clone()).map_err(|error| error.to_string())?;
                        String::from_utf8(password_blob(&encrypted, false)?).map_err(|_| "已保存的代理密码格式无效。")?
                    }
                    None => String::new(),
                };
                Self::from_inputs(
                    mode,
                    profile["address"].as_str().unwrap_or_default(),
                    profile["username"].as_str().unwrap_or_default(),
                    &password,
                    profile["bypass"].as_str().unwrap_or_default(),
                    profile["test_url"].as_str().unwrap_or_default(),
                )
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Self::from_inputs(1, "", "", "", "", ""),
            Err(error) => Err(format!("无法读取代理设置：{error}")),
        }
    }

    pub fn save(&self, data: &Path) -> Result<(), String> {
        let mut file = tempfile::NamedTempFile::new_in(data).map_err(|error| error.to_string())?;
        let mut settings = json!({
            "mode": self.mode, "address": self.address, "username": self.username,
            "bypass": self.bypass, "test_url": self.test_url,
        });
        if !self.password.is_empty() {
            settings["encrypted_password"] = json!(password_blob(self.password.as_bytes(), true)?);
        }
        {
            let mut writer = std::io::BufWriter::new(&mut file);
            serde_json::to_writer(&mut writer, &settings).map_err(|error| error.to_string())?;
            writer.flush().map_err(|error| error.to_string())?;
        }
        file.as_file().sync_all().map_err(|error| error.to_string())?;
        file.persist(data.join("proxy.json")).map_err(|error| error.to_string())?;
        Ok(())
    }

    pub fn probe(&self) -> Result<String, String> {
        let started = Instant::now();
        let (mut command, route) = if self.mode == 1 {
            let mut command = background(wsl_core::system_program("powershell.exe"));
            command.args(["-NoProfile", "-NonInteractive", "-Command", SYSTEM_PROBE])
                .env("WSL_DESKTOP_PROXY_TEST_URL", &self.test_url);
            (command, "Windows 系统设置")
        } else {
            let mut command = background(wsl_core::system_program("curl.exe"));
            command.args(["--disable", "--silent", "--show-error", "--head", "--connect-timeout", "6",
                "--max-time", "12", "--output", "NUL", "--write-out", "%{http_code}\t%{proxy_used}\t%{http_connect}",
                "--proto", "=http,https", "--globoff"]);
            if self.mode == 2 {
                command.args(["--proxy", &self.address, "--noproxy", &self.bypass]);
                if !self.username.is_empty() {
                    command.args(["--config", "-"]).stdin(Stdio::piped());
                }
            } else {
                command.args(["--noproxy", "*"]);
            }
            command.args(["--", &self.test_url]);
            (command, "直连")
        };
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = wsl_core::ManagedChild::spawn(&mut command).map_err(|error| format!("无法启动 Windows 连接测试：{error}"))?;
        let wrote_config = child.take_stdin().map(|mut input| {
            let credential = format!("{}:{}", self.username, self.password).replace('\\', "\\\\").replace('"', "\\\"");
            writeln!(input, "proxy-user = \"{credential}\"")
        });
        let output = wait_bounded(&mut child, PROBE_TIMEOUT)?;
        if wrote_config.is_some_and(|result| result.is_err()) {
            return Err("无法向连接测试进程传递代理凭据。".into());
        }
        let (status, proxy_used) = http_status(&output)?;
        let route = match (self.mode, proxy_used) {
            (2, Some(true)) => "自定义代理",
            (2, Some(false)) => "按绕过名单直连",
            (2, None) => "自定义代理设置",
            _ => route,
        };
        let outcome = if status == 405 { "目标已响应，但不支持 HEAD 探测" } else { "连接成功" };
        Ok(format!("{outcome} · {route} · HTTP {status} · 耗时 {:.1} 秒", started.elapsed().as_secs_f64()))
    }
}

#[cfg(windows)]
fn password_blob(data: &[u8], encrypt: bool) -> Result<Vec<u8>, String> {
    use std::{ptr::{null, null_mut}, slice};
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{CryptProtectData, CryptUnprotectData, CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN},
    };
    if data.is_empty() || data.len() > 8192 {
        return Err("代理密码数据格式无效。".into());
    }
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr().cast_mut() };
    let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: null_mut() };
    // DPAPI reads the input buffer and returns a Windows-owned allocation on success.
    unsafe {
        let result = if encrypt {
            CryptProtectData(&input, null(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut output)
        } else {
            CryptUnprotectData(&input, null_mut(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut output)
        };
        if result == 0 || output.pbData.is_null() {
            return Err(format!("Windows 无法{}代理密码：{}", if encrypt { "保护" } else { "读取" }, std::io::Error::last_os_error()));
        }
        let bytes = slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        Ok(bytes)
    }
}

#[cfg(not(windows))]
fn password_blob(_: &[u8], _: bool) -> Result<Vec<u8>, String> {
    Err("保存代理密码需要 Windows 凭据保护。".into())
}

/// Hard wall for the whole probe, so a stalled DNS lookup or a cold PowerShell
/// start cannot block the worker thread indefinitely.
const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(25);

/// Collect a child's output, killing it once `limit` elapses.
fn wait_bounded(child: &mut wsl_core::ManagedChild, limit: std::time::Duration) -> Result<Output, String> {
    fn drain(mut pipe: impl Read + Send + 'static) -> std::sync::mpsc::Receiver<Vec<u8>> {
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut kept = Vec::new();
            let _ = pipe.by_ref().take(128 * 1024).read_to_end(&mut kept);
            let _ = std::io::copy(&mut pipe, &mut std::io::sink());
            let _ = send.send(kept);
        });
        receive
    }
    let stdout = drain(child.take_stdout().ok_or("无法读取连接测试输出。")?);
    let stderr = drain(child.take_stderr().ok_or("无法读取连接测试错误输出。")?);
    let started = Instant::now();
    match child.wait_exit(limit, None).map_err(|error| format!("无法读取连接测试结果：{error}"))? {
        wsl_core::WaitOutcome::Exited(status) => {
            let read = |pipe: std::sync::mpsc::Receiver<Vec<u8>>| {
                pipe.recv_timeout(limit.saturating_sub(started.elapsed()))
                    .map_err(|_| "读取连接测试输出超时。".to_owned())
            };
            let stdout = read(stdout)?;
            let stderr = read(stderr)?;
            Ok(Output { status, stdout, stderr })
        }
        wsl_core::WaitOutcome::TimedOut | wsl_core::WaitOutcome::Cancelled => {
            child.stop();
            Err("连接测试超时，请检查网络或代理是否响应。".into())
        }
    }
}

fn background(path: PathBuf) -> Command {
    let mut command = Command::new(path);
    command.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command
}

const SYSTEM_PROBE: &str = r#"
$ErrorActionPreference = 'Stop'
# Windows PowerShell 5.1 defaults to TLS 1.0 in some configurations, which the
# test target refuses; enable modern protocols before the request.
try {
    [System.Net.ServicePointManager]::SecurityProtocol = `
        [System.Net.SecurityProtocolType]::Tls12 -bor [System.Net.SecurityProtocolType]::Tls13
} catch {
    [System.Net.ServicePointManager]::SecurityProtocol = [System.Net.SecurityProtocolType]::Tls12
}
$request = [System.Net.WebRequest]::Create($env:WSL_DESKTOP_PROXY_TEST_URL)
$request.Method = 'HEAD'
$request.Timeout = 9000
$request.AllowAutoRedirect = $false
$request.Proxy = [System.Net.WebRequest]::GetSystemWebProxy()
# Authenticated corporate proxies need the interactive credentials; without
# this the probe reports a bare 407 even though the proxy is configured.
$request.Proxy.Credentials = [System.Net.CredentialCache]::DefaultCredentials
try {
    $response = $request.GetResponse()
    try { [Console]::Write([int]$response.StatusCode) } finally { $response.Dispose() }
} catch [System.Net.WebException] {
    if ($_.Exception.Response) {
        try { [Console]::Write([int]$_.Exception.Response.StatusCode) }
        finally { $_.Exception.Response.Dispose() }
    } else {
        [Console]::Write($_.Exception.Status.ToString())
        exit 1
    }
}
"#;

fn http_status(output: &Output) -> Result<(u16, Option<bool>), String> {
    let value = String::from_utf8_lossy(&output.stdout);
    let mut fields = value.trim().split('\t');
    let status = fields.next().unwrap_or_default();
    let proxy_used = match fields.next() { Some("0") => Some(false), Some("1") => Some(true), _ => None };
    let tunnel = fields.next();
    if status == "407" || tunnel == Some("407") {
        return Err("代理拒绝认证。请核对账号、密码和代理的认证方式。".into());
    }
    if output.status.success() {
        if let Ok(code @ 200..=399) = status.parse::<u16>() { return Ok((code, proxy_used)); }
        if status == "405" && tunnel.is_none_or(|code| !code.starts_with('4') && !code.starts_with('5')) {
            return Ok((405, proxy_used));
        }
        if let Ok(code @ 400..=599) = status.parse::<u16>() { return Err(format!("服务器或代理返回 HTTP {code}，请检查代理和目标服务。")); }
    }
    let reason = match (output.status.code(), status) {
        (Some(5 | 6), _) | (_, "NameResolutionFailure" | "ProxyNameResolutionFailure") => "无法解析服务器或代理地址。",
        (Some(7), _) | (_, "ConnectFailure") => "无法连接，请检查主机和端口。",
        (Some(28), _) | (_, "Timeout") => "连接超时。",
        (Some(35 | 60), _) | (_, "TrustFailure" | "SecureChannelFailure") => "HTTPS 验证失败，请检查系统证书和代理配置。",
        (Some(67), _) => "代理拒绝认证。请核对账号和密码。",
        _ => "未收到有效 HTTP 响应，请检查网络和代理。",
    };
    Err(reason.into())
}

fn proxy_endpoint(value: &str) -> Result<String, String> {
    let value = value.trim();
    let (scheme, address) = value.split_once("://").ok_or("请输入 http://、https:// 或 socks5:// 地址。")?;
    let scheme = scheme.to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https" | "socks5" | "socks5h") || address.len() > 270 {
        return Err("不支持此代理地址格式。".into());
    }
    let (host, port) = address.rsplit_once(':').ok_or("代理地址需要明确指定端口。")?;
    let port = port.parse::<u16>().ok().filter(|&value| value > 0).ok_or("代理端口须为 1–65535。")?;
    let valid_host = if let Some(ip) = host.strip_prefix('[').and_then(|part| part.strip_suffix(']')) {
        ip.parse::<Ipv6Addr>().is_ok()
    } else {
        valid_hostname(host)
    };
    if !valid_host {
        return Err("请输入主机名或 IP，地址内不能包含用户名、密码或路径。".into());
    }
    Ok(format!("{scheme}://{host}:{port}"))
}

fn valid_hostname(host: &str) -> bool {
    !host.is_empty() && host.len() <= 253 && host.trim_end_matches('.').split('.').all(|label| {
        (1..=63).contains(&label.len()) && !label.starts_with('-') && !label.ends_with('-')
            && label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    })
}

fn decode_credential(value: &str) -> Result<String, String> {
    if value.bytes().any(|byte| b"@/?#\\".contains(&byte))
        || value.split('%').skip(1).any(|part| !part.as_bytes().get(..2).is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit)))
    {
        return Err("地址中的特殊字符需进行 URL 百分号编码，也可使用单独的凭据输入框。".into());
    }
    percent_decode_str(value).decode_utf8().map(|text| text.into_owned()).map_err(|_| "地址中的凭据编码无效。".into())
}

fn normalize_bypass(value: &str) -> Result<String, String> {
    if value.len() > 4096 {
        return Err("代理绕过名单太长。".into());
    }
    let entries: Vec<_> = value.split(|ch: char| ch.is_whitespace() || matches!(ch, ',' | ';' | '，' | '；'))
        .filter(|entry| !entry.is_empty())
        .collect();
    if entries.as_slice() == ["*"] {
        return Ok("*".into());
    }
    let mut normalized = Vec::new();
    for entry in entries {
        let host = entry.strip_prefix("*.").or_else(|| entry.strip_prefix('.')).unwrap_or(entry);
        let ip = host.strip_prefix('[').and_then(|value| value.strip_suffix(']')).unwrap_or(host);
        // CIDR ranges such as `10.0.0.0/8` are valid bypass entries.
        if let Some((network, bits)) = ip.split_once('/') {
            let prefix = bits.parse::<u8>().ok();
            let valid = network.parse::<std::net::Ipv4Addr>().map(|_| prefix.is_some_and(|bits| bits <= 32))
                .or_else(|_| network.parse::<Ipv6Addr>().map(|_| prefix.is_some_and(|bits| bits <= 128)))
                .unwrap_or(false);
            if !valid { return Err("绕过名单中的网段格式无效，例如 10.0.0.0/8。".into()); }
            normalized.push(format!("{network}/{bits}").to_ascii_lowercase());
        } else if valid_hostname(host) || ip.parse::<Ipv6Addr>().is_ok() || ip.parse::<std::net::Ipv4Addr>().is_ok() {
            normalized.push(ip.trim_end_matches('.').to_ascii_lowercase());
        } else {
            return Err("绕过名单请使用域名、IP、网段或单独的 *，条目之间用逗号分隔。".into());
        }
    }
    Ok(normalized.join(","))
}

fn parse_test_url(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(DEFAULT_TEST_URL.to_owned());
    }
    if value.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
        return Err("请输入完整的 HTTP 或 HTTPS 测试地址。".into());
    }
    let Some((scheme, rest)) = value.split_once("://") else {
        return Err("请输入完整的 HTTP 或 HTTPS 测试地址。".into());
    };
    let scheme = scheme.to_ascii_lowercase();
    if value.len() > 4096 || !matches!(scheme.as_str(), "http" | "https") || rest.contains('#') {
        return Err("测试地址须为 HTTP 或 HTTPS，且不能包含凭据或片段。".into());
    }
    let split_pos = rest.find(['/', '?']).unwrap_or(rest.len());
    let (authority, suffix) = rest.split_at(split_pos);
    if authority.is_empty() || authority.contains('@') {
        return Err("测试地址须为 HTTP 或 HTTPS，且不能包含凭据或片段。".into());
    }
    let (host_valid, norm_authority) = if let Some(inner) = authority.strip_prefix('[') {
        let Some((addr, port_part)) = inner.split_once(']') else {
            return Err("请输入完整的 HTTP 或 HTTPS 测试地址。".into());
        };
        let Ok(ip) = addr.parse::<Ipv6Addr>() else {
            return Err("请输入完整的 HTTP 或 HTTPS 测试地址。".into());
        };
        let norm_port = if port_part.is_empty() {
            String::new()
        } else if let Some(digits) = port_part.strip_prefix(':') {
            let Some(port) = digits.parse::<u16>().ok().filter(|&p| p > 0) else {
                return Err("请输入完整的 HTTP 或 HTTPS 测试地址。".into());
            };
            format!(":{port}")
        } else {
            return Err("请输入完整的 HTTP 或 HTTPS 测试地址。".into());
        };
        (true, format!("[{ip}]{norm_port}"))
    } else {
        let (host, norm_port) = match authority.rsplit_once(':') {
            Some((h, p)) => {
                let Some(port) = p.parse::<u16>().ok().filter(|&v| v > 0) else {
                    return Err("请输入完整的 HTTP 或 HTTPS 测试地址。".into());
                };
                (h, format!(":{port}"))
            }
            None => (authority, String::new()),
        };
        let valid = valid_hostname(host) || host.parse::<Ipv4Addr>().is_ok();
        (valid, format!("{}{norm_port}", host.to_ascii_lowercase()))
    };
    if !host_valid
        || suffix
            .bytes()
            .any(|b| matches!(b, b'\\' | b'<' | b'>' | b'"' | b'{' | b'}' | b'|' | b'^' | b'`'))
    {
        return Err("请输入完整的 HTTP 或 HTTPS 测试地址。".into());
    }
    let normalized_suffix = if suffix.is_empty() {
        "/".to_owned()
    } else if suffix.starts_with('?') {
        format!("/{suffix}")
    } else {
        suffix.to_owned()
    };
    Ok(format!("{scheme}://{norm_authority}{normalized_suffix}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hermes_never_forwards_proxy_credentials() {
        let mut profile = Profile::from_inputs(2, "http://localhost:7890", "alice", "", "", "https://example.com").unwrap();
        assert!(profile.hermes_proxy().is_err());
        profile.username.clear();
        assert_eq!(profile.hermes_proxy().unwrap().as_deref(), Some("http://localhost:7890"));
    }

    #[test]
    fn validates_proxy_addresses() {
        assert_eq!(proxy_endpoint(" SOCKS5://[::1]:7890 ").unwrap(), "socks5://[::1]:7890");
        for invalid in ["http://me:password@localhost:90", "http://localhost:0", "http://a:80/path", "http://-help:80"] {
            assert!(proxy_endpoint(invalid).is_err());
        }
    }

    #[test]
    fn parses_inline_credentials_and_bypass() {
        let profile = Profile::from_inputs(2, "http://name:pa%40ss%3Aword@localhost:80", "", "",
            "*.Example.com，127.0.0.1; [::1]", "").unwrap();
        assert_eq!(profile.address, "http://localhost:80");
        assert_eq!(profile.username, "name");
        assert_eq!(profile.password, "pa@ss:word");
        assert_eq!(profile.bypass, "example.com,127.0.0.1,::1");
        assert_eq!(profile.test_url, DEFAULT_TEST_URL);
        assert!(normalize_bypass("*,example.com").is_err());
        assert!(normalize_bypass("example.com:8080").is_err());
        assert!(parse_test_url("http://user:pass@localhost").is_err());
        assert!(decode_credential("broken%Q").is_err());
        assert!(Profile::from_inputs(2, "http://name:pass@localhost:80", "other", "", "", "").is_err());
    }

    #[test]
    fn accepts_cidr_ranges_and_credentials_without_a_password() {
        // CIDR ranges are standard bypass entries and used to be rejected.
        assert_eq!(normalize_bypass("10.0.0.0/8, 192.168.0.0/16").unwrap(), "10.0.0.0/8,192.168.0.0/16".replace(", ", ","));
        assert_eq!(normalize_bypass("::1/128").unwrap(), "::1/128");
        assert!(normalize_bypass("10.0.0.0/33").is_err(), "prefix out of range");
        assert!(normalize_bypass("example.com/8").is_err(), "not a network");
        // A username without a password is allowed in the inline form too.
        let profile = Profile::from_inputs(2, "http://name@localhost:80", "", "", "", "").unwrap();
        assert_eq!(profile.username, "name");
        assert!(profile.password.is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn migrates_old_settings_and_encrypts_saved_password() {
        let data = tempfile::tempdir().unwrap();
        let path = data.path().join("proxy.json");
        fs::write(&path, r#"{"mode":2,"address":"http://localhost:8080"}"#).unwrap();
        let old = Profile::load(data.path()).unwrap();
        assert_eq!(old.address, "http://localhost:8080");
        assert!(old.password.is_empty());
        let profile = Profile::from_inputs(2, &old.address, "user", "测试-password:123", "localhost", "").unwrap();
        profile.save(data.path()).unwrap();
        let stored = fs::read_to_string(&path).unwrap();
        assert!(stored.contains("encrypted_password"));
        assert!(!stored.contains("测试-password:123"));
        let saved = Profile::load(data.path()).unwrap();
        assert_eq!(saved.password, profile.password);
        assert_eq!(saved.bypass, "localhost");
        old.save(data.path()).unwrap();
        assert!(!fs::read_to_string(&path).unwrap().contains("encrypted_password"));
    }

    #[cfg(windows)]
    #[test]
    fn tests_authenticated_proxy_rejection_and_bypass_over_loopback() {
        use std::{io::{BufRead, BufReader}, net::TcpListener, time::Duration};

        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", server.local_addr().unwrap());
        let worker = std::thread::spawn(move || {
            for attempt in 0..3 {
                let (mut stream, _) = server.accept().unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
                let mut reader = BufReader::new(&stream);
                let mut request = String::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" { break; }
                    request.push_str(&line);
                }
                let status = match attempt {
                    0 => {
                        assert!(request.starts_with("HEAD http://target.invalid/ HTTP/"));
                        assert!(request.lines().any(|line| line == "Proxy-Authorization: Basic dXNlcjpwXCI6c3M="));
                        "204 No Content"
                    }
                    1 => {
                        assert!(request.starts_with("CONNECT target.invalid:443 HTTP/"));
                        "407 Proxy Authentication Required"
                    }
                    _ => {
                        assert!(request.starts_with("HEAD /direct HTTP/"));
                        assert!(!request.contains("Proxy-Authorization"));
                        "200 OK"
                    }
                };
                write!(stream, "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
            }
        });

        let authenticated = Profile::from_inputs(2, &address, "user", "p\\\":ss", "", "http://target.invalid/").unwrap();
        assert!(authenticated.probe().unwrap().contains("自定义代理 · HTTP 204"));
        let rejected = Profile::from_inputs(2, &address, "user", "wrong", "", "https://target.invalid/").unwrap();
        assert!(rejected.probe().unwrap_err().contains("代理拒绝认证"));
        let bypassed = Profile::from_inputs(2, "http://127.0.0.1:1", "user", "secret", "127.0.0.1",
            &format!("{address}/direct")).unwrap();
        assert!(bypassed.probe().unwrap().contains("按绕过名单直连 · HTTP 200"));
        worker.join().unwrap();
    }

    #[test]
    fn parses_test_urls_without_url_crate() {
        assert_eq!(parse_test_url("").unwrap(), DEFAULT_TEST_URL);
        assert_eq!(parse_test_url("HTTPS://Example.COM:8443/path?a=1").unwrap(), "https://example.com:8443/path?a=1");
        assert_eq!(parse_test_url("http://[::1]:8080").unwrap(), "http://[::1]:8080/");
        assert_eq!(parse_test_url("http://127.0.0.1?ok=1").unwrap(), "http://127.0.0.1/?ok=1");
        for bad in [
            "ftp://example.com/",
            "http://user:pass@localhost",
            "https://example.com/#frag",
            "http://example.com:0/",
            "http://example.com:70000/",
            "http://",
            "example.com",
        ] {
            assert!(parse_test_url(bad).is_err(), "expected err for {bad}");
        }
    }
}
