use super::instance;
use crate::run_wsl;

const SSH_PROBE_SCRIPT: &str = r#"mode=$1
if [ ! -d /run/systemd/system ]; then
    printf 'WSLD_ERR=NO_SYSTEMD\n'
    exit 0
fi
service=
for candidate in ssh.service sshd.service; do
    if systemctl cat "$candidate" >/dev/null 2>&1; then
        service=$candidate
        break
    fi
done
if [ -z "$service" ]; then
    printf 'WSLD_ERR=NO_SERVICE\n'
    exit 0
fi
if [ "$service" = "sshd.service" ]; then
    socket_name=sshd.socket
else
    socket_name=ssh.socket
fi
use_socket=0
if [ "$mode" != "status" ]; then
    if [ "$mode" = "stop" ] && systemctl cat "$socket_name" >/dev/null 2>&1; then
        systemctl stop "$socket_name" || exit 1
    fi
    if [ "$mode" = "start" ] && { systemctl is-active --quiet "$socket_name" 2>/dev/null || systemctl is-enabled --quiet "$socket_name" 2>/dev/null; }; then
        use_socket=1
        unit=$socket_name
    else
        unit=$service
    fi
    systemctl "$mode" "$unit" || exit 1
fi
svc_state=$(systemctl show --property=ActiveState --value "$service" 2>/dev/null || true)
sock_state=$(systemctl show --property=ActiveState --value "$socket_name" 2>/dev/null || true)
printf 'WSLD_META=%s|%s|%s|%s\n' "$service" "$socket_name" "$use_socket" "$svc_state"
printf 'WSLD_SOCK=%s\n' "$sock_state"
if [ "$svc_state" = "active" ] || [ "$sock_state" = "active" ]; then
    if command -v ss >/dev/null 2>&1; then printf 'SS\n'; ss -Hltn 2>/dev/null || true; fi
    if command -v ip >/dev/null 2>&1; then printf 'IP\n'; ip -o addr show scope global 2>/dev/null || true; fi
    if command -v sshd >/dev/null 2>&1; then printf 'CFG\n'; sshd -T 2>/dev/null || true;
    elif [ -r /etc/ssh/sshd_config ]; then printf 'CFG\n'; grep -Ei '^[[:space:]]*(Port|ListenAddress)' /etc/ssh/sshd_config 2>/dev/null || true; fi
    printf 'SOCKET\n'
    for unit in ssh.socket sshd.socket; do
        if systemctl is-active --quiet "$unit" 2>/dev/null; then systemctl show -p Listen --value "$unit" 2>/dev/null || true; fi
    done
fi"#;

pub(super) fn manage_ssh(distro: &str, mode: &str) -> Result<String, String> {
    let row = instance(distro)?;
    if row.running != Some(true) {
        return Err("请先启动发行版。".into());
    }
    if !matches!(mode, "start" | "stop" | "status") {
        return Err("未知的 SSH 操作。".into());
    }
    let raw = run_wsl(&[
        "--distribution",
        &row.name,
        "--user",
        "root",
        "--exec",
        "/bin/sh",
        "-c",
        SSH_PROBE_SCRIPT,
        "sh",
        mode,
    ])?;
    parse_ssh_probe(mode, &raw)
}

