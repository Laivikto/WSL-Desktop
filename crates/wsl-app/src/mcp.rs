use serde_json::{json, Value};
use std::{fs::OpenOptions, io::{self, BufRead, Read, Write}, path::Path};
use wsl_core::{
    act, disk_snapshot, disk_snapshot_for, distributions, environment_report, read_wsl2_config,
    Action, DiskSnapshot, Wsl2Config,
};

const VERSION: &str = "2025-11-25";

pub fn serve() -> io::Result<()> {
    let args: Vec<_> = std::env::args().skip(2).collect();
    let allowed = match args.as_slice() {
        [] => None,
        [flag, name] if flag == "--allow-lifecycle" && !name.trim().is_empty() => {
            let name = name.trim();
            if !valid_lifecycle_name(name) {
                return Err(io::Error::new(io::ErrorKind::InvalidInput,
                    "--allow-lifecycle must name a distribution using letters, digits, dots, dashes or underscores"));
            }
            Some(name)
        }
        _ => return Err(io::Error::new(io::ErrorKind::InvalidInput, "expected --allow-lifecycle NAME")),
    };
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut initialized = false;
    let data = crate::platform::data_dir();
    // Follow the log folder the user configured, so the audit trail lands next
    // to the other logs instead of an unrelated hard-coded `logs` directory.
    let audit_dir = super::logging::Settings::load(&data)
        .map_or_else(|_| data.join("logs"), |settings| settings.folder);
    // The fallback data directory (a read-only install location) does not
    // necessarily have the folder yet; create it before the first call.
    std::fs::create_dir_all(&audit_dir)?;
    let windows_user = safe_label(&std::env::var("USERNAME").unwrap_or_default());
    let mut client = String::new();
    let mut sequence = 0_u64;
    loop {
        let mut line = Vec::new();
        if (&mut input).take(65_537).read_until(b'\n', &mut line)? == 0 { return Ok(()); }
        if line.len() > 65_536 { return Err(io::Error::new(io::ErrorKind::InvalidData, "request too large")); }
        // Clients occasionally emit blank separator lines; skipping them keeps
        // a stray newline from being reported as a parse error.
        if line.iter().all(|byte| byte.is_ascii_whitespace()) { continue; }
        let response = match serde_json::from_slice::<Value>(&line) {
            Ok(request) => {
                if request["method"] == "initialize" && !initialized {
                    client = safe_label(request["params"]["clientInfo"]["name"].as_str().unwrap_or_default());
                }
                if request["method"] == "tools/call" && request.get("id").is_some() {
                    sequence += 1;
                    let tool = request["params"]["name"].as_str()
                        .filter(|name| matches!(*name, "wsl_list" | "wsl_start" | "wsl_stop" | "wsl_environment" | "wsl_disk_info" | "wsl_config"))
                        .unwrap_or("unknown");
                    let target = audit_target_for_request(&request, tool, allowed);
                    let context = json!({"windows_user": windows_user, "client_declared": client,
                        "server_pid": std::process::id(), "sequence": sequence, "tool": tool, "scope": allowed,
                        "target": target,
                    });
                    match audit(&audit_dir, &context, "requested") {
                        Ok(()) => {
                            let response = handle(&request, &mut initialized, allowed);
                            let result = if response.as_ref().is_some_and(|value| {
                                value.get("error").is_some() || value["result"]["isError"] == true
                            }) { "unsuccessful" } else { "succeeded" };
                            match audit(&audit_dir, &context, result) {
                                Ok(()) => response,
                                Err(_) => Some(rpc_error(request["id"].clone(), -32010,
                                    "The call ran, but the audit result could not be written. Check WSL state before retrying.")),
                            }
                        }
                        Err(_) => Some(rpc_error(request["id"].clone(), -32010, "Cannot write MCP audit log; call was not executed")),
                    }
                } else {
                    handle(&request, &mut initialized, allowed)
                }
            }
            Err(_) => Some(rpc_error(Value::Null, -32700, "invalid JSON")),
        };
        if let Some(response) = response {
            serde_json::to_writer(&mut output, &response)?;
            output.write_all(b"\n")?;
            output.flush()?;
        }
    }
}

