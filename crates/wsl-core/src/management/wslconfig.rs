use super::io_error;
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
    thread,
    time::Duration,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Wsl2Config {
    pub path: String,
    pub exists: bool,
    pub processors: Option<String>,
    pub memory: Option<String>,
    pub swap: Option<String>,
    pub auto_proxy: Option<String>,
    pub networking_mode: Option<String>,
    pub dns_tunneling: Option<String>,
    pub firewall: Option<String>,
    pub auto_memory_reclaim: Option<String>,
    pub sparse_vhd: Option<String>,
}

/// How many `.wslconfig.backup-*` files to retain next to the config.
const CONFIG_BACKUP_KEEP: usize = 5;

const EXPERIMENTAL_LEGACY_KEYS: &[&str] = &[
    "networkingMode",
    "dnsTunneling",
    "firewall",
    "autoProxy",
];

const WSL2_MISPLACED_KEYS: &[&str] = &["autoMemoryReclaim", "sparseVhd"];

pub(super) fn read_resources() -> Result<String, String> {
    let path = global_config()?;
    let config = read_config(&path)?;
    Ok(if config.is_empty() {
        format!("{} · 当前使用 WSL 默认资源设置。", path.display())
    } else {
        let values = ["processors", "memory", "swap"]
            .into_iter()
            .filter_map(|key| {
                read_section_value(&config, "wsl2", key).map(|value| format!("{key}={value}"))
            })
            .collect::<Vec<_>>();
        if values.is_empty() {
            format!("{} · 当前使用 WSL 默认资源设置。", path.display())
        } else {
            format!("{}\n{}", path.display(), values.join("\n"))
        }
    })
}

pub(super) fn save_resources(cpu: &str, memory: &str, swap: &str) -> Result<String, String> {
    let values = resource_values(cpu, memory, swap)?;
    let path = global_config()?;
    let current = read_config(&path)?;
    let updated = update_section(&current, "wsl2", &values)?;
    save_wslconfig(&path, &current, &updated, "资源设置")
}

pub fn read_wsl2_config() -> Result<Wsl2Config, String> {
    let path = global_config()?;
    let exists = path.is_file();
    let text = read_config(&path)?;
    Ok(parse_wsl2_config(&path.to_string_lossy(), exists, &text))
}

pub fn format_wsl2_advanced(config: &Wsl2Config) -> String {
    let items = [
        ("[wsl2]", "networkingMode", config.networking_mode.as_deref()),
        ("[wsl2]", "dnsTunneling", config.dns_tunneling.as_deref()),
        ("[wsl2]", "firewall", config.firewall.as_deref()),
        ("[experimental]", "autoMemoryReclaim", config.auto_memory_reclaim.as_deref()),
        ("[experimental]", "sparseVhd", config.sparse_vhd.as_deref()),
    ]
    .into_iter()
    .filter_map(|(section, key, value)| value.map(|v| format!("{section} {key}={v}")))
    .collect::<Vec<_>>();
    if items.is_empty() {
        format!("{} · 当前未配置额外 WSL 2 高级选项。", config.path)
    } else {
        format!("{}\n{}", config.path, items.join("\n"))
    }
}

pub(super) fn read_advanced() -> Result<String, String> {
    let config = read_wsl2_config()?;
    Ok(format_wsl2_advanced(&config))
}

pub(super) fn save_advanced(
    networking_mode: &str,
    dns_tunneling: &str,
    firewall: &str,
    auto_memory_reclaim: &str,
    sparse_vhd: &str,
) -> Result<String, String> {
    let (wsl2_edits, experimental_edits) = advanced_wsl2_values(
        networking_mode,
        dns_tunneling,
        firewall,
        auto_memory_reclaim,
        sparse_vhd,
    )?;
    let path = global_config()?;
    let current = read_config(&path)?;
    let updated = apply_advanced_edits(&current, &wsl2_edits, &experimental_edits)?;
    save_wslconfig(&path, &current, &updated, "WSL 2 高级配置")
}

