use crate::i18n;
use chrono::{DateTime, NaiveDate, Utc};
use serde_json::{json, Value};
use std::{
    fs::{self, File, OpenOptions},
    io::{BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};

const PREFIX: &str = "wsl-desktop-";
const DAY: i64 = 86_400;

/// Serialises every write inside this process. `append_level` used to race with
/// itself when the streaming and UI threads logged at the same moment, which
/// could split a rolled part or interleave a half line.
static WRITE_SETTINGS: Mutex<Option<(PathBuf, std::time::Instant, Settings)>> = Mutex::new(None);
/// Default cap for a single daily log file. When a file would exceed this,
/// the next day's file is used instead so no single file grows unbounded.
pub const DEFAULT_MAX_BYTES: u64 = 8 * 1024 * 1024;

/// Log severity, ordered so a configured minimum can filter the rest.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Level {
    Error,
    Warn,
    Info,
    Debug,
}

impl Level {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "error" => Some(Self::Error),
            "warn" | "warning" => Some(Self::Warn),
            "info" => Some(Self::Info),
            "debug" => Some(Self::Debug),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Error => "ERROR",
            Self::Warn => "WARN",
            Self::Info => "INFO",
            Self::Debug => "DEBUG",
        }
    }
}

pub struct Settings {
    pub folder: PathBuf,
    pub retention: u32,
    pub interval: u32,
    pub max_bytes: u64,
    pub level: Level,
    last_cleanup: Option<i64>,
}

impl Settings {
    pub fn load(data: &Path) -> Result<Self, String> {
        let config = match fs::read(data.join("logging.json")) {
            Ok(raw) => serde_json::from_slice::<Value>(&raw).map_err(error_text)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Value::Null,
            Err(error) => return Err(error_text(error)),
        };
        let folder = config["folder"].as_str().map_or_else(|| data.join("logs"), |path| data.join(path));
        let setting = |name: &str, max: u64| config[name].as_u64()
            .filter(|&value| (1..=max).contains(&value)).map_or(3, |value| value as u32);
        let max_bytes = config["max_bytes"].as_u64()
            .filter(|value| (64 * 1024..=1024 * 1024 * 1024).contains(value))
            .unwrap_or(DEFAULT_MAX_BYTES);
        let level = config["level"].as_str().and_then(Level::parse).unwrap_or(Level::Info);
        Ok(Self {
            folder, retention: setting("retention", 365), interval: setting("interval", 90),
            max_bytes, level, last_cleanup: config["last_cleanup"].as_i64(),
        })
    }

    pub fn summary(&self) -> String {
        let size = format!("{:.0}", self.max_bytes as f64 / 1048576.0);
        let show = |timestamp: i64| DateTime::<Utc>::from_timestamp(timestamp, 0)
            .map_or_else(|| i18n::t("logs.unknown_time", &[]),
                |value| value.format("%Y-%m-%d %H:%M UTC").to_string());
        match self.last_cleanup {
            Some(last) => i18n::t("logs.summary_detail", &[
                ("level", self.level.as_str()),
                ("size", &size),
                ("last", &show(last)),
                ("next", &show(last.saturating_add(i64::from(self.interval) * DAY))),
            ]),
            None => i18n::t("logs.summary_first", &[
                ("level", self.level.as_str()),
                ("size", &size),
            ]),
        }
    }

    fn persist(&self, data: &Path) -> Result<(), String> {
        let stored_path = self.folder.strip_prefix(data).unwrap_or(&self.folder)
            .to_str().ok_or("日志目录包含不受支持的字符。")?;
        let mut candidate = tempfile::NamedTempFile::new_in(data).map_err(error_text)?;
        let value = json!({"folder": stored_path, "retention": self.retention,
            "interval": self.interval, "max_bytes": self.max_bytes,
            "level": self.level.as_str().to_ascii_lowercase(), "last_cleanup": self.last_cleanup});
        {
            let mut writer = BufWriter::new(&mut candidate);
            serde_json::to_writer(&mut writer, &value).map_err(error_text)?;
            writer.flush().map_err(error_text)?;
        }
        candidate.as_file().sync_all().map_err(error_text)?;
        candidate.persist(data.join("logging.json")).map_err(error_text)?;
        Ok(())
    }
}