fn safe_label(label: &str) -> String {
    label.chars().filter(|ch| !ch.is_control()).take(100).collect()
}

fn audit_target_for_request(request: &Value, tool: &str, allowed: Option<&str>) -> Option<String> {
    match tool {
        "wsl_disk_info" => allowed.map(str::to_owned).or_else(|| {
            request["params"]["arguments"]["distro"]
                .as_str()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(safe_label)
        }),
        "wsl_start" | "wsl_stop" => allowed.map(str::to_owned),
        _ => None,
    }
}

/// A distribution name that is safe to pass to `wsl.exe` as an argument.
fn valid_lifecycle_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('-')
        && !name.contains(['\\', '/', '\0', '\r', '\n']) && !matches!(name, "." | "..")
}

fn audit(folder: &Path, context: &Value, event: &str) -> io::Result<()> {
    // Reserve the bounded file-lock retries for contention with other processes.
    static AUDIT_WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    std::fs::create_dir_all(folder)?;
    let now = chrono::Utc::now();
    let mut record = context.clone();
    record["time_utc"] = json!(now.to_rfc3339());
    record["event"] = json!(event);
    let mut line = serde_json::to_vec(&record)?;
    line.push(b'\n');
    let path = folder.join(format!("mcp-audit-{}.jsonl", now.format("%Y-%m-%d")));
    let _writer = AUDIT_WRITE.lock().unwrap_or_else(|error| error.into_inner());
    let guard = OpenOptions::new().create(true).truncate(false).read(true).write(true)
        .open(folder.join(".wsl-desktop-mcp-audit.lock"))?;
    crate::logging::lock_writer(&guard)?;
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(&line)?;
    file.sync_data()
}