pub(super) fn manage_auto_proxy(value: Option<bool>) -> Result<String, String> {
    let path = global_config()?;
    let current = read_config(&path)?;
    let Some(enabled) = value else {
        let configured = read_wsl2_or_experimental(&current, "autoProxy");
        return Ok(match configured {
            Some(value) => format!("当前 WSL 配置：autoProxy={value}"),
            None => "WSL 未显式设置 autoProxy，当前使用宿主环境默认值。".into(),
        });
    };
    let with_wsl2 = update_section(&current, "wsl2", &[("autoProxy", enabled.to_string())])?;
    let updated = remove_section_keys(&with_wsl2, "experimental", &["autoProxy"])?;
    save_wslconfig(&path, &current, &updated, "WSL 自动代理设置")
}

fn apply_advanced_edits(
    current: &str,
    wsl2_edits: &[(&str, String)],
    experimental_edits: &[(&str, String)],
) -> Result<String, String> {
    // 1. Update `[wsl2]` keys (`networkingMode`, `dnsTunneling`, `firewall`)
    //    and remove any stray `[wsl2]` copies of experimental-only keys written by v0.3.7.
    let mut step = if wsl2_edits.is_empty() {
        current.to_owned()
    } else {
        update_section(current, "wsl2", wsl2_edits)?
    };
    if !experimental_edits.is_empty() {
        step = remove_section_keys(&step, "wsl2", WSL2_MISPLACED_KEYS)?;
    }
    // 2. Remove `[experimental]` duplicates of keys just updated in `[wsl2]`, then
    //    write `[experimental]`-only keys (`autoMemoryReclaim`, `sparseVhd`).
    let cleanup_keys: Vec<&str> = wsl2_edits
        .iter()
        .map(|(k, _)| *k)
        .filter(|k| EXPERIMENTAL_LEGACY_KEYS.iter().any(|legacy| legacy.eq_ignore_ascii_case(k)))
        .collect();
    if !cleanup_keys.is_empty() {
        step = remove_section_keys(&step, "experimental", &cleanup_keys)?;
    }
    if !experimental_edits.is_empty() {
        step = update_section(&step, "experimental", experimental_edits)?;
    }
    Ok(step)
}

fn parse_wsl2_config(path: &str, exists: bool, text: &str) -> Wsl2Config {
    let wsl2_only = |key: &str| read_section_value(text, "wsl2", key).filter(|v| !v.is_empty());
    let wsl2_or_exp = |key: &str| read_wsl2_or_experimental(text, key).filter(|v| !v.is_empty());
    let exp_only =
        |key: &str| read_section_value(text, "experimental", key).filter(|v| !v.is_empty());
    Wsl2Config {
        path: path.to_owned(),
        exists,
        processors: wsl2_only("processors"),
        memory: wsl2_only("memory"),
        swap: wsl2_only("swap"),
        auto_proxy: wsl2_or_exp("autoProxy"),
        networking_mode: wsl2_or_exp("networkingMode"),
        dns_tunneling: wsl2_or_exp("dnsTunneling"),
        firewall: wsl2_or_exp("firewall"),
        auto_memory_reclaim: exp_only("autoMemoryReclaim"),
        sparse_vhd: exp_only("sparseVhd"),
    }
}