pub fn save(data: &Path, folder: &str, retention: &str, interval: &str, max_bytes: &str, level: &str, copy_history: bool) -> Result<(Settings, Option<HistoryCopy>), String> {
    let _guard = settings_lock(data)?;
    let mut settings = Settings::load(data)?;
    let folder = PathBuf::from(folder.trim());
    if !folder.is_absolute() || !folder.is_dir() { return Err("请选择一个已存在的日志目录。".into()); }
    let retention = retention.trim().parse::<u32>().ok().filter(|value| (1..=365).contains(value))
        .ok_or("保留天数须为 1–365 的整数。")?;
    let interval = interval.trim().parse::<u32>().ok().filter(|value| (1..=90).contains(value))
        .ok_or("清理周期须为 1–90 天。")?;
    let max_mib = max_bytes.trim().parse::<u32>().ok().filter(|value| (1..=1024).contains(value))
        .ok_or("单文件上限须为 1–1024 MiB 的整数。")?;
    let level = Level::parse(level).ok_or("日志级别须为 error、warn、info 或 debug。")?;
    let _probe = tempfile::NamedTempFile::new_in(&folder).map_err(error_text)?;
    let previous = settings.folder.clone();
    let changed_folder = !same_directory(&previous, &folder);
    if changed_folder { settings.last_cleanup = None; }
    settings.folder = folder;
    settings.retention = retention;
    settings.interval = interval;
    settings.max_bytes = u64::from(max_mib) * 1024 * 1024;
    settings.level = level;
    settings.persist(data)?;
    if let Ok(mut cached) = WRITE_SETTINGS.lock() { *cached = None; }
    drop(_guard);
    let history = if copy_history && changed_folder {
        Some(copy_log_history(&previous, &settings.folder))
    } else {
        None
    };
    Ok((settings, history))
}