fn parse_ssh_probe(mode: &str, raw: &str) -> Result<String, String> {
    let mut service = "";
    let mut socket_name = "";
    let mut use_socket = false;
    let mut state = "";
    let mut socket = "";
    let mut listener_lines = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(err) = trimmed.strip_prefix("WSLD_ERR=") {
            if matches!(err, "NO_SYSTEMD" | "NO_SERVICE") {
                return Err("发行版须启用 systemd 并安装 OpenSSH Server。".into());
            }
        } else if let Some(meta) = trimmed.strip_prefix("WSLD_META=") {
            let mut parts = meta.splitn(4, '|');
            service = parts.next().unwrap_or("");
            socket_name = parts.next().unwrap_or("");
            use_socket = parts.next() == Some("1");
            state = parts.next().unwrap_or("").trim();
        } else if let Some(sock) = trimmed.strip_prefix("WSLD_SOCK=") {
            socket = sock.trim();
        } else {
            listener_lines.push(line);
        }
    }
    if service.is_empty() {
        return Err("发行版须启用 systemd 并安装 OpenSSH Server。".into());
    }
    if mode == "start" && !ssh_started(use_socket, state, socket) {
        return Err(format!(
            "SSH 未进入运行状态：{service}={state}, {socket_name}={socket}"
        ));
    }
    if mode == "stop" && (state != "inactive" || socket == "active") {
        return Err(format!(
            "SSH 尚未确认关闭：{service}={state}, {socket_name}={socket}"
        ));
    }
    let listening = if state == "active" || socket == "active" {
        summarise_listeners(&listener_lines.join("\n"))
    } else {
        String::new()
    };
    Ok(format!(
        "SSH 服务 {service}：{state}{}{listening}",
        if socket == "active" { "；SSH 套接字正在监听" } else { "" },
    ))
}

fn ssh_started(use_socket: bool, service: &str, socket: &str) -> bool {
    service.trim() == "active" || (use_socket && socket.trim() == "active")
}

