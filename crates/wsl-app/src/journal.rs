use crate::{i18n, scratch};
use serde_json::{json, Map, Value};
use std::{
    fs::{self, File, OpenOptions},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const LIMIT: usize = 75;
/// Stored verbatim in tasks.json; `i18n` renders it per language on display so
/// existing records keep working after a language switch.
const INTERRUPTED: &str = "待核对";

#[derive(Clone, Debug)]
pub struct TaskRecord {
    pub id: String,
    pub name: String,
    pub subject: String,
    pub status: String,
    pub message: String,
    pub started: u64,
    pub context: Value,
    pub scratch: Value,
    pub scratch_notice: Option<String>,
    pub extra: Map<String, Value>,
}

impl TaskRecord {
    fn from_value(mut value: Value) -> Self {
        let mut obj = value.as_object_mut().map(std::mem::take).unwrap_or_default();
        let take_str = |obj: &mut Map<String, Value>, key: &str| {
            obj.remove(key).and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default()
        };
        let id = take_str(&mut obj, "id");
        let name = take_str(&mut obj, "name");
        let subject = take_str(&mut obj, "subject");
        let status = take_str(&mut obj, "status");
        let message = take_str(&mut obj, "message");
        let started = obj.remove("started").and_then(|v| v.as_u64()).unwrap_or(0);
        let context = obj.remove("context").unwrap_or(Value::Null);
        let scratch = obj.remove("scratch").unwrap_or(Value::Null);
        let scratch_notice = obj.remove("scratch_notice").and_then(|v| v.as_str().map(str::to_owned));
        Self { id, name, subject, status, message, started, context, scratch, scratch_notice, extra: obj }
    }

    fn to_value(&self) -> Value {
        let mut obj = self.extra.clone();
        obj.insert("id".into(), json!(self.id));
        obj.insert("name".into(), json!(self.name));
        obj.insert("subject".into(), json!(self.subject));
        obj.insert("status".into(), json!(self.status));
        obj.insert("message".into(), json!(self.message));
        obj.insert("started".into(), json!(self.started));
        obj.insert("context".into(), self.context.clone());
        if !self.scratch.is_null() {
            obj.insert("scratch".into(), self.scratch.clone());
        }
        if let Some(notice) = &self.scratch_notice {
            obj.insert("scratch_notice".into(), json!(notice));
        }
        Value::Object(obj)
    }
}

pub struct Journal {
    path: PathBuf,
    records: Vec<TaskRecord>,
    _guard: File,
}

impl Journal {
    fn open(folder: &Path) -> Result<Self, String> {
        let guard = OpenOptions::new().create(true).truncate(false).read(true).write(true)
            .open(folder.join("tasks.lock")).map_err(error_text)?;
        guard.try_lock().map_err(|error| i18n::render(0, "task.lock_failed", &[("error", &error.to_string())]))?;
        let path = folder.join("tasks.json");
        let records = read(&path)?;
        Ok(Self { path, records, _guard: guard })
    }

    #[cfg(test)]
    pub fn begin(folder: &Path, name: &str, subject: &str) -> Result<Self, String> {
        Self::begin_with_context(folder, name, subject, Value::Null)
    }

    #[cfg(test)]
    pub fn begin_with_context(folder: &Path, name: &str, subject: &str, context: Value) -> Result<Self, String> {
        Self::begin_dispatch(folder, name, subject, context, None)
    }

    pub fn begin_dispatch(folder: &Path, name: &str, subject: &str, context: Value, id: Option<&str>) -> Result<Self, String> {
        let mut journal = Self::open(folder)?;
        if id.is_some_and(|id| journal.records.iter().any(|entry| entry.id == id)) {
            return Err(i18n::render(0, "task.already_recorded", &[]));
        }
        journal.mark_interrupted();
        journal.recover_scratch();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        journal.records.insert(0, TaskRecord {
            id: id.map(str::to_owned).unwrap_or_else(|| format!("{}-{}", std::process::id(), now.as_nanos())),
            name: name.to_owned(),
            subject: subject.to_owned(),
            status: "进行中".to_owned(),
            message: i18n::render(0, "task.preparing", &[]),
            started: now.as_secs(),
            context,
            scratch: Value::Null,
            scratch_notice: None,
            extra: Map::new(),
        });
        journal.records.truncate(LIMIT);
        journal.save()?;
        Ok(journal)
    }

    pub fn step(&mut self, stage: &str) -> Result<(), String> {
        if self.records[0].message != stage {
            self.records[0].message = stage.to_owned();
            self.save()?;
        }
        Ok(())
    }

    pub fn finish(&mut self, status: &str, message: &str) -> Result<(), String> {
        self.records[0].status = status.to_owned();
        self.records[0].message = message.to_owned();
        self.save()
    }

    pub fn scratch(&mut self, path: &Path, handed_off: bool) -> Result<(), String> {
        let mut entry = scratch::capture(path)?;
        let previous = &self.records[0].scratch;
        if !previous.is_null() && ["path", "file_id", "directory_id"].iter().any(|&key| previous[key] != entry[key]) {
            return Err("临时归档的路径或文件身份已变化，任务已暂停。".into());
        }
        entry["handed_off"] = json!(handed_off);
        self.records[0].scratch = entry;
        self.save()
    }

    fn recover_scratch(&mut self) -> bool {
        let mut changed = false;
        for record in &mut self.records {
            if record.status != "进行中" && record.scratch["handed_off"] == true
                && record.scratch["path"].as_str().is_some_and(|path| matches!(Path::new(path).try_exists(), Ok(false))) {
                record.scratch = Value::Null;
                changed = true;
                continue;
            }
            if record.status == "进行中" || record.scratch["handed_off"] != false {
                continue;
            }
            match scratch::recover(&record.scratch) {
                Ok(removed) => {
                    record.scratch_notice = removed.then(|| i18n::render(0, "task.scratch_recovered", &[]));
                    record.scratch = Value::Null;
                    changed = true;
                }
                Err(error) if record.scratch_notice.as_deref() != Some(error.as_str()) => {
                    record.scratch_notice = Some(error);
                    changed = true;
                }
                Err(_) => {}
            }
        }
        changed
    }

    fn mark_interrupted(&mut self) -> bool {
        let mut changed = false;
        for entry in &mut self.records {
            if entry.status == "进行中" {
                entry.status = INTERRUPTED.to_owned();
                changed = true;
            }
        }
        changed
    }

    fn save(&self) -> Result<(), String> {
        let folder = self.path.parent().ok_or("找不到任务记录目录。")?;
        let mut temporary = tempfile::NamedTempFile::new_in(folder).map_err(error_text)?;
        {
            let mut writer = BufWriter::new(&mut temporary);
            let values: Vec<Value> = self.records.iter().map(TaskRecord::to_value).collect();
            serde_json::to_writer(&mut writer, &values).map_err(error_text)?;
            writer.flush().map_err(error_text)?;
        }
        temporary.as_file().sync_all().map_err(error_text)?;
        temporary.persist(&self.path).map_err(error_text)?;
        Ok(())
    }
}

pub fn snapshot(folder: &Path) -> Result<Vec<TaskRecord>, String> {
    match Journal::open(folder) {
        Ok(mut journal) => {
            let interrupted = journal.mark_interrupted();
            let recovered = journal.recover_scratch();
            if interrupted || recovered { journal.save()?; }
            Ok(journal.records)
        }
        Err(_) => read(&folder.join("tasks.json")),
    }
}

pub fn recorded(folder: &Path) -> Result<Vec<TaskRecord>, String> {
    read(&folder.join("tasks.json"))
}

pub fn inspect_pending(folder: &Path, id: &str) -> Result<i18n::Notice, i18n::Notice> {
    let records = snapshot(folder).map_err(|error| i18n::Notice::raw(&error))?;
    let record = records.iter().find(|row| row.id == id && row.status == INTERRUPTED)
        .ok_or_else(|| i18n::Notice::key("task.record_missing", &[]))?;
    let context = &record.context;
    let instance = context["instance"].as_str().filter(|name| !name.is_empty());
    let target = context["target"].as_str().filter(|path| !path.is_empty()).map(Path::new);
    let mut evidence = Vec::new();
    if let Some(name) = instance {
        match wsl_core::distributions() {
            Ok(rows) => match rows.iter().find(|row| row.name.eq_ignore_ascii_case(name)) {
                Some(row) => {
                    evidence.push(i18n::Notice::DistroRegistered {
                        name: name.to_owned(),
                        version: row.version,
                    });
                    #[cfg(windows)]
                    if context["directory"] == true {
                        if let Some(path) = row.base_path.as_deref() {
                            evidence.push(i18n::Notice::key("task.registered_dir", &[("path", &wsl_core::display_windows_path(path))]));
                        } else if let Ok(registered) = wsl_core::registered_only() {
                            if let Some(path) = registered.iter()
                                .find(|row| row.name.eq_ignore_ascii_case(name)).and_then(|row| row.base_path.as_deref())
                            {
                                evidence.push(i18n::Notice::key("task.registered_dir", &[("path", &wsl_core::display_windows_path(path))]));
                            }
                        }
                    }
                }
                None => evidence.push(i18n::Notice::key("task.not_registered", &[("name", name)])),
            },
            Err(error) => evidence.push(i18n::Notice::key("task.registration_unavailable", &[("error", &error)])),
        }
    }
    if let Some(path) = target.filter(|path| path.is_absolute()) {
        let shown = wsl_core::display_windows_path(&path.to_string_lossy());
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_file() => evidence.push(i18n::Notice::key("task.target_file",
                &[("path", &shown), ("size", &metadata.len().to_string())])),
            Ok(metadata) if metadata.is_dir() => evidence.push(i18n::Notice::key("task.target_dir",
                &[("path", &shown)])),
            Ok(_) => evidence.push(i18n::Notice::key("task.target_other", &[("path", &shown)])),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                evidence.push(i18n::Notice::key("task.target_missing", &[("path", &shown)]))
            }
            Err(error) => evidence.push(i18n::Notice::key("task.target_unreadable",
                &[("path", &shown), ("error", &error.to_string())])),
        }
    }
    if evidence.is_empty() { return Err(i18n::Notice::key("task.old_record", &[])); }
    if let Some(notice) = record.scratch_notice.as_deref() {
        evidence.push(i18n::Notice::raw(notice));
    }
    if record.scratch["handed_off"] == true {
        if let Some(path) = record.scratch["path"].as_str() {
            evidence.push(i18n::Notice::key("task.scratch_in_use", &[("path", path)]));
        }
    }
    if context["directory"] == true {
        evidence.push(i18n::Notice::key("task.advice_directory", &[]));
    } else if target.is_some() {
        evidence.push(i18n::Notice::key("task.advice_backup", &[]));
    } else {
        evidence.push(i18n::Notice::key("task.advice_disk", &[]));
    }
    Ok(i18n::Notice::Composite(evidence))
}

