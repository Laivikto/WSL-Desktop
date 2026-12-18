use serde_json::{json, Value};
use std::{fs::OpenOptions, io::{self, BufRead, Read, Write}, path::Path};
use wsl_core::{act, distributions, Action};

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
    let data = super::data_dir();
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
                        .filter(|name| matches!(*name, "wsl_list" | "wsl_start" | "wsl_stop"))
                        .unwrap_or("unknown");
                    let context = json!({"windows_user": windows_user, "client_declared": client,
                        "server_pid": std::process::id(), "sequence": sequence, "tool": tool, "scope": allowed,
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
            let mut tools = vec![tool("wsl_list", "List local WSL distributions and their status", true)];
            if allowed.is_some() {
                tools.push(tool("wsl_start", "Start the WSL distribution selected when starting this server", false));
                tools.push(tool("wsl_stop", "Stop the selected WSL distribution and its running processes", false));
            }
            json!({"tools": tools})
        }
        "tools/call" => {
            let args = &request["params"]["arguments"];
            if !args.is_null() && !args.as_object().is_some_and(|object| object.is_empty()) {
                return Some(rpc_error(id, -32602, "this tool takes no arguments"));
            }
            let result = match request["params"]["name"].as_str() {
                Some("wsl_list") => distributions().and_then(|rows| {
                    let content: Vec<_> = rows.into_iter()
                        .filter(|row| allowed.is_none_or(|name| row.name.eq_ignore_ascii_case(name)))
                        .map(|row| json!({"name":row.name,"version":row.version,"running":row.running,"default":row.default}))
                        .collect();
                    serde_json::to_string(&content).map_err(|error| error.to_string())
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
        assert_eq!(handle(&list, &mut true, None).unwrap()["result"]["tools"].as_array().unwrap().len(), 1);
        assert_eq!(handle(&list, &mut true, Some("dev")).unwrap()["result"]["tools"].as_array().unwrap().len(), 3);
        let arbitrary = json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"wsl_stop","arguments":{"distro":"other"}}});
        assert_eq!(handle(&arbitrary, &mut true, Some("dev")).unwrap()["error"]["code"], -32602);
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
        assert_eq!(handle(&list, &mut initialized, None).unwrap()["result"]["tools"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn ping_answers_before_initialization() {
        let ping = json!({"jsonrpc":"2.0","id":9,"method":"ping"});
        let reply = handle(&ping, &mut false, None).unwrap();
        assert!(reply["result"].is_object(), "{reply}");
        assert!(reply.get("error").is_none(), "{reply}");
    }
}