fn handle(request: &Value, initialized: &mut bool, allowed: Option<&str>) -> Option<Value> {
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let Some(method) = request["method"].as_str().filter(|_| request["jsonrpc"] == "2.0") else {
        return Some(rpc_error(id, -32600, "invalid request"));
    };
    if request.get("id").is_none() {
        if method == "notifications/initialized" { *initialized = true; }
        return None;
    }
    let outcome = match method {
        "initialize" => {
            let client_version = request["params"]["protocolVersion"].as_str();
            let version = match client_version {
                Some("2025-03-26") => "2025-03-26",
                Some("2025-06-18") => "2025-06-18",
                _ => VERSION,
            };
            json!({"protocolVersion": version, "capabilities": {"tools": {}},
                "serverInfo": {"name": "wsl-desktop", "version": env!("CARGO_PKG_VERSION")}})
        }
        "ping" => json!({}),
        _ if !*initialized => return Some(rpc_error(id, -32002, "server not initialized")),
        "tools/list" => {
            let mut tools = vec![
                tool("wsl_list", "List local WSL distributions and their status", true),
                tool("wsl_environment", "Report WSL version and status diagnostics", true),
                disk_info_tool(),
                tool("wsl_config", "Read global WSL 2 settings from .wslconfig", true),
            ];
            if allowed.is_some() {
                tools.push(tool("wsl_start", "Start the WSL distribution selected when starting this server", false));
                tools.push(tool("wsl_stop", "Stop the selected WSL distribution and its running processes", false));
            }
            json!({"tools": tools})
        }
        "tools/call" => {
            let args = &request["params"]["arguments"];
            let tool_name = request["params"]["name"].as_str();
            let disk_target = if tool_name == Some("wsl_disk_info") {
                match parse_disk_info_args(args, allowed) {
                    Ok(target) => target,
                    Err(message) => return Some(rpc_error(id, -32602, message)),
                }
            } else {
                if !args.is_null() && !args.as_object().is_some_and(|object| object.is_empty()) {
                    return Some(rpc_error(id, -32602, "this tool takes no arguments"));
                }
                None
            };
            let result = match tool_name {
                Some("wsl_list") => distributions().and_then(|rows| {
                    let content: Vec<_> = rows.into_iter()
                        .filter(|row| allowed.is_none_or(|name| row.name.eq_ignore_ascii_case(name)))
                        .map(|row| json!({"name":row.name,"version":row.version,"running":row.running,"default":row.default}))
                        .collect();
                    serde_json::to_string(&content).map_err(|error| error.to_string())
                }),
                Some("wsl_environment") => {
                    let [version, status] = environment_report();
                    let entry = |result: Result<String, String>| match result {
                        Ok(output) => json!({"ok": true, "output": output.trim()}),
                        Err(error) => json!({"ok": false, "error": error}),
                    };
                    serde_json::to_string(&json!({
                        "version": entry(version.1),
                        "status": entry(status.1),
                    })).map_err(|error| error.to_string())
                }
                Some("wsl_disk_info") => {
                    if let Some(target) = disk_target {
                        disk_snapshot(&target).and_then(|snapshot| {
                            serde_json::to_string(&snapshot_json(snapshot)).map_err(|error| error.to_string())
                        })
                    } else {
                        distributions().and_then(|rows| {
                            let content: Vec<_> = rows.into_iter().map(|row| match disk_snapshot_for(&row) {
                                Ok(snapshot) => snapshot_json(snapshot),
                                Err(error) => json!({"name": row.name, "error": error}),
                            }).collect();
                            serde_json::to_string(&content).map_err(|error| error.to_string())
                        })
                    }
                }
                Some("wsl_config") => read_wsl2_config().and_then(|cfg| {
                    serde_json::to_string(&wsl_config_json(&cfg)).map_err(|error| error.to_string())
                }),
                Some(name @ ("wsl_start" | "wsl_stop")) if allowed.is_some() => {
                    let target = allowed.unwrap();
                    distributions().and_then(|rows| {
                        let row = rows.into_iter().find(|row| row.name.eq_ignore_ascii_case(target))
                            .ok_or("The configured distribution does not exist.")?;
                        let expected = name == "wsl_start";
                        if row.running == Some(expected) { return Ok(format!("{} is already in the requested state.", row.name)); }
                        if row.running.is_none() { return Err("The distribution state is unavailable.".into()); }
                        act(&row.name, if expected { Action::Start } else { Action::Stop })?;
                        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
                        let verified = loop {
                            if distributions()?.iter().any(|d| d.name.eq_ignore_ascii_case(&row.name) && d.running == Some(expected)) { break true; }
                            if std::time::Instant::now() >= deadline { break false; }
                            std::thread::sleep(std::time::Duration::from_millis(500));
                        };
                        if !verified { return Err("WSL accepted the operation but the resulting state could not be verified.".into()); }
                        Ok(format!("{}: {}", row.name, if expected { "running" } else { "stopped" }))
                    })
                }
                _ => return Some(rpc_error(id, -32602, "unknown or unavailable tool")),
            };
            let (message, failed) = match result { Ok(value) => (value, false), Err(error) => (error, true) };
            json!({"content": [{"type":"text","text":message}], "isError":failed})
        }
        _ => return Some(rpc_error(id, -32601, "method not found")),
    };
    Some(json!({"jsonrpc":"2.0","id":id,"result":outcome}))
}

fn tool(name: &str, description: &str, read_only: bool) -> Value {
    json!({"name":name,"description":description,
        "inputSchema":{"type":"object","properties":{},"additionalProperties":false},
        "annotations":{"readOnlyHint":read_only,"destructiveHint":name=="wsl_stop","openWorldHint":false}})
}

fn disk_info_tool() -> Value {
    json!({
        "name": "wsl_disk_info",
        "description": "Inspect storage location, VHDX size, and running root disk usage",
        "inputSchema": {
            "type": "object",
            "properties": {
                "distro": {
                    "type": "string",
                    "description": "Optional distribution name"
                }
            },
            "additionalProperties": false
        },
        "annotations": {"readOnlyHint": true, "destructiveHint": false, "openWorldHint": false}
    })
}