type SectionEdits = Vec<(&'static str, String)>;

fn advanced_wsl2_values(
    networking_mode: &str,
    dns_tunneling: &str,
    firewall: &str,
    auto_memory_reclaim: &str,
    sparse_vhd: &str,
) -> Result<(SectionEdits, SectionEdits), String> {
    let mut wsl2 = Vec::new();
    let mut experimental = Vec::new();
    let specs: [(&str, bool, &str, &[&str]); 5] = [
        ("networkingMode", false, networking_mode, &["nat", "mirrored"]),
        ("dnsTunneling", false, dns_tunneling, &["true", "false"]),
        ("firewall", false, firewall, &["true", "false"]),
        ("autoMemoryReclaim", true, auto_memory_reclaim, &["disabled", "gradual", "dropcache"]),
        ("sparseVhd", true, sparse_vhd, &["true", "false"]),
    ];
    for (key, is_experimental, raw, allowed) in specs {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let target = if is_experimental { &mut experimental } else { &mut wsl2 };
        if trimmed.eq_ignore_ascii_case("default") {
            target.push((key, String::new()));
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        let Some(&canonical) = allowed.iter().find(|&&item| item == lower) else {
            return Err(format!("无效的 {key} 选项：{trimmed}"));
        };
        target.push((key, canonical.to_owned()));
    }
    if wsl2.is_empty() && experimental.is_empty() {
        return Err("请至少选择一项 WSL 2 高级配置。".into());
    }
    Ok((wsl2, experimental))
}

fn resource_values(
    cpu: &str,
    memory: &str,
    swap: &str,
) -> Result<Vec<(&'static str, String)>, String> {
    let mut values = Vec::new();
    if cpu.trim().eq_ignore_ascii_case("default") {
        values.push(("processors", String::new()));
    } else if !cpu.trim().is_empty() {
        let count = cpu
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|n| (1..=1024).contains(n))
            .ok_or("CPU 数量须为 1–1024 的整数。")?;
        values.push(("processors", count.to_string()));
    }
    for (key, input) in [("memory", memory), ("swap", swap)] {
        if input.trim().is_empty() {
            continue;
        }
        if input.trim().eq_ignore_ascii_case("default") {
            values.push((key, String::new()));
            continue;
        }
        let mb = resource_mib(input)
            .filter(|n| *n > 0 || key == "swap")
            .ok_or("请输入有效容量（如 1.5 GiB 或 1536 MB），只有交换空间允许填写 0。")?;
        let size = if mb % 1024 == 0 {
            format!("{}GB", mb / 1024)
        } else {
            format!("{mb}MB")
        };
        values.push((key, size));
    }
    if values.is_empty() {
        return Err("请至少填写一项资源设置。".into());
    }
    Ok(values)
}

/// Bare UI values are GiB. Round GiB/TiB up to whole MiB. Explicit MiB inputs must be integral.
pub fn resource_mib(input: &str) -> Option<u32> {
    let upper = input.trim().to_ascii_uppercase();
    let split = upper
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(upper.len());
    let multiplier = match upper[split..].trim() {
        "" | "G" | "GB" | "GIB" => 1024,
        "M" | "MB" | "MIB" => 1,
        "T" | "TB" | "TIB" => 1024 * 1024,
        _ => return None,
    };
    let number = &upper[..split];
    if number.ends_with('.') {
        return None;
    }
    let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
    let base = whole.parse::<u64>().ok()?.checked_mul(multiplier)?;
    let fraction = fraction.trim_end_matches('0');
    let extra = if fraction.is_empty() {
        0
    } else {
        let scale = 10u64.checked_pow(fraction.len().try_into().ok()?)?;
        let part = fraction.parse::<u64>().ok()?.checked_mul(multiplier)?;
        if multiplier == 1 {
            return None;
        }
        part.div_ceil(scale)
    };
    let total = base.checked_add(extra)?;
    (total <= 1_048_576 * 1024).then_some(total as u32)
}

fn global_config() -> Result<PathBuf, String> {
    std::env::var_os("USERPROFILE")
        .map(|path| PathBuf::from(path).join(".wslconfig"))
        .ok_or_else(|| "找不到当前 Windows 用户目录。".into())
}

fn read_config(path: &Path) -> Result<String, String> {
    match fs::read(path) {
        // `.wslconfig` is accepted by WSL as UTF-16 as well, and Notepad writes
        // that encoding on some systems, so decode instead of assuming UTF-8.
        Ok(bytes) => Ok(decode_config(&bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(format!("无法读取 .wslconfig：{error}")),
    }
}

/// Decode a `.wslconfig` payload written as UTF-16LE/BE or UTF-8, with or
/// without a BOM, keeping a leading BOM so a rewrite round-trips the encoding.
fn decode_config(bytes: &[u8]) -> String {
    let (bom, body) = if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        ("\u{feff}", rest)
    } else if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        ("\u{feff}", rest)
    } else {
        ("", bytes)
    };
    let big_endian = bytes.starts_with(&[0xFE, 0xFF]);
    // A UTF-16LE BOM settles the encoding; otherwise sniff the first bytes.
    let is_utf16 = !bom.is_empty() || super::super::looks_utf16(bytes);
    if !is_utf16 {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    let units: Vec<u16> = if big_endian {
        body.as_chunks::<2>().0.iter().map(|pair| u16::from_be_bytes(*pair)).collect()
    } else {
        super::super::utf16_units(body)
    };
    format!("{bom}{}", String::from_utf16_lossy(&units))
}

fn write_config(path: &Path, parent: &Path, updated: &str, original: &str) -> Result<(), String> {
    let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(io_error)?;
    temporary
        .write_all(updated.trim_start_matches('\u{feff}').as_bytes())
        .map_err(io_error)?;
    temporary.as_file().sync_all().map_err(io_error)?;
    if read_config(path)? != original {
        return Err(".wslconfig 已被其他程序修改，请重新读取后保存。".into());
    }
    temporary.persist(path).map_err(io_error)?;
    Ok(())
}

fn lock_wslconfig(file: &fs::File) -> std::io::Result<()> {
    for delay in [5, 10, 20, 40, 80, 160, 320] {
        match file.try_lock() {
            Ok(()) => return Ok(()),
            Err(std::fs::TryLockError::WouldBlock) => thread::sleep(Duration::from_millis(delay)),
            Err(std::fs::TryLockError::Error(error)) => return Err(error),
        }
    }
    file.try_lock().map_err(Into::into)
}

fn save_wslconfig(path: &Path, current: &str, updated: &str, label: &str) -> Result<String, String> {
    static WSLCONFIG_WRITE: Mutex<()> = Mutex::new(());
    let _writer = WSLCONFIG_WRITE.lock().unwrap_or_else(|e| e.into_inner());
    if updated == current {
        return Ok(format!("{label}未发生变化，无需修改 .wslconfig。"));
    }
    let parent = path.parent().ok_or("找不到配置目录。")?;
    let guard = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(parent.join(".wslconfig.wsl-desktop.lock"))
        .map_err(io_error)?;
    lock_wslconfig(&guard)
        .map_err(|error| format!("有另一个窗口正在更新 WSL 配置，请稍后重试：{error}"))?;
    if read_config(path)? != current {
        return Err(".wslconfig 已被修改，请重新读取后保存。".into());
    }
    let backup = if path.exists() {
        // Keep a bounded history instead of one permanent file per edit, which
        // previously accumulated in the user profile without limit.
        prune_config_backups(parent, CONFIG_BACKUP_KEEP);
        let mut backup = tempfile::Builder::new()
            .prefix(".wslconfig.backup-")
            .tempfile_in(parent)
            .map_err(io_error)?;
        let original = fs::read(path).map_err(io_error)?;
        if decode_config(&original) != current {
            return Err(".wslconfig 已被修改，请重新读取后保存。".into());
        }
        backup.write_all(&original).map_err(io_error)?;
        backup.as_file().sync_all().map_err(io_error)?;
        Some(backup.keep().map_err(io_error)?.1)
    } else {
        None
    };
    write_config(path, parent, updated, current)?;
    let mut message = format!("{label}已保存。下次停止全部 WSL 并重新启动后生效。");
    if let Some(backup) = backup {
        message.push_str(&format!("原配置备份：{}", backup.display()));
    }
    Ok(message)
}

/// Delete the oldest config backups beyond `keep`, so editing resources or the
/// proxy does not leave an unbounded pile of files in the user profile.
fn prune_config_backups(parent: &Path, keep: usize) {
    let Ok(entries) = fs::read_dir(parent) else { return };
    let mut backups: Vec<(std::time::SystemTime, PathBuf)> = entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let name = entry.file_name();
            let name = name.to_str()?;
            if !name.starts_with(".wslconfig.backup-") {
                return None;
            }
            if !entry.file_type().ok()?.is_file() {
                return None;
            }
            let modified = entry.metadata().ok()?.modified().ok()?;
            Some((modified, entry.path()))
        })
        .collect();
    if backups.len() < keep {
        return;
    }
    backups.sort_by_key(|(modified, _)| *modified);
    // Remove everything older than the newest `keep` files.
    let excess = backups.len().saturating_sub(keep.saturating_sub(1));
    for (_, path) in backups.into_iter().take(excess) {
        let _ = fs::remove_file(path);
    }
}

