use crate::task_op::{ManagementRequest, TaskOp};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    fs::{self, File, OpenOptions},
    io::{BufWriter, Write},
    path::{Path, PathBuf},
};

pub const LIMIT: usize = 8;

pub struct Queue {
    path: PathBuf,
    _lock: File,
    pub entries: VecDeque<Entry>,
    pub paused: bool,
}

#[derive(Clone)]
pub struct Entry {
    pub id: String,
    pub request: ManagementRequest,
}

impl Queue {
    pub fn open(folder: &Path) -> Result<Self, String> {
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(folder.join("queue.lock"))
            .map_err(error_text)?;
        lock.try_lock().map_err(|error| format!("另一个窗口正在管理任务队列：{error}"))?;
        let path = folder.join("queue.json");
        let entries = match fs::read(&path) {
            Ok(data) => {
                let values: Vec<Value> = serde_json::from_slice(&data).map_err(error_text)?;
                if values.len() > LIMIT {
                    return Err("保存的等待任务超过队列上限。".into());
                }
                values.iter().map(Entry::read).collect::<Result<VecDeque<_>, _>>()?
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => VecDeque::new(),
            Err(error) => return Err(error_text(error)),
        };
        Ok(Self { path, _lock: lock, paused: !entries.is_empty(), entries })
    }

    pub fn replace(&mut self, entries: VecDeque<Entry>) -> Result<(), String> {
        let folder = self.path.parent().ok_or("找不到任务队列目录。")?;
        let mut file = tempfile::NamedTempFile::new_in(folder).map_err(error_text)?;
        {
            let mut writer = BufWriter::new(&mut file);
            serde_json::to_writer(&mut writer, &entries.iter().map(Entry::value).collect::<Vec<_>>())
                .map_err(error_text)?;
            writer.flush().map_err(error_text)?;
        }
        file.as_file().sync_all().map_err(error_text)?;
        file.persist(&self.path).map_err(error_text)?;
        self.entries = entries;
        Ok(())
    }

    pub fn enqueue(&mut self, request: ManagementRequest) -> Result<(), String> {
        if self.entries.iter().any(|entry| entry.request == request) {
            return Err("同一操作已在队列中。".into());
        }
        if self.entries.len() >= LIMIT {
            return Err(format!("队列已满，最多可保存 {LIMIT} 项（含正在执行的队首任务）。"));
        }
        let mut entries = self.entries.clone();
        entries.push_back(Entry::new(request));
        self.replace(entries)
    }

    pub fn remove_id(&mut self, id: &str) -> Result<(), String> {
        let mut entries = self.entries.clone();
        entries.retain(|entry| entry.id != id);
        self.replace(entries)
    }

    pub fn discard_dispatched(&mut self, journal: &[crate::journal::TaskRecord]) -> Result<(), String> {
        let mut entries = self.entries.clone();
        entries.retain(|entry| !journal.iter().any(|record| record.id == entry.id));
        if entries.len() != self.entries.len() {
            self.replace(entries)?;
        }
        Ok(())
    }
}

impl Entry {
    pub fn new(request: ManagementRequest) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::time::{SystemTime, UNIX_EPOCH};
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        Self { id: format!("{}-{nanos}-{sequence}", std::process::id()), request }
    }

    fn value(&self) -> Value {
        let request = &self.request;
        json!({
            "id": self.id,
            "kind": request.op.as_str(),
            "name": request.name.as_str(),
            "first": request.first.as_str(),
            "second": request.second.as_str(),
            "third": request.third.as_str(),
        })
    }

    fn read(value: &Value) -> Result<Self, String> {
        let field = |key| value[key].as_str().ok_or("等待任务记录不完整。");
        let id = field("id")?.to_owned();
        let op = TaskOp::from_json(&value["kind"]).ok_or("等待任务类型无效。")?;
        let request = ManagementRequest {
            op,
            name: field("name")?.into(),
            first: field("first")?.into(),
            second: field("second")?.into(),
            third: field("third")?.into(),
        };
        if id.is_empty() || request.description().is_none() {
            return Err("等待任务记录无效。".into());
        }
        Ok(Self { id, request })
    }
}

fn error_text(error: impl std::fmt::Display) -> String {
    format!("无法读取或保存任务队列：{error}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::journal::Journal;

    fn request(op: TaskOp, name: &str, path: &str) -> ManagementRequest {
        ManagementRequest {
            op,
            name: name.into(),
            first: path.into(),
            second: "".into(),
            third: "".into(),
        }
    }

    #[test]
    fn restores_waiting_jobs_but_excludes_interrupted_dispatch() {
        let folder = tempfile::tempdir().unwrap();
        let data = folder.path();
        let mut queue = Queue::open(data).unwrap();
        assert!(Queue::open(data).is_err());
        queue.enqueue(request(TaskOp::Backup, "old", "E:/backup.tar")).unwrap();
        queue.enqueue(request(TaskOp::InstallOnline, "Debian", "E:/Debian")).unwrap();
        assert!(queue.enqueue(request(TaskOp::InstallOnline, "Debian", "E:/Debian")).is_err());
        let id = queue.entries[0].id.clone();
        let task = Journal::begin_dispatch(data, "备份发行版", "old", Value::Null, Some(&id)).unwrap();
        drop(task);
        drop(queue);
        let mut queue = Queue::open(data).unwrap();
        assert!(queue.paused);
        assert_eq!(queue.entries.len(), 2);
        let snapshot = crate::journal::snapshot(data).unwrap();
        assert_eq!(snapshot[0].status, "待核对");
        assert!(Journal::begin_dispatch(data, "备份发行版", "old", Value::Null, Some(&id)).is_err());
        queue.discard_dispatched(&snapshot).unwrap();
        assert_eq!(queue.entries.len(), 1);
        assert_eq!(queue.entries[0].request.first.as_str(), "E:/Debian");
        queue.remove_id(&queue.entries[0].id.clone()).unwrap();
        drop(queue);
        assert!(Queue::open(data).unwrap().entries.is_empty());
    }

    #[test]
    fn reads_legacy_numeric_queue_entries() {
        let folder = tempfile::tempdir().unwrap();
        let data = folder.path();
        let legacy = json!([
            {"id": "job-1", "kind": 5, "name": "Ubuntu", "first": "D:/out.tar.gz", "second": "balanced", "third": ""},
            {"id": "job-2", "kind": 16, "name": "Debian", "first": "offline", "second": "", "third": ""}
        ]);
        fs::write(data.join("queue.json"), serde_json::to_vec(&legacy).unwrap()).unwrap();
        let queue = Queue::open(data).unwrap();
        assert_eq!(queue.entries.len(), 2);
        assert_eq!(queue.entries[0].request.op, TaskOp::Backup);
        assert_eq!(queue.entries[1].request.op, TaskOp::Compact);
    }
}