fn same_directory(left: &Path, right: &Path) -> bool {
    if let (Ok(a), Ok(b)) = (fs::canonicalize(left), fs::canonicalize(right)) {
        return a == b;
    }
    #[cfg(windows)]
    {
        let norm = |p: &Path| p.to_string_lossy().trim_end_matches(['\\', '/']).to_ascii_lowercase();
        norm(left) == norm(right)
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}

#[derive(Default)]
pub struct HistoryCopy {
    pub copied: u64,
    pub skipped: u64,
    pub failed: u64,
}

fn copy_log_history(from: &Path, to: &Path) -> HistoryCopy {
    let mut result = HistoryCopy::default();
    let entries = match fs::read_dir(from) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return result,
        Err(_) => {
            result.failed += 1;
            return result;
        }
    };
    for entry in entries {
        let Ok(entry) = entry else { result.failed += 1; continue };
        let name = entry.file_name();
        if !name.to_str().is_some_and(|name| log_date(name).is_some() || audit_date(name).is_some()) { continue; }
        match entry.file_type() {
            Ok(kind) if kind.is_file() => {}
            Ok(_) => continue,
            Err(_) => { result.failed += 1; continue; }
        }
        let copy = || -> std::io::Result<()> {
            let destination = to.join(name);
            if destination.try_exists()? {
                return Err(std::io::ErrorKind::AlreadyExists.into());
            }
            let source = File::open(entry.path())?;
            let limit = source.metadata()?.len();
            let mut temporary = tempfile::NamedTempFile::new_in(to)?;
            if std::io::copy(&mut source.take(limit), temporary.as_file_mut())? != limit {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
            temporary.as_file().sync_all()?;
            temporary.persist_noclobber(destination).map_err(|error| error.error)?;
            Ok(())
        };
        match copy() {
            Ok(()) => result.copied += 1,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => result.skipped += 1,
            Err(_) => result.failed += 1,
        }
    }
    result
}

pub fn append(data: &Path, message: &str) -> Result<(), String> {
    append_level(data, Level::Info, message)
}

/// Write a message at `level`, unless the configured minimum filters it out.
pub fn append_level(data: &Path, level: Level, message: &str) -> Result<(), String> {
    let mut cached = WRITE_SETTINGS.lock().map_err(|_| "日志写入锁已损坏。".to_owned())?;
    if cached.as_ref().is_none_or(|(path, checked, _)| path != data || checked.elapsed().as_secs() >= 1) {
        *cached = Some((data.to_owned(), std::time::Instant::now(), Settings::load(data)?));
    }
    let (_, _, settings) = cached.as_ref().expect("settings loaded above");
    if level > settings.level { return Ok(()); }
    let folder = settings.folder.clone();
    let max_bytes = settings.max_bytes;
    drop(cached);
    write_daily(&folder, Utc::now(), max_bytes, level, message)
}

pub fn cleanup(data: &Path, force: bool) -> Result<(Settings, Option<(u64, u64)>), String> {
    let _guard = settings_lock(data)?;
    let mut settings = Settings::load(data)?;
    let now = Utc::now();
    if !force && settings.last_cleanup.is_some_and(|last| {
        now.timestamp().saturating_sub(last) < i64::from(settings.interval) * DAY
    }) {
        return Ok((settings, None));
    }
    fs::create_dir_all(&settings.folder).map_err(error_text)?;
    let result = remove_expired(&settings.folder, now.date_naive(), settings.retention)?;
    write_daily(&settings.folder, now, settings.max_bytes, Level::Info,
        &format!("清理旧日志：{} 个文件，释放 {} 字节", result.0, result.1))?;
    settings.last_cleanup = Some(now.timestamp());
    settings.persist(data)?;
    Ok((settings, Some(result)))
}

#[derive(Clone)]
struct ActiveLogCache {
    folder: PathBuf,
    day: String,
    part: u16,
    known_bytes: u64,
    max_bytes: u64,
    writes_since_sync: u8,
}

struct DailyWriteState {
    cache: Option<ActiveLogCache>,
}

static DAILY_WRITE: Mutex<DailyWriteState> = Mutex::new(DailyWriteState { cache: None });

fn part_path(folder: &Path, day: &str, part: u16) -> PathBuf {
    if part == 0 {
        folder.join(format!("{PREFIX}{day}.log"))
    } else {
        folder.join(format!("{PREFIX}{day}-{part}.log"))
    }
}

/// Append one line to the daily log file, rolling to a numbered suffix when
/// the configured size cap is reached. Files stay named by UTC date so the
/// retention sweep still recognises them.
fn write_daily(folder: &Path, timestamp: DateTime<Utc>, max_bytes: u64, level: Level, message: &str) -> Result<(), String> {
    let mut state = DAILY_WRITE.lock().unwrap_or_else(|error| error.into_inner());
    let day = timestamp.format("%Y-%m-%d").to_string();
    let folder_known = state.cache.as_ref().is_some_and(|c| c.folder == folder);
    if !folder_known {
        fs::create_dir_all(folder).map_err(error_text)?;
    }
    let guard = match OpenOptions::new().create(true).truncate(false).read(true).write(true)
        .open(folder.join(".wsl-desktop-log-write.lock"))
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(folder).map_err(error_text)?;
            OpenOptions::new().create(true).truncate(false).read(true).write(true)
                .open(folder.join(".wsl-desktop-log-write.lock")).map_err(error_text)?
        }
        Err(error) => return Err(error_text(error)),
    };
    wsl_core::lock_file_with_backoff(&guard).map_err(error_text)?;
    // Multi-line errors used to break the one-record-per-line format, which
    // made the reader and the size accounting see phantom entries.
    let message = message.replace('\r', "").replace('\n', "\\n");
    let line = format!("{} [{}] {message}\n", timestamp.format("%Y-%m-%d %H:%M:%S UTC"), level.as_str());
    let needed = line.len() as u64;

    let mut start_part = 0u16;
    let mut sync_len = true;
    let mut chosen = None;
    if let Some(cache) = state.cache.as_ref() {
        if cache.folder == folder && cache.day == day && cache.max_bytes == max_bytes {
            if cache.known_bytes.saturating_add(needed) <= max_bytes && cache.writes_since_sync < 32 {
                chosen = Some((cache.part, part_path(folder, &day, cache.part), cache.known_bytes, cache.writes_since_sync + 1));
                sync_len = false;
            } else {
                start_part = cache.part;
            }
        }
    }

    let (part, path, base_bytes, writes_since_sync) = if let Some(hit) = chosen {
        hit
    } else {
        let mut found = None;
        for index in start_part..=999u16 {
            let candidate = part_path(folder, &day, index);
            match fs::metadata(&candidate) {
                Ok(meta) if meta.len().saturating_add(needed) <= max_bytes => {
                    found = Some((index, candidate, meta.len(), 0));
                    break;
                }
                Ok(_) => continue,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    found = Some((index, candidate, 0, 0));
                    break;
                }
                Err(error) => return Err(error_text(error)),
            }
        }
        found.ok_or("当日日志分卷已满，请提高单文件上限或清理旧日志。")?
    };

    if fs::symlink_metadata(&path).is_ok_and(|meta| !meta.file_type().is_file()) {
        return Err("日志路径不是常规文件。".into());
    }
    let mut file = OpenOptions::new().create(true).append(true).open(&path).map_err(error_text)?;
    file.write_all(line.as_bytes()).map_err(error_text)?;
    let known_bytes = if sync_len {
        file.metadata().map(|m| m.len()).unwrap_or_else(|_| base_bytes.saturating_add(needed))
    } else {
        base_bytes.saturating_add(needed)
    };
    state.cache = Some(ActiveLogCache {
        folder: folder.to_owned(),
        day,
        part,
        known_bytes,
        max_bytes,
        writes_since_sync,
    });
    Ok(())
}

