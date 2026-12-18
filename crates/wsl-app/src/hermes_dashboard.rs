use std::{
    io::{Read, Write},
    net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream},
    sync::Mutex,
    thread,
    time::{Duration, Instant},
};

pub struct Session {
    child: wsl_core::ManagedChild,
    diagnostics: std::sync::mpsc::Receiver<String>,
    port: u16,
}

pub fn active_port(session: &Mutex<Option<Session>>) -> String {
    session.lock().ok().and_then(|mut slot| {
        let active = slot.as_mut()?;
        active.child.try_wait().ok()?.is_none().then(|| active.port.to_string())
    }).unwrap_or_default()
}

pub fn stop(session: &Mutex<Option<Session>>) -> Result<String, String> {
    let active = session.lock().map_err(|_| "无法访问配置面板会话。")?.take();
    if let Some(mut active) = active { active.child.stop(); }
    Ok("配置面板已停止。".into())
}

pub fn open(session: &Mutex<Option<Session>>) -> Result<String, String> {
    // Reuse a healthy panel without holding the lock during the wait below.
    {
        let mut slot = session.lock().map_err(|_| "无法访问配置面板会话。")?;
        if let Some(active) = slot.as_mut() {
            if active.child.try_wait().map_err(|e| e.to_string())?.is_none() {
                let port = active.port;
                drop(slot);
                if ready(port) { return show(port); }
                thread::sleep(Duration::from_millis(300));
                if ready(port) { return show(port); }
                return Err("配置面板暂未响应，请稍后重试或停止面板后重新打开。".into());
            }
        }
        slot.take();
    }
    for attempt in 0..3 {
        match launch(session) {
            Err(error) if attempt < 2 && ["address already in use", "errno 98", "eaddrinuse"]
                .iter().any(|marker| error.to_ascii_lowercase().contains(marker)) => continue,
            result => return result,
        }
    }
    unreachable!()
}

fn launch(session: &Mutex<Option<Session>>) -> Result<String, String> {
    let chosen = port().map_err(|error| format!("无法分配 Hermes 本地端口：{error}"))?;
    let (child, diagnostics) = wsl_core::hermes::dashboard(chosen)?;
    let mut active = Session { child, diagnostics, port: chosen };
    let until = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(status) = active.child.try_wait().map_err(|error| error.to_string())? {
            let detail = active.diagnostics.recv_timeout(Duration::from_secs(1)).unwrap_or_default();
            return Err(if detail.is_empty() {
                format!("Hermes 配置面板提前退出（{status}）。可从专用终端查看 Hermes 的启动提示。")
            } else {
                format!("Hermes 配置面板提前退出（{status}）。\n{detail}")
            });
        }
        if ready(active.port) {
            let port = active.port;
            session.lock().map_err(|_| "无法访问配置面板会话。")?.replace(active);
            return show(port);
        }
        if Instant::now() >= until {
            active.child.stop();
            let detail = active.diagnostics.recv_timeout(Duration::from_secs(1)).unwrap_or_default();
            return Err(if detail.is_empty() {
                "等待本机 Hermes 配置面板超时。请检查 WSL 本机端口转发和 Hermes 的安装状态。".into()
            } else {
                format!("等待本机 Hermes 配置面板超时。\n{detail}")
            });
        }
        thread::sleep(Duration::from_millis(250));
    }
}

/// Pick a loopback port for the panel.
///
/// A Windows bind only proves the port is free on the Windows side; the panel
/// binds inside the distribution.
fn port() -> std::io::Result<u16> {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .and_then(|reservation| reservation.local_addr())
        .map(|address| address.port())
}

fn ready(port: u16) -> bool {
    // The panel is polled while it starts; a short timeout keeps the UI
    // responsive. Tests inject a longer one because parallel test threads can
    // delay the local server past the production budget.
    ready_with_timeout(port, Duration::from_secs(2))
}

fn ready_with_timeout(port: u16, timeout: Duration) -> bool {
    let address = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
    let Ok(mut stream) = TcpStream::connect_timeout(&address.into(), timeout) else { return false };
    if stream.set_read_timeout(Some(timeout)).is_err()
        || stream.set_write_timeout(Some(timeout)).is_err()
        || write!(stream, "GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n").is_err()
    {
        return false;
    }
    let mut response = [0; 13];
    if stream.read_exact(&mut response).is_err()
        || !matches!(&response[..9], b"HTTP/1.0 " | b"HTTP/1.1 ")
        || !matches!(response[12], b' ' | b'\r')
        || !response[9..12].iter().all(u8::is_ascii_digit)
    {
        return false;
    }
    matches!(response[9], b'2' | b'3') || matches!(&response[9..12], b"401" | b"403")
}

fn show(port: u16) -> Result<String, String> {
    let url = format!("http://127.0.0.1:{port}/");
    open_browser(&url)?;
    Ok(format!("已打开 Hermes 配置面板 · {url}"))
}

#[cfg(windows)]
fn open_browser(url: &str) -> Result<(), String> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL};

    let url: Vec<u16> = url.encode_utf16().chain([0]).collect();
    let result = unsafe { ShellExecuteW(null_mut(), null(), url.as_ptr(), null(), null(), SW_SHOWNORMAL) };
    if result as isize <= 32 { return Err("配置面板已启动，但 Windows 无法打开默认浏览器。".into()); }
    Ok(())
}

#[cfg(not(windows))]
fn open_browser(_: &str) -> Result<(), String> { Err("需要在 Windows 上打开配置面板。".into()) }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waits_for_successful_http_response() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            for status in ["503 Busy", "2xx Invalid", "401 Unauthorized", "200 OK"] {
                let (mut client, _) = listener.accept().unwrap();
                client.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                let mut reader = std::io::BufReader::new(&client);
                loop {
                    use std::io::BufRead;
                    let mut line = String::new();
                    assert!(reader.read_line(&mut line).unwrap() > 0);
                    if line == "\r\n" { break; }
                }
                // Send a complete header before the probe closes after the status line.
                let response = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\n\r\n");
                client.write_all(response.as_bytes()).unwrap();
            }
        });
        // Use a generous timeout: this test runs alongside 26 others and the
        // local server thread can be scheduled late under load.
        let budget = Duration::from_secs(5);
        assert!(!ready_with_timeout(port, budget), "503 must not count as ready");
        assert!(!ready_with_timeout(port, budget), "invalid status must not count as ready");
        assert!(ready_with_timeout(port, budget), "401 indicates a running panel");
        assert!(ready_with_timeout(port, budget), "200 must count as ready");
        server.join().unwrap();
    }
}