fn read(path: &Path) -> Result<Vec<TaskRecord>, String> {
    match fs::read(path) {
        Ok(data) => {
            let values = serde_json::from_slice::<Vec<Value>>(&data).map_err(error_text)?;
            Ok(values.into_iter().map(TaskRecord::from_value).collect())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error_text(error)),
    }
}

fn error_text(error: impl std::fmt::Display) -> String {
    i18n::render(0, "task.journal_unavailable", &[("error", &error.to_string())])
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn distinguishes_active_interrupted_and_finished_tasks() {
        let folder = tempfile::tempdir().unwrap();
        let mut active = Journal::begin(folder.path(), "备份", "dev").unwrap();
        assert!(Journal::begin(folder.path(), "克隆", "other").is_err());
        active.step("正在导出").unwrap();
        assert_eq!(snapshot(folder.path()).unwrap()[0].status, "进行中");
        drop(active);
        let entries = snapshot(folder.path()).unwrap();
        assert_eq!(entries[0].status, "待核对");
        assert_eq!(entries[0].message, "正在导出");
        let task = Journal::begin(folder.path(), "克隆", "dev").unwrap();
        assert_eq!(snapshot(folder.path()).unwrap()[0].message, "正在准备任务");
        drop(task);
        let mut task = Journal::begin(folder.path(), "克隆", "dev").unwrap();
        task.finish("已完成", "已注册").unwrap();
        drop(task);
        assert_eq!(snapshot(folder.path()).unwrap()[0].status, "已完成");
    }

    #[test]
    fn examines_backup_path_without_marking_it_complete() {
        let folder = tempfile::tempdir().unwrap();
        let output = folder.path().join("backup.tar.gz");
        fs::write(&output, b"example").unwrap();
        let task = Journal::begin_with_context(folder.path(), "备份", "dev", json!({"target": output})).unwrap();
        let id = snapshot(folder.path()).unwrap()[0].id.clone();
        drop(task);
        assert!(inspect_pending(folder.path(), &id).unwrap().render(0).contains("文件存在，7 字节"));
        assert_eq!(snapshot(folder.path()).unwrap()[0].status, INTERRUPTED);
    }

    #[cfg(windows)]
    #[test]
    fn missing_handed_off_archive_is_not_reported_as_preserved() {
        let folder = tempfile::tempdir().unwrap();
        let stage = folder.path().join("wsl-desktop-stage-test");
        fs::create_dir(&stage).unwrap();
        let archive = stage.join("clone.tar");
        fs::write(&archive, b"data").unwrap();
        let mut task = Journal::begin(folder.path(), "克隆", "dev").unwrap();
        task.scratch(&archive, true).unwrap();
        drop(task);
        fs::remove_file(archive).unwrap();
        assert!(snapshot(folder.path()).unwrap()[0].scratch.is_null());
    }

    #[cfg(windows)]
    #[test]
    fn recovers_only_recorded_inactive_scratch_and_preserves_backup() {
        let folder = tempfile::tempdir().unwrap();
        let stage = folder.path().join("wsl-desktop-stage-test");
        fs::create_dir(&stage).unwrap();
        let archive = stage.join("backup.tar");
        fs::write(&archive, b"backup").unwrap();
        let committed = folder.path().join("committed.tar");
        fs::hard_link(&archive, &committed).unwrap();
        let mut task = Journal::begin(folder.path(), "备份", "dev").unwrap();
        task.scratch(&archive, false).unwrap();
        assert_eq!(snapshot(folder.path()).unwrap()[0].status, "进行中");
        assert!(archive.exists());
        drop(task);
        let entries = snapshot(folder.path()).unwrap();
        assert_eq!(entries[0].status, INTERRUPTED);
        assert!(entries[0].scratch_notice.as_deref().unwrap().contains("已回收"));
        assert!(!stage.exists());
        assert_eq!(fs::read(committed).unwrap(), b"backup");
    }

    #[cfg(windows)]
    #[test]
    fn preserves_handed_off_and_replaced_files_and_can_retry_locked_file() {
        use std::os::windows::fs::OpenOptionsExt;
        let folder = tempfile::tempdir().unwrap();
        let stage = folder.path().join("wsl-desktop-stage-test");
        fs::create_dir(&stage).unwrap();
        let archive = stage.join("restore.tar");
        fs::write(&archive, b"original").unwrap();
        let mut task = Journal::begin(folder.path(), "还原", "dev").unwrap();
        task.scratch(&archive, false).unwrap();
        task.scratch(&archive, true).unwrap();
        drop(task);
        assert_eq!(snapshot(folder.path()).unwrap()[0].scratch["handed_off"], true);
        assert!(archive.exists());

        let mut task = Journal::begin(folder.path(), "备份", "other").unwrap();
        task.scratch(&archive, false).unwrap();
        drop(task);
        let handle = OpenOptions::new().read(true).share_mode(1).open(&archive).unwrap();
        assert!(snapshot(folder.path()).unwrap()[0].scratch_notice.is_some());
        drop(handle);
        fs::rename(&archive, stage.join("user-kept.tar")).unwrap();
        fs::write(&archive, b"replacement").unwrap();
        assert!(snapshot(folder.path()).unwrap()[0].scratch_notice.as_deref().unwrap().contains("身份已变化"));
        assert_eq!(fs::read(&archive).unwrap(), b"replacement");
        assert_eq!(fs::read(stage.join("user-kept.tar")).unwrap(), b"original");
    }
}