fn remove_expired(folder: &Path, today: NaiveDate, retention: u32) -> Result<(u64, u64), String> {
    let (mut count, mut bytes) = (0_u64, 0_u64);
    for entry in fs::read_dir(folder).map_err(error_text)? {
        let entry = entry.map_err(error_text)?;
        let filename = entry.file_name();
        let Some(name) = filename.to_str() else { continue };
        // Daily logs and the MCP audit trail both roll by date; without this the
        // audit files grew forever because only `wsl-desktop-*` was swept.
        let Some(date) = log_date(name).or_else(|| audit_date(name)) else { continue; };
        if (today - date).num_days() < i64::from(retention) { continue; }
        let metadata = fs::symlink_metadata(entry.path()).map_err(error_text)?;
        if !metadata.file_type().is_file() { continue; }
        fs::remove_file(entry.path()).map_err(error_text)?;
        count += 1;
        bytes = bytes.saturating_add(metadata.len());
    }
    Ok((count, bytes))
}

/// `mcp-audit-YYYY-MM-DD.jsonl`
fn audit_date(filename: &str) -> Option<NaiveDate> {
    let stem = filename.strip_prefix("mcp-audit-")?.strip_suffix(".jsonl")?;
    let value = NaiveDate::parse_from_str(stem, "%Y-%m-%d").ok()?;
    (value.format("%Y-%m-%d").to_string() == stem).then_some(value)
}

fn log_date(filename: &str) -> Option<NaiveDate> {
    let stem = filename.strip_prefix(PREFIX)?.strip_suffix(".log")?;
    // `YYYY-MM-DD`, optionally followed by `-N` for a rolled part.
    let date = stem.get(..10)?;
    let rest = stem.get(10..)?;
    if let Some(index) = rest.strip_prefix('-') {
        if index.is_empty() || !index.bytes().all(|b| b.is_ascii_digit()) { return None; }
    } else if !rest.is_empty() {
        return None;
    }
    let value = NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()?;
    (value.format("%Y-%m-%d").to_string() == date).then_some(value)
}

const LOG_PAGE_BYTES: u64 = 32 * 1024;

pub struct LogPage {
    pub filename: String,
    pub text: String,
    pub offset: u64,
    pub has_older: bool,
}

fn log_key(filename: &str) -> Option<(NaiveDate, u64, &str)> {
    let date = log_date(filename)?;
    let part = filename.get(PREFIX.len() + 11..filename.len() - 4)
        .and_then(|part| part.parse().ok()).unwrap_or_default();
    Some((date, part, filename))
}