fn parse_disk_info_args(args: &Value, allowed: Option<&str>) -> Result<Option<String>, &'static str> {
    if args.is_null() {
        return Ok(allowed.map(str::to_owned));
    }
    let Some(object) = args.as_object() else {
        return Err("arguments must be an object");
    };
    if object.keys().any(|key| key != "distro") {
        return Err("unexpected argument");
    }
    let requested = match object.get("distro") {
        None | Some(Value::Null) => None,
        Some(Value::String(name)) => {
            let trimmed = name.trim();
            if trimmed.is_empty() || !valid_lifecycle_name(trimmed) {
                return Err("invalid distribution name");
            }
            Some(trimmed.to_owned())
        }
        Some(_) => return Err("distro must be a string"),
    };
    if let Some(scoped) = allowed {
        if let Some(name) = requested.as_deref() {
            if !name.eq_ignore_ascii_case(scoped) {
                return Err("distribution outside configured scope");
            }
        }
        return Ok(Some(scoped.to_owned()));
    }
    Ok(requested)
}

fn wsl_config_json(cfg: &Wsl2Config) -> Value {
    json!({
        "path": cfg.path,
        "exists": cfg.exists,
        "wsl2": {
            "processors": cfg.processors,
            "memory": cfg.memory,
            "swap": cfg.swap,
            "autoProxy": cfg.auto_proxy,
            "networkingMode": cfg.networking_mode,
            "dnsTunneling": cfg.dns_tunneling,
            "firewall": cfg.firewall,
        },
        "experimental": {
            "autoMemoryReclaim": cfg.auto_memory_reclaim,
            "sparseVhd": cfg.sparse_vhd,
        }
    })
}

fn snapshot_json(snapshot: DiskSnapshot) -> Value {
    let root_usage = match snapshot.root_usage {
        Ok(Some(usage)) => json!({
            "total_kib": usage.total_kib,
            "used_kib": usage.used_kib,
            "available_kib": usage.available_kib,
        }),
        Ok(None) => Value::Null,
        Err(error) => json!({"error": error}),
    };
    json!({
        "name": snapshot.name,
        "version": snapshot.version,
        "running": snapshot.running,
        "storage_path": snapshot.storage_path,
        "vhdx_bytes": snapshot.vhdx_bytes,
        "vhdx_allocated_bytes": snapshot.vhdx_allocated_bytes,
        "vhdx_sparse": snapshot.vhdx_sparse,
        "root_usage": root_usage,
    })
}