fn section_header(line: &str, section: &str) -> bool {
    // `[wsl2]`, `[ wsl2 ]` and `[experimental] ; comment` all match case-insensitively.
    let Some((header, _)) = line.split_once(']') else { return false };
    header.trim_start().trim_start_matches('[').trim().eq_ignore_ascii_case(section)
}

fn read_section_value(config: &str, section: &str, name: &str) -> Option<String> {
    let mut in_section = false;
    let mut value = None;
    for line in config.trim_start_matches('\u{feff}').lines().map(str::trim) {
        if line.starts_with('[') && line.contains(']') {
            in_section = section_header(line, section);
        } else if in_section {
            if let Some((_, raw)) = line
                .split_once('=')
                .filter(|(key, _)| key.trim().eq_ignore_ascii_case(name))
            {
                value = Some(raw.split(['#', ';']).next().unwrap_or_default().trim().to_owned());
            }
        }
    }
    value
}

fn read_wsl2_or_experimental(config: &str, name: &str) -> Option<String> {
    read_section_value(config, "wsl2", name)
        .filter(|v| !v.is_empty())
        .or_else(|| read_section_value(config, "experimental", name).filter(|v| !v.is_empty()))
}

fn update_section(original: &str, section: &str, values: &[(&str, String)]) -> Result<String, String> {
    let newline = if original.contains("\r\n") { "\r\n" } else { "\n" };
    let settings: Vec<String> = values
        .iter()
        .filter(|(_, value)| !value.is_empty())
        .map(|(key, value)| format!("{key}={value}"))
        .collect();
    let mut lines = Vec::new();
    let mut in_section = false;
    let mut found = false;
    let (bom, source) = original.strip_prefix('\u{feff}').map_or(("", original), |s| ("\u{feff}", s));
    for line in source.lines() {
        let clean = line.trim();
        if clean.starts_with('[') && clean.contains(']') {
            in_section = section_header(clean, section);
            if in_section {
                if found {
                    return Err(format!(".wslconfig 中有多个 [{section}] 区段，请先合并。"));
                }
                found = true;
                lines.push(line.to_owned());
                lines.extend(settings.iter().cloned());
                continue;
            }
        }
        if in_section
            && clean.split_once('=').is_some_and(|(key, _)| {
                values.iter().any(|(field, _)| key.trim().eq_ignore_ascii_case(field))
            })
        {
            continue;
        }
        lines.push(line.to_owned());
    }
    if !found {
        if settings.is_empty() {
            return Ok(original.to_owned());
        }
        if !lines.is_empty() {
            lines.push(String::new());
        }
        lines.push(format!("[{section}]"));
        lines.extend(settings);
    }
    Ok(format!("{bom}{}{newline}", lines.join(newline)))
}