/// Turn raw `ss`/`ip`/`sshd -T` output into a human-readable summary.
fn summarise_listeners(raw: &str) -> String {
    let mut listeners: Vec<String> = Vec::new();
    let mut addresses: Vec<String> = Vec::new();
    let mut ports: Vec<String> = Vec::new();
    let mut socket_addresses = Vec::new();
    let mut socket_ports = Vec::new();
    let mut listen_addresses: Vec<String> = Vec::new();
    let mut section = "";
    for line in raw.lines().map(str::trim).filter(|line| !line.is_empty()) {
        match line {
            "SS" | "IP" | "CFG" | "SOCKET" => {
                section = line;
                continue;
            }
            _ => {}
        }
        match section {
            "SS" => {
                if let Some(local) = line.split_whitespace().nth(3) {
                    let (address, port) = local.rsplit_once(':').unwrap_or((local, "22"));
                    if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) {
                        listeners.push(format!("{address}:{port}"));
                    }
                }
            }
            "IP" => {
                let fields: Vec<_> = line.split_whitespace().collect();
                let iface = fields
                    .iter()
                    .position(|field| matches!(*field, "inet" | "inet6"))
                    .and_then(|index| index.checked_sub(1))
                    .and_then(|index| fields.get(index))
                    .copied();
                if iface == Some("lo") {
                    continue;
                }
                if let Some(index) = fields.iter().position(|field| matches!(*field, "inet" | "inet6")) {
                    if let Some(cidr) = fields.get(index + 1) {
                        if let Some(address) = cidr.split('/').next() {
                            if !address.starts_with("127.") {
                                addresses.push(if address.contains(':') {
                                    format!("[{address}]")
                                } else {
                                    address.to_owned()
                                });
                            }
                        }
                    }
                }
            }
            "CFG" => {
                let lower = line.to_ascii_lowercase();
                let mut tokens = lower.split_whitespace();
                match tokens.next() {
                    Some("port") => {
                        if let Some(port) =
                            tokens.next().filter(|port| port.bytes().all(|b| b.is_ascii_digit()))
                        {
                            ports.push(port.to_owned());
                        }
                    }
                    Some("listenaddress") => {
                        if let Some(address) = tokens.next() {
                            listen_addresses.push(address.to_owned());
                        }
                    }
                    _ => {}
                }
            }
            "SOCKET" => {
                let fields = line.split_whitespace();
                for (address, kind) in fields.clone().zip(fields.skip(1)) {
                    if kind != "(Stream)" {
                        continue;
                    }
                    if let Some(port) =
                        address.rsplit(':').next().filter(|port| port.parse::<u16>().is_ok())
                    {
                        socket_ports.push(port.to_owned());
                        socket_addresses.push(address.to_owned());
                    }
                }
            }
            _ => {}
        }
    }
    if !socket_ports.is_empty() {
        ports = socket_ports;
        listen_addresses = socket_addresses;
    }
    if ports.is_empty() {
        ports.push("22".into());
    }
    ports.sort_unstable();
    ports.dedup();
    let matches_ssh = |candidate: &str| {
        candidate
            .rsplit_once(':')
            .is_some_and(|(_, port)| ports.iter().any(|known| known == port))
    };
    let binds: Vec<&String> = listeners.iter().filter(|bind| matches_ssh(bind)).collect();

    let mut parts = Vec::new();
    if !addresses.is_empty() {
        let hosts: Vec<String> = ports
            .iter()
            .flat_map(|port| addresses.iter().map(move |ip| format!("{ip}:{port}")))
            .collect();
        parts.push(format!("发行版内地址 {}", hosts.join("、")));
    }

    let host_of = |bind: &str| bind.rsplit_once(':').map_or(bind, |(host, _)| host).to_owned();
    let wildcard = |bind: &str| {
        matches!(host_of(bind).as_str(), "0.0.0.0" | "*" | "[::]" | "::")
            || (!bind.contains(':') && bind.parse::<u16>().is_ok())
    };
    let loopback = |bind: &str| {
        let host = host_of(bind);
        host.starts_with("127.") || matches!(host.as_str(), "[::1]" | "::1")
    };
    let configured_wildcard = listen_addresses.iter().any(|address| {
        matches!(address.as_str(), "0.0.0.0" | "*" | "[::]" | "::") || wildcard(address)
    });
    let loopback_only = !binds.is_empty()
        && !configured_wildcard
        && !binds.iter().any(|bind| wildcard(bind))
        && binds.iter().all(|bind| loopback(bind));
    if loopback_only {
        parts.push("只监听回环地址，发行版外的客户端无法连接。请检查 SSH 套接字或服务的监听设置。".into());
    }
    if parts.is_empty() {
        return "\n未能读取监听地址，请确认 ss 或 ip 命令可用，并且 SSH 服务已启动。".into();
    }
    format!(
        "\n{}。\n从 Windows 用 ssh 用户名@地址 连接；能否跨主机访问还取决于 WSL 网络模式与主机防火墙。",
        parts.join("；")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_activation_can_precede_service_start() {
        assert!(ssh_started(true, "inactive", "active\n"));
        assert!(ssh_started(false, "active", "inactive"));
        assert!(!ssh_started(false, "inactive", "active"));
        assert!(!ssh_started(true, "inactive", "failed"));
    }

    #[test]
    fn summarises_ssh_listeners_from_real_command_shapes() {
        let raw = "SS\nLISTEN 0 128 0.0.0.0:22 0.0.0.0:*\n\
                   IP\n1: lo    inet 10.255.255.254/32 brd 10.255.255.254 scope global lo\\\n\
                   6: eth3    inet 192.168.0.110/24 brd 192.168.0.255 scope global noprefixroute eth3\\\n";
        let text = summarise_listeners(raw);
        assert!(text.contains("192.168.0.110:22"), "{text}");
        assert!(!text.contains("10.255.255.254"), "{text}");
        assert!(!text.contains("只监听回环"), "{text}");

        let noisy = "SS\nLISTEN 0 1000 10.255.255.254:53 0.0.0.0:*\n\
                     LISTEN 0 128 0.0.0.0:22 0.0.0.0:*\n\
                     IP\n6: eth3 inet 192.168.0.110/24 brd 192.168.0.255 scope global eth3\n";
        assert!(summarise_listeners(noisy).contains("192.168.0.110:22"));

        let loopback = "SS\nLISTEN 0 128 127.0.0.1:22 0.0.0.0:*\n\
                        IP\n6: eth3 inet 192.168.0.110/24 brd 192.168.0.255 scope global eth3\n";
        assert!(summarise_listeners(loopback).contains("只监听回环"), "{loopback}");

        let configured = "CFG\nPort 2222\nListenAddress 0.0.0.0\n\
                          IP\n6: eth3 inet 10.0.0.7/24 brd 10.0.0.255 scope global eth3\n";
        let text = summarise_listeners(configured);
        assert!(text.contains("10.0.0.7:2222"), "{text}");

        assert!(summarise_listeners("").contains("未能读取监听地址"));
    }

    #[test]
    fn socket_overrides_service_binds() {
        let raw = "SS\nLISTEN 0 128 127.0.0.1:2222 0.0.0.0:*\nCFG\nlistenaddress 0.0.0.0:22\nSOCKET\n127.0.0.1:2222 (Stream)";
        assert!(summarise_listeners(raw).contains("只监听回环"));
    }

    #[test]
    fn ignores_non_ssh_listeners_and_understands_wildcard_binds() {
        let noisy = "SS\nLISTEN 0 128 0.0.0.0:3000 0.0.0.0:*\n\
                     LISTEN 0 128 127.0.0.1:22 0.0.0.0:*\n\
                     IP\n6: eth3 inet 192.168.0.110/24 brd 192.168.0.255 scope global eth3\n";
        assert!(summarise_listeners(noisy).contains("只监听回环"), "3000 is not sshd");

        let wildcard = "SS\nLISTEN 0 128 *:22 0.0.0.0:*\n\
                        LISTEN 0 128 127.0.0.1:3000 0.0.0.0:*\n\
                        IP\n6: eth3 inet 192.168.0.110/24 brd 192.168.0.255 scope global eth3\n";
        assert!(!summarise_listeners(wildcard).contains("只监听回环"), "*:22 is a wildcard bind");

        let dropin = "CFG\nport 2222\nlistenaddress 127.0.0.1:2222\n\
                      SS\nLISTEN 0 128 0.0.0.0:22 0.0.0.0:*\n\
                      IP\n6: eth3 inet 10.0.0.7/24 brd 10.0.0.255 scope global eth3\n";
        let text = summarise_listeners(dropin);
        assert!(text.contains("10.0.0.7:2222"), "{text}");
        assert!(!text.contains("只监听回环"));

        let bound = "CFG\nport 2222\nlistenaddress 127.0.0.1:2222\n\
                     SS\nLISTEN 0 128 127.0.0.1:2222 0.0.0.0:*\n\
                     IP\n6: eth3 inet 10.0.0.7/24 brd 10.0.0.255 scope global eth3\n";
        assert!(summarise_listeners(bound).contains("只监听回环"), "{bound}");

        let bare_socket = "SS\nLISTEN 0 128 127.0.0.1:22 0.0.0.0:*\nSOCKET\n22 (Stream)\nIP\n6: eth3 inet 10.0.0.7/24 brd 10.0.0.255 scope global eth3\n";
        assert!(!summarise_listeners(bare_socket).contains("只监听回环"));

        let extra_cfg = "CFG\nportforwarding yes\nport 2222\nIP\n6: eth3 inet 10.0.0.7/24 brd 10.0.0.255 scope global eth3\n";
        let text = summarise_listeners(extra_cfg);
        assert!(text.contains("10.0.0.7:2222"), "{text}");
    }

    #[test]
    fn parses_consolidated_ssh_probe_outputs() {
        assert!(parse_ssh_probe("status", "WSLD_ERR=NO_SYSTEMD\n").unwrap_err().contains("systemd"));
        assert!(parse_ssh_probe("status", "WSLD_ERR=NO_SERVICE\n").unwrap_err().contains("OpenSSH"));

        let active = "WSLD_META=ssh.service|ssh.socket|1|inactive\nWSLD_SOCK=active\nSS\nLISTEN 0 128 0.0.0.0:22 0.0.0.0:*\nIP\n6: eth0 inet 172.20.1.5/20 brd 172.20.15.255 scope global eth0\n";
        let msg = parse_ssh_probe("start", active).unwrap();
        assert!(msg.contains("SSH 服务 ssh.service：inactive；SSH 套接字正在监听"), "{msg}");
        assert!(msg.contains("172.20.1.5:22"), "{msg}");

        let stop_fail = "WSLD_META=sshd.service|sshd.socket|0|inactive\nWSLD_SOCK=active\n";
        assert!(parse_ssh_probe("stop", stop_fail).unwrap_err().contains("尚未确认关闭"));
    }
}