fn rpc_error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn concurrent_audit_entries_stay_parseable() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        let start = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            let start = &start;
            for id in 0..8 {
                scope.spawn(move || {
                    start.wait();
                    audit(folder, &json!({"sequence": id}), "test").unwrap();
                });
            }
        });
        assert!(folder.join(".wsl-desktop-mcp-audit.lock").exists());
        let mut ids = Vec::new();
        for entry in std::fs::read_dir(folder).unwrap() {
            let text = std::fs::read_to_string(entry.unwrap().path()).unwrap();
            for line in text.lines() {
                ids.push(serde_json::from_str::<Value>(line).unwrap()["sequence"].as_u64().unwrap());
            }
        }
        ids.sort_unstable();
        assert_eq!(ids, (0..8).collect::<Vec<_>>());
    }

    #[test]
    fn lifecycle_requires_an_explicit_instance() {
        let list = json!({"jsonrpc":"2.0","id":1,"method":"tools/list"});
        assert_eq!(handle(&list, &mut true, None).unwrap()["result"]["tools"].as_array().unwrap().len(), 4);
        assert_eq!(handle(&list, &mut true, Some("dev")).unwrap()["result"]["tools"].as_array().unwrap().len(), 6);
        let arbitrary = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"wsl_stop","arguments":{"distro":"other"}}});
        assert_eq!(handle(&arbitrary, &mut true, Some("dev")).unwrap()["error"]["code"], -32602);
    }

    #[test]
    fn diagnostic_tools_validate_arguments_and_read_config() {
        let bad_env = json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"wsl_environment","arguments":{"extra":1}}});
        assert_eq!(handle(&bad_env, &mut true, None).unwrap()["error"]["code"], -32602);

        let bad_cfg = json!({"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"wsl_config","arguments":{"extra":1}}});
        assert_eq!(handle(&bad_cfg, &mut true, None).unwrap()["error"]["code"], -32602);

        let bad_disk_key = json!({"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"wsl_disk_info","arguments":{"unknown":"Ubuntu"}}});
        assert_eq!(handle(&bad_disk_key, &mut true, None).unwrap()["error"]["code"], -32602);

        let bad_disk_type = json!({"jsonrpc":"2.0","id":13,"method":"tools/call","params":{"name":"wsl_disk_info","arguments":{"distro":123}}});
        assert_eq!(handle(&bad_disk_type, &mut true, None).unwrap()["error"]["code"], -32602);

        let out_of_scope = json!({"jsonrpc":"2.0","id":14,"method":"tools/call","params":{"name":"wsl_disk_info","arguments":{"distro":"other"}}});
        assert_eq!(handle(&out_of_scope, &mut true, Some("dev")).unwrap()["error"]["code"], -32602);

        let cfg = json!({"jsonrpc":"2.0","id":15,"method":"tools/call","params":{"name":"wsl_config","arguments":{}}});
        let reply = handle(&cfg, &mut true, None).unwrap();
        assert_eq!(reply["result"]["isError"], false);
        let parsed: Value = serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert!(parsed.get("path").is_some() && parsed["wsl2"].is_object() && parsed["experimental"].is_object(), "{parsed}");

        let sample = Wsl2Config {
            path: r"C:\Users\demo\.wslconfig".into(),
            exists: true,
            networking_mode: Some("mirrored".into()),
            auto_memory_reclaim: Some("gradual".into()),
            sparse_vhd: Some("true".into()),
            ..Default::default()
        };
        let split = wsl_config_json(&sample);
        assert_eq!(split["wsl2"]["networkingMode"], "mirrored");
        assert!(split["wsl2"].get("autoMemoryReclaim").is_none());
        assert!(split["wsl2"].get("sparseVhd").is_none());
        assert_eq!(split["experimental"]["autoMemoryReclaim"], "gradual");
        assert_eq!(split["experimental"]["sparseVhd"], "true");

        let disk_req = json!({"jsonrpc":"2.0","id":16,"method":"tools/call","params":{"name":"wsl_disk_info","arguments":{"distro":"Ubuntu\n"}}});
        assert_eq!(audit_target_for_request(&disk_req, "wsl_disk_info", None).as_deref(), Some("Ubuntu"));
        assert_eq!(audit_target_for_request(&disk_req, "wsl_disk_info", Some("dev")).as_deref(), Some("dev"));
        assert_eq!(audit_target_for_request(&json!({}), "wsl_disk_info", None), None);

        let snap = snapshot_json(DiskSnapshot {
            name: "Ubuntu".into(),
            version: Some(2),
            running: Some(false),
            storage_path: r"D:\WSL\Ubuntu".into(),
            vhdx_bytes: Some(2048),
            vhdx_allocated_bytes: Some(1024),
            vhdx_sparse: Some(true),
            root_usage: Ok(None),
        });
        assert_eq!(snap["vhdx_bytes"], 2048);
        assert_eq!(snap["vhdx_allocated_bytes"], 1024);
        assert_eq!(snap["vhdx_sparse"], true);
    }

    #[test]
    fn initializes_then_lists_tools_in_order() {
        let mut initialized = false;
        let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}});
        let reply = handle(&init, &mut initialized, None).unwrap();
        assert_eq!(reply["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(reply["result"]["serverInfo"]["name"], "wsl-desktop");

        // tools/list must be refused until the client acknowledges initialization.
        let list = json!({"jsonrpc":"2.0","id":2,"method":"tools/list"});
        assert_eq!(handle(&list, &mut initialized, None).unwrap()["error"]["code"], -32002);

        // A notification carries no id and must produce no response.
        let notify = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
        assert!(handle(&notify, &mut initialized, None).is_none());
        assert!(initialized);
        assert_eq!(handle(&list, &mut initialized, None).unwrap()["result"]["tools"].as_array().unwrap().len(), 4);
    }

    #[test]
    fn ping_answers_before_initialization() {
        let ping = json!({"jsonrpc":"2.0","id":9,"method":"ping"});
        let reply = handle(&ping, &mut false, None).unwrap();
        assert!(reply["result"].is_object(), "{reply}");
        assert!(reply.get("error").is_none(), "{reply}");
    }
}