fn remove_section_keys(original: &str, section: &str, keys: &[&str]) -> Result<String, String> {
    if original.is_empty() || keys.is_empty() {
        return Ok(original.to_owned());
    }
    let newline = if original.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines = Vec::new();
    let mut in_section = false;
    let mut changed = false;
    let (bom, source) = original.strip_prefix('\u{feff}').map_or(("", original), |s| ("\u{feff}", s));
    for line in source.lines() {
        let clean = line.trim();
        if clean.starts_with('[') && clean.contains(']') {
            in_section = section_header(clean, section);
        } else if in_section
            && clean.split_once('=').is_some_and(|(key, _)| {
                keys.iter().any(|field| key.trim().eq_ignore_ascii_case(field))
            })
        {
            changed = true;
            continue;
        }
        lines.push(line.to_owned());
    }
    if !changed {
        return Ok(original.to_owned());
    }
    Ok(format!("{bom}{}{newline}", lines.join(newline)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resource_units_and_reset() {
        assert_eq!(resource_mib("1.2 GiB"), Some(1229));
        assert_eq!(resource_mib("1TB"), Some(1048576));
        let edits = resource_values("default", "DEFAULT", "").unwrap();
        assert_eq!(
            update_section("[wsl2]\nMemory=4GB\nprocessors=2\nswap=0\n", "wsl2", &edits).unwrap(),
            "[wsl2]\nswap=0\n"
        );
    }

    #[test]
    fn partial_resource_update_preserves_other_keys() {
        let edits = resource_values("", "1.5 GiB", "").unwrap();
        let config = update_section("[wsl2]\nprocessors=2\nswap=0\n", "wsl2", &edits).unwrap();
        assert!(config.contains("memory=1536MB"));
        assert!(config.contains("processors=2\nswap=0"));
        assert!(resource_values("", "", "0").is_ok());
        assert!(resource_values("", "", "").is_err());
        for invalid in ["0", "1.2MB", "1.2.3", "18446744073709551615G", "-1"] {
            assert!(resource_values("", invalid, "").is_err());
        }
    }

    #[test]
    fn updates_only_wsl2_settings() {
        let original = "\u{feff}[wsl2]\r\n# keep\r\nMemory=8GB\r\nnetworkingMode=mirrored\r\n[experimental]\r\nmemory=other\r\n";
        let result = update_section(
            original,
            "wsl2",
            &[("processors", "4".into()), ("memory", "12GB".into()), ("swap", "0GB".into())],
        )
        .unwrap();
        assert_eq!(
            result,
            "\u{feff}[wsl2]\r\nprocessors=4\r\nmemory=12GB\r\nswap=0GB\r\n# keep\r\nnetworkingMode=mirrored\r\n[experimental]\r\nmemory=other\r\n"
        );
    }

    #[test]
    fn proxy_edit_preserves_resources_and_deduplicates_experimental() {
        let original = "[wsl2]\nmemory=8GB\nAUTOPROXY=off\n[experimental]\nautoProxy=false\nautoMemoryReclaim=gradual\n";
        let with_wsl2 = update_section(original, "wsl2", &[("autoProxy", "true".into())]).unwrap();
        let updated = remove_section_keys(&with_wsl2, "experimental", &["autoProxy"]).unwrap();
        assert_eq!(
            updated,
            "[wsl2]\nautoProxy=true\nmemory=8GB\n[experimental]\nautoMemoryReclaim=gradual\n"
        );
        assert_eq!(read_wsl2_or_experimental(&updated, "autoProxy").as_deref(), Some("true"));
    }

    #[test]
    fn reads_utf16_and_spaced_headers_from_wslconfig() {
        let mut bytes = vec![0xFF, 0xFE];
        for unit in "[ wsl2 ]\r\nmemory=8GB\r\n".encode_utf16() {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        let text = decode_config(&bytes);
        assert!(text.contains("memory=8GB"), "{text}");
        assert_eq!(read_section_value(&text, "wsl2", "memory").as_deref(), Some("8GB"));
        assert!(section_header("[ wsl2 ]", "wsl2"));
        assert!(section_header("[WSL2] ; resources", "wsl2"));
        assert!(section_header("[ experimental ]", "experimental"));
        assert!(!section_header("[experimental]", "wsl2"));
        assert_eq!(read_section_value("[wsl2]\nswap=0GB\n", "wsl2", "swap").as_deref(), Some("0GB"));
    }

    #[test]
    fn prunes_old_config_backups_and_keeps_the_newest() {
        let dir = tempfile::tempdir().unwrap();
        for index in 0..8 {
            let path = dir.path().join(format!(".wslconfig.backup-{index:06}"));
            fs::write(&path, b"old").unwrap();
            let stamp = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(index);
            fs::File::options().write(true).open(&path).unwrap().set_modified(stamp).unwrap();
        }
        prune_config_backups(dir.path(), 5);
        let kept = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(|entry| entry.ok()?.file_name().to_str().map(str::to_owned))
            .filter(|name| name.starts_with(".wslconfig.backup-"))
            .count();
        assert_eq!(kept, 4, "should leave room for one more backup");
    }

    #[test]
    fn places_experimental_keys_under_experimental_and_heals_legacy_wsl2() {
        // Legacy v0.3.7 put autoMemoryReclaim and sparseVhd under [wsl2],
        // and users might already have networkingMode under [experimental].
        let legacy = "[wsl2]\nmemory=8GB\nfirewall=true\nautoMemoryReclaim=gradual\nsparseVhd=true\n[experimental]\nnetworkingMode=nat\n";
        let before = parse_wsl2_config("C:/Users/demo/.wslconfig", true, legacy);
        assert_eq!(before.networking_mode.as_deref(), Some("nat"));
        // Stray autoMemoryReclaim/sparseVhd in [wsl2] are ignored because WSL ignores them.
        assert_eq!(before.auto_memory_reclaim, None);
        assert_eq!(before.sparse_vhd, None);

        let (wsl2_edits, exp_edits) =
            advanced_wsl2_values("Mirrored", "TRUE", "default", "dropcache", "false").unwrap();
        let updated = apply_advanced_edits(legacy, &wsl2_edits, &exp_edits).unwrap();
        let parsed = parse_wsl2_config("C:/Users/demo/.wslconfig", true, &updated);
        assert_eq!(parsed.networking_mode.as_deref(), Some("mirrored"));
        assert_eq!(parsed.dns_tunneling.as_deref(), Some("true"));
        assert_eq!(parsed.firewall, None);
        assert_eq!(parsed.auto_memory_reclaim.as_deref(), Some("dropcache"));
        assert_eq!(parsed.sparse_vhd.as_deref(), Some("false"));
        // Ensure autoMemoryReclaim and sparseVhd live ONLY under [experimental] now.
        assert_eq!(read_section_value(&updated, "wsl2", "autoMemoryReclaim"), None);
        assert_eq!(read_section_value(&updated, "wsl2", "sparseVhd"), None);
        // Ensure networkingMode was deduplicated out of [experimental].
        assert_eq!(read_section_value(&updated, "experimental", "networkingMode"), None);
        assert!(updated.contains("memory=8GB"));
        assert!(advanced_wsl2_values("", "", "", "", "").is_err());
        assert!(advanced_wsl2_values("bridged", "", "", "", "").is_err());
    }

    #[test]
    fn resetting_missing_config_never_creates_empty_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".wslconfig");
        let (wsl2_edits, exp_edits) =
            advanced_wsl2_values("default", "", "", "default", "").unwrap();
        let updated = apply_advanced_edits("", &wsl2_edits, &exp_edits).unwrap();
        assert!(updated.is_empty(), "{updated:?}");
        let msg = save_wslconfig(&path, "", &updated, "WSL 2 高级配置").unwrap();
        assert!(msg.contains("未发生变化"), "{msg}");
        assert!(!path.exists(), "missing .wslconfig must not be created on noop reset");

        let res_edits = resource_values("default", "default", "default").unwrap();
        let updated_res = update_section("", "wsl2", &res_edits).unwrap();
        assert!(updated_res.is_empty(), "{updated_res:?}");
    }

    #[test]
    fn save_wslconfig_retries_transient_lock_contention() {
        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join(".wslconfig");
        fs::write(&config_path, "[wsl2]\nmemory=4GB\n").unwrap();
        let lock_file = fs::File::create(dir.path().join(".wslconfig.wsl-desktop.lock")).unwrap();
        lock_file.try_lock().unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(40));
            drop(lock_file);
        });
        let msg = save_wslconfig(
            &config_path,
            "[wsl2]\nmemory=4GB\n",
            "[wsl2]\nmemory=8GB\n",
            "资源设置",
        )
        .unwrap();
        assert!(msg.contains("资源设置已保存"));
        release.join().unwrap();
    }
}