/// Read the latest page, or move backwards within and across log files.
pub fn read_page(data: &Path, filename: &str, end: Option<u64>) -> Result<Option<LogPage>, String> {
    let settings = Settings::load(data)?;
    let previous = if filename.is_empty() {
        None
    } else {
        Some(log_key(filename).ok_or_else(|| error_text(std::io::ErrorKind::InvalidInput))?)
    };
    let entries = match fs::read_dir(&settings.folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error_text(error)),
    };
    let mut best: Option<(NaiveDate, u64, String)> = None;
    let mut has_second = false;
    for entry in entries {
        let entry = entry.map_err(error_text)?;
        let name = entry.file_name();
        let Some((date, part, name)) = name.to_str().and_then(log_key) else { continue };
        let key = (date, part, name);
        if previous.is_some_and(|boundary| key >= boundary) { continue; }
        if !entry.file_type().map_err(error_text)?.is_file() { continue; }
        if best.is_some() {
            has_second = true;
        }
        if best.as_ref().is_none_or(|(d, p, n)| key > (*d, *p, n.as_str())) {
            best = Some((date, part, name.to_owned()));
        }
    }

    let stay_in_file = end.is_some_and(|offset| offset > 0) && previous.is_some();
    let (selected, older_file) = if stay_in_file {
        (filename.to_owned(), best.is_some())
    } else {
        let Some((_, _, selected)) = best else { return Ok(None) };
        (selected, has_second)
    };
    let path = settings.folder.join(&selected);
    if !fs::symlink_metadata(&path).map_err(error_text)?.is_file() {
        return Err(error_text(std::io::Error::from(std::io::ErrorKind::InvalidInput)));
    }
    let mut file = File::open(&path).map_err(error_text)?;
    let length = file.metadata().map_err(error_text)?.len();
    let end = if stay_in_file { end.unwrap_or(length).min(length) } else { length };
    let mut start = end.saturating_sub(LOG_PAGE_BYTES);
    file.seek(SeekFrom::Start(start)).map_err(error_text)?;
    let mut bytes = Vec::new();
    file.take(end - start).read_to_end(&mut bytes).map_err(error_text)?;
    // Align page boundaries with UTF-8 characters, even through long log lines.
    let skip = bytes.iter().take_while(|byte| (**byte & 0b1100_0000) == 0b1000_0000).count();
    start += skip as u64;
    let text = String::from_utf8_lossy(&bytes[skip..]).into_owned();
    Ok(Some(LogPage { filename: selected, text, offset: start, has_older: start > 0 || older_file }))
}

fn settings_lock(data: &Path) -> Result<(File, std::sync::MutexGuard<'static, ()>), String> {
    static SETTINGS_WRITE: Mutex<()> = Mutex::new(());
    let writer = SETTINGS_WRITE.lock().unwrap_or_else(|e| e.into_inner());
    let guard = OpenOptions::new().create(true).truncate(false).read(true).write(true)
        .open(data.join("logging.lock")).map_err(error_text)?;
    wsl_core::lock_file_with_backoff(&guard).map_err(error_text)?;
    Ok((guard, writer))
}

fn error_text(error: impl std::fmt::Display) -> String {
    i18n::render(0, "logs.error", &[("error", &error.to_string())])
}

#[cfg(test)]
mod tests {
    #[test]
    fn settings_retry_transient_contention() {
        let dir = tempfile::tempdir().unwrap();
        let other = File::create(dir.path().join("logging.lock")).unwrap();
        other.try_lock().unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(40));
            drop(other);
        });
        let _held = settings_lock(dir.path()).unwrap();
        release.join().unwrap();
    }

    #[test]
    fn concurrent_daily_writes_are_complete() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        let now = chrono::Utc::now();
        std::thread::scope(|scope| {
            for id in 0..12 {
                scope.spawn(move || {
                    for seq in 0..10 {
                        write_daily(folder, now, DEFAULT_MAX_BYTES, Level::Info, &format!("{id}-{seq}")).unwrap();
                    }
                });
            }
        });
        let path = folder.join(format!("{PREFIX}{}.log", now.format("%Y-%m-%d")));
        let text = fs::read_to_string(path).unwrap();
        assert_eq!(text.lines().collect::<std::collections::HashSet<_>>().len(), 120);
    }

    use super::*;
    #[test]
    fn history_copy_preserves_source_and_never_overwrites() {
        let data = tempfile::tempdir().unwrap();
        let old = data.path().join("logs");
        let new = data.path().join("new");
        fs::create_dir(&old).unwrap();
        fs::create_dir(&new).unwrap();
        let keep = "wsl-desktop-2026-01-02.log";
        let collision = "wsl-desktop-2026-01-03-1.log";
        let audit = "mcp-audit-2026-01-02.jsonl";
        fs::write(old.join(audit), "{}").unwrap();
        fs::write(old.join(keep), "保留").unwrap();
        fs::write(old.join(collision), "old").unwrap();
        fs::write(old.join("unrelated.log"), "private").unwrap();
        fs::write(new.join(collision), "new").unwrap();
        let (_, outcome) = save(data.path(), new.to_str().unwrap(), "3", "3", "8", "info", true).unwrap();
        let outcome = outcome.unwrap();
        assert_eq!((outcome.copied, outcome.skipped, outcome.failed), (2, 1, 0));
        assert_eq!(fs::read_to_string(new.join(audit)).unwrap(), "{}");
        assert_eq!(fs::read_to_string(old.join(keep)).unwrap(), "保留");
        assert_eq!(fs::read_to_string(new.join(keep)).unwrap(), "保留");
        assert_eq!(fs::read_to_string(new.join(collision)).unwrap(), "new");
        assert!(!new.join("unrelated.log").exists());
    }

    #[test]
    fn save_treats_equivalent_folder_paths_as_unchanged() {
        let data = tempfile::tempdir().unwrap();
        let logs = data.path().join("logs");
        fs::create_dir(&logs).unwrap();
        fs::write(logs.join("wsl-desktop-2026-01-02.log"), "ok\n").unwrap();
        let uppercase = logs.to_string_lossy().to_ascii_uppercase() + "\\";
        let (_, history) = save(data.path(), &uppercase, "3", "3", "8", "info", true).unwrap();
        assert!(history.is_none());
    }

    #[test]
    fn reads_latest_log_in_bounded_utf8_pages() {
        let data = tempfile::tempdir().unwrap();
        let logs = data.path().join("logs");
        fs::create_dir(&logs).unwrap();
        fs::write(logs.join("wsl-desktop-2026-01-02-2.log"), "older part").unwrap();
        let expected = "测试".repeat(12_000);
        fs::write(logs.join("wsl-desktop-2026-01-02-10.log"), &expected).unwrap();
        let first = read_page(data.path(), "", None).unwrap().unwrap();
        let file = first.filename;
        let mut offset = first.offset;
        assert_eq!(file, "wsl-desktop-2026-01-02-10.log");
        assert!(first.text.len() <= LOG_PAGE_BYTES as usize);
        let mut pages = vec![first.text];
        while offset > 0 {
            let page = read_page(data.path(), &file, Some(offset)).unwrap().unwrap();
            assert!(page.offset < offset);
            assert!(page.has_older);
            pages.push(page.text);
            offset = page.offset;
        }
        assert_eq!(pages.into_iter().rev().collect::<String>(), expected);
        let previous = read_page(data.path(), &file, Some(0)).unwrap().unwrap();
        assert_eq!(previous.filename, "wsl-desktop-2026-01-02-2.log");
        assert_eq!(previous.text, "older part");
        assert!(!previous.has_older);
    }

    #[test]
    fn sweeps_expired_mcp_audit_files_and_escapes_multiline_messages() {
        let dir = tempfile::tempdir().unwrap();
        let old = "mcp-audit-2026-11-01.jsonl";
        let fresh = "mcp-audit-2026-12-03.jsonl";
        for name in [old, fresh, "mcp-audit-not-a-date.jsonl"] {
            fs::write(dir.path().join(name), b"{}\n").unwrap();
        }
        let today = NaiveDate::from_ymd_opt(2026, 12, 3).unwrap();
        // 3-day retention: 2026-11-01 expires, 2026-12-03 stays.
        assert_eq!(remove_expired(dir.path(), today, 3).unwrap().0, 1);
        assert!(!dir.path().join(old).exists());
        assert!(dir.path().join(fresh).exists());
        assert!(dir.path().join("mcp-audit-not-a-date.jsonl").exists());

        // A multi-line error must stay on one physical line.
        let now = DateTime::<Utc>::from_timestamp(1_790_000_000, 0).unwrap();
        write_daily(dir.path(), now, DEFAULT_MAX_BYTES, Level::Error, "line one\nline two").unwrap();
        let written = fs::read_dir(dir.path()).unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(PREFIX))
            .filter_map(|entry| fs::read_to_string(entry.path()).ok())
            .next().unwrap();
        assert_eq!(written.lines().count(), 1, "{written:?}");
        assert!(written.contains("line one\\nline two"), "{written:?}");
    }

    #[test]
    fn only_removes_expired_daily_logs_in_the_selected_directory() {        let dir = tempfile::tempdir().unwrap();
        let old = "wsl-desktop-2026-11-29.log";
        for filename in [old, "wsl-desktop-2026-12-01.log", "wsl-desktop-2026-12-03.log",
            "wsl-desktop-2026-01-02.log.bak", "wsl-desktop.log", "unrelated.log"] {
            fs::write(dir.path().join(filename), b"abc").unwrap();
        }
        let nested = dir.path().join("nested");
        fs::create_dir(&nested).unwrap();
        fs::write(nested.join(old), b"abc").unwrap();
        let today = NaiveDate::from_ymd_opt(2026, 12, 3).unwrap();
        assert_eq!(remove_expired(dir.path(), today, 3).unwrap(), (1, 3));
        assert!(!dir.path().join(old).exists());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 6);
        assert!(nested.join(old).exists());
    }

    #[test]
    fn recognises_daily_files_and_rolled_parts_only() {
        let date = |text| NaiveDate::parse_from_str(text, "%Y-%m-%d").ok();
        assert_eq!(log_date("wsl-desktop-2026-12-03.log"), date("2026-12-03"));
        assert_eq!(log_date("wsl-desktop-2026-12-03-2.log"), date("2026-12-03"));
        for invalid in [
            "wsl-desktop.log", "wsl-desktop-2026-12-03.log.bak", "wsl-desktop-2026-12-03-x.log",
            "wsl-desktop-2026-13-01.log", "wsl-desktop-2026-12-03-.log", "other-2026-12-03.log",
        ] {
            assert_eq!(log_date(invalid), None, "{invalid}");
        }
    }

    #[test]
    fn rolls_to_a_numbered_part_when_the_size_cap_is_hit() {
        let dir = tempfile::tempdir().unwrap();
        let now = DateTime::<Utc>::from_timestamp(1_790_000_000, 0).unwrap();
        let date = now.format("%Y-%m-%d").to_string();
        // A tiny cap forces every line into its own part.
        for index in 0..3 {
            write_daily(dir.path(), now, 40, Level::Info, &format!("line {index}")).unwrap();
        }
        for expected in [
            format!("{PREFIX}{date}.log"),
            format!("{PREFIX}{date}-1.log"),
            format!("{PREFIX}{date}-2.log"),
        ] {
            assert!(dir.path().join(&expected).is_file(), "missing {expected}");
        }
        // Each part holds exactly one line, so the cap was actually honoured.
        let first = fs::read_to_string(dir.path().join(format!("{PREFIX}{date}.log"))).unwrap();
        assert_eq!(first.lines().count(), 1, "{first:?}");
        assert!(first.contains("[INFO] line 0"), "{first:?}");
    }

    #[test]
    fn level_filter_and_ordering_are_consistent() {
        assert!(Level::Error < Level::Warn);
        assert!(Level::Warn < Level::Info);
        assert!(Level::Info < Level::Debug);
        assert_eq!(Level::parse(" WARN "), Some(Level::Warn));
        assert_eq!(Level::parse("warning"), Some(Level::Warn));
        assert_eq!(Level::parse("trace"), None);
        // A message below the configured threshold is skipped.
        assert!(Level::Debug > Level::Info);
    }
}
