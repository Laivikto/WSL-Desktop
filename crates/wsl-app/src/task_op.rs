use crate::{i18n, proxy, TaskKind};
use serde_json::{json, Value};
use slint::SharedString;
use std::{
    path::Path,
    sync::atomic::Ordering,
};
use wsl_core::{CompactMode, Management, TaskProgress, TaskReporter, Wsl2Config};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TaskOp {
    ReadResources,
    SaveResources,
    DiskInfo,
    MoveDistro,
    Resize,
    Backup,
    Restore,
    Ssh,
    CreateHermesEnv,
    OpenHermesTerm,
    OpenEditor,
    CloneDistro,
    MigrateWsl1,
    InstallOnline,
    InstallHermes,
    OpenEditorAt,
    Compact,
}

impl TaskOp {
    pub fn from_kind(kind: TaskKind) -> Option<Self> {
        Some(match kind {
            TaskKind::None => return None,
            TaskKind::ReadResources => Self::ReadResources,
            TaskKind::SaveResources => Self::SaveResources,
            TaskKind::DiskInfo => Self::DiskInfo,
            TaskKind::MoveDistro => Self::MoveDistro,
            TaskKind::Resize => Self::Resize,
            TaskKind::Backup => Self::Backup,
            TaskKind::Restore => Self::Restore,
            TaskKind::Ssh => Self::Ssh,
            TaskKind::CreateHermesEnv => Self::CreateHermesEnv,
            TaskKind::OpenHermesTerm => Self::OpenHermesTerm,
            TaskKind::OpenEditor => Self::OpenEditor,
            TaskKind::CloneDistro => Self::CloneDistro,
            TaskKind::MigrateWsl1 => Self::MigrateWsl1,
            TaskKind::InstallOnline => Self::InstallOnline,
            TaskKind::InstallHermes => Self::InstallHermes,
            TaskKind::OpenEditorAt => Self::OpenEditorAt,
            TaskKind::Compact => Self::Compact,
        })
    }

    pub fn to_kind(self) -> TaskKind {
        match self {
            Self::ReadResources => TaskKind::ReadResources,
            Self::SaveResources => TaskKind::SaveResources,
            Self::DiskInfo => TaskKind::DiskInfo,
            Self::MoveDistro => TaskKind::MoveDistro,
            Self::Resize => TaskKind::Resize,
            Self::Backup => TaskKind::Backup,
            Self::Restore => TaskKind::Restore,
            Self::Ssh => TaskKind::Ssh,
            Self::CreateHermesEnv => TaskKind::CreateHermesEnv,
            Self::OpenHermesTerm => TaskKind::OpenHermesTerm,
            Self::OpenEditor => TaskKind::OpenEditor,
            Self::CloneDistro => TaskKind::CloneDistro,
            Self::MigrateWsl1 => TaskKind::MigrateWsl1,
            Self::InstallOnline => TaskKind::InstallOnline,
            Self::InstallHermes => TaskKind::InstallHermes,
            Self::OpenEditorAt => TaskKind::OpenEditorAt,
            Self::Compact => TaskKind::Compact,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadResources => "read-resources",
            Self::SaveResources => "save-resources",
            Self::DiskInfo => "disk-info",
            Self::MoveDistro => "move-distro",
            Self::Resize => "resize",
            Self::Backup => "backup",
            Self::Restore => "restore",
            Self::Ssh => "ssh",
            Self::CreateHermesEnv => "create-hermes-env",
            Self::OpenHermesTerm => "open-hermes-term",
            Self::OpenEditor => "open-editor",
            Self::CloneDistro => "clone-distro",
            Self::MigrateWsl1 => "migrate-wsl1",
            Self::InstallOnline => "install-online",
            Self::InstallHermes => "install-hermes",
            Self::OpenEditorAt => "open-editor-at",
            Self::Compact => "compact",
        }
    }

    /// Parse either string names (v0.3.8+) or legacy numeric kinds (`0..=16`) from `queue.json`.
    pub fn from_json(value: &Value) -> Option<Self> {
        if let Some(code) = value.as_i64() {
            return match code {
                0 => Some(Self::ReadResources),
                1 => Some(Self::SaveResources),
                2 => Some(Self::DiskInfo),
                3 => Some(Self::MoveDistro),
                4 => Some(Self::Resize),
                5 => Some(Self::Backup),
                6 => Some(Self::Restore),
                7 => Some(Self::Ssh),
                8 => Some(Self::CreateHermesEnv),
                9 => Some(Self::OpenHermesTerm),
                10 => Some(Self::OpenEditor),
                11 => Some(Self::CloneDistro),
                12 => Some(Self::MigrateWsl1),
                13 => Some(Self::InstallOnline),
                14 => Some(Self::InstallHermes),
                15 => Some(Self::OpenEditorAt),
                16 => Some(Self::Compact),
                _ => None,
            };
        }
        match value.as_str()? {
            "read-resources" => Some(Self::ReadResources),
            "save-resources" => Some(Self::SaveResources),
            "disk-info" => Some(Self::DiskInfo),
            "move-distro" => Some(Self::MoveDistro),
            "resize" => Some(Self::Resize),
            "backup" => Some(Self::Backup),
            "restore" => Some(Self::Restore),
            "ssh" => Some(Self::Ssh),
            "create-hermes-env" => Some(Self::CreateHermesEnv),
            "open-hermes-term" => Some(Self::OpenHermesTerm),
            "open-editor" => Some(Self::OpenEditor),
            "clone-distro" => Some(Self::CloneDistro),
            "migrate-wsl1" => Some(Self::MigrateWsl1),
            "install-online" => Some(Self::InstallOnline),
            "install-hermes" => Some(Self::InstallHermes),
            "open-editor-at" => Some(Self::OpenEditorAt),
            "compact" => Some(Self::Compact),
            _ => None,
        }
    }

    pub fn is_light(self) -> bool {
        matches!(
            self,
            Self::ReadResources
                | Self::SaveResources
                | Self::DiskInfo
                | Self::Ssh
                | Self::OpenHermesTerm
                | Self::OpenEditor
                | Self::OpenEditorAt
        )
    }

    pub fn description_in(
        self,
        language: u8,
        name: &str,
        first: &str,
        second: &str,
    ) -> Option<(String, String)> {
        let title = |id: &str| i18n::render(language, id, &[]);
        Some(match self {
            Self::MoveDistro => (title("kind.move"), format!("{name} → {first}")),
            Self::Resize => (
                title("kind.resize"),
                format!(
                    "{name} → {first}{}",
                    if first.trim().ends_with(|c: char| c.is_ascii_digit()) { " GiB" } else { "" }
                ),
            ),
            Self::Backup => (title("kind.backup"), format!("{name} → {first}")),
            Self::Restore => (title("kind.restore"), format!("{first} → {name} · {second}")),
            Self::CreateHermesEnv => (
                title("kind.hermes_env"),
                format!("{first} → Hermes-Agent · {second}"),
            ),
            Self::CloneDistro => (title("kind.clone"), format!("{name} → {first} · {second}")),
            Self::MigrateWsl1 => (title("kind.migrate"), format!("{name} → {first} · {second}")),
            Self::InstallOnline if first.trim().is_empty() => (
                title("kind.install"),
                format!("{name} · {}", i18n::render(language, "task.default_location", &[])),
            ),
            Self::InstallOnline => (title("kind.install"), format!("{name} → {first}")),
            Self::InstallHermes => (title("kind.hermes_install"), wsl_core::hermes::DISTRO.into()),
            Self::Compact if first.trim().eq_ignore_ascii_case("sparse") => {
                (title("kind.compact_sparse"), name.to_owned())
            }
            Self::Compact => (title("kind.compact"), name.to_owned()),
            _ => return None,
        })
    }

    pub fn context(self, name: &str, first: &str, second: &str) -> Value {
        let (instance, target, directory) = match self {
            Self::MoveDistro => (name, first, true),
            Self::Resize => (name, "", false),
            Self::Backup => ("", first, false),
            Self::Restore => (name, second, true),
            Self::CreateHermesEnv => ("Hermes-Agent", second, true),
            Self::CloneDistro | Self::MigrateWsl1 => (first, second, true),
            Self::InstallOnline => (name, first, true),
            Self::InstallHermes => (wsl_core::hermes::DISTRO, "", true),
            Self::Compact => (name, "", false),
            _ => ("", "", false),
        };
        json!({"instance": instance, "target": target, "directory": directory})
    }
}

#[derive(Clone, PartialEq, Debug)]
pub struct ManagementRequest {
    pub op: TaskOp,
    pub name: SharedString,
    pub first: SharedString,
    pub second: SharedString,
    pub third: SharedString,
}

impl ManagementRequest {
    pub fn references(&self, name: &str) -> bool {
        if name.is_empty() {
            return false;
        }
        let source = if matches!(self.op, TaskOp::CreateHermesEnv | TaskOp::InstallHermes) {
            wsl_core::hermes::DISTRO
        } else {
            self.name.trim()
        };
        source.eq_ignore_ascii_case(name)
            || (matches!(self.op, TaskOp::CloneDistro | TaskOp::MigrateWsl1)
                && self.first.trim().eq_ignore_ascii_case(name))
    }

    pub fn description(&self) -> Option<(String, String)> {
        self.op
            .description_in(i18n::language_index(), self.name.as_str(), self.first.as_str(), self.second.as_str())
    }
}

pub fn task_status<T>(result: &Result<T, String>) -> &'static str {
    match result {
        Ok(_) => "已完成",
        Err(error) if error.starts_with("任务已取消") => "已取消",
        Err(error) if error.starts_with("已请求停止") => "待核对",
        Err(error)
            if error.contains("超时")
                || error.contains("无法确认")
                || error.contains("无法核对 WSL 版本")
                || error.starts_with("导入未完成") =>
        {
            "待核对"
        }
        Err(_) => "未完成",
    }
}

pub fn run_management(
    op: TaskOp,
    name: &str,
    first: &str,
    second: &str,
    third: &str,
    task: &TaskReporter<'_>,
    data: &Path,
) -> Result<String, String> {
    if op == TaskOp::InstallHermes {
        let profile = proxy::Profile::load(data)?;
        let address = profile.hermes_proxy()?;
        return wsl_core::hermes::install(
            task,
            address.as_deref().map(|address| (address, profile.bypass.as_str())),
        );
    }
    if op == TaskOp::InstallOnline {
        if wsl_core::distributions()?.iter().any(|row| row.name.eq_ignore_ascii_case(name)) {
            return Err(format!("「{name}」已注册，可在「我的发行版」打开。"));
        }
        task.phase("WSL 正在下载并注册发行版", true);
        wsl_core::install_online_cancellable(
            name,
            Some(first),
            &|sample| {
                if let Some(percent) = sample.percent {
                    task.step(TaskProgress {
                        stage: "WSL 正在下载并注册发行版",
                        done: u64::from(percent),
                        total: Some(100),
                        can_cancel: true,
                        bytes_per_second: None,
                    });
                } else if let Some(bytes) = sample.bytes {
                    task.step(TaskProgress {
                        stage: "WSL 正在下载并注册发行版",
                        done: bytes,
                        total: None,
                        can_cancel: true,
                        bytes_per_second: None,
                    });
                }
            },
            &|| task.cancelled.load(Ordering::Acquire),
        )?;
        task.phase("正在核对新发行版的注册信息", false);
        if wsl_core::distributions()?.iter().any(|row| row.name.eq_ignore_ascii_case(name)) {
            return Ok(format!("「{name}」已安装并注册。"));
        }
        return Err("安装命令已结束，暂时无法确认发行版是否已注册。".into());
    }
    let operation = match op {
        TaskOp::ReadResources => Management::ReadResources,
        TaskOp::SaveResources => Management::Resources { cpu: first, memory: second, swap: third },
        TaskOp::DiskInfo => Management::DiskInfo { distro: name },
        TaskOp::MoveDistro => Management::Move { distro: name, destination: first },
        TaskOp::Resize => Management::Resize { distro: name, size: first },
        TaskOp::Backup => Management::Backup { distro: name, archive: first, level: second },
        TaskOp::Restore => {
            Management::Restore { distro: name, archive: first, destination: second, version: third }
        }
        TaskOp::Ssh => Management::Ssh { distro: name, mode: first },
        TaskOp::CreateHermesEnv => {
            Management::Restore { distro: "Hermes-Agent", archive: first, destination: second, version: "2" }
        }
        TaskOp::OpenHermesTerm => Management::Hermes { distro: "Hermes-Agent" },
        TaskOp::OpenEditor => Management::VsCode { distro: name },
        TaskOp::OpenEditorAt => Management::VsCodeAt { distro: name, executable: first },
        TaskOp::CloneDistro => Management::Clone { source: name, name: first, destination: second },
        TaskOp::MigrateWsl1 => {
            Management::MigrateWsl1 { source: name, name: first, destination: second }
        }
        TaskOp::Compact => {
            let mode = CompactMode::parse(first)?;
            Management::Compact { distro: name, mode }
        }
        TaskOp::InstallOnline | TaskOp::InstallHermes => unreachable!(),
    };
    wsl_core::manage(operation, task)
}

pub fn wsl2_config_indices(cfg: &Wsl2Config) -> (i32, i32, i32, i32, i32) {
    let bool_index = |val: Option<&str>| match val.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("true") => 2,
        Some("false") => 3,
        _ => 0,
    };
    let net = match cfg.networking_mode.as_deref().map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("nat") => 2,
        Some("mirrored") => 3,
        _ => 0,
    };
    let reclaim = match cfg.auto_memory_reclaim.as_deref().map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("disabled") => 2,
        Some("gradual") => 3,
        Some("dropcache") => 4,
        _ => 0,
    };
    (
        net,
        bool_index(cfg.dns_tunneling.as_deref()),
        bool_index(cfg.firewall.as_deref()),
        reclaim,
        bool_index(cfg.sparse_vhd.as_deref()),
    )
}

pub fn wsl2_advanced_from_indices(
    net: i32,
    dns: i32,
    fw: i32,
    reclaim: i32,
    sparse: i32,
) -> [&'static str; 5] {
    let bool_val = |index: i32| match index {
        1 => "default",
        2 => "true",
        3 => "false",
        _ => "",
    };
    let net_val = match net {
        1 => "default",
        2 => "nat",
        3 => "mirrored",
        _ => "",
    };
    let reclaim_val = match reclaim {
        1 => "default",
        2 => "disabled",
        3 => "gradual",
        4 => "dropcache",
        _ => "",
    };
    [net_val, bool_val(dns), bool_val(fw), reclaim_val, bool_val(sparse)]
}

/// Render a byte count with a unit that keeps the number readable.
pub fn human_bytes(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * 1024 * 1024;
    match bytes {
        b if b >= GIB => format!("{:.2} GiB", b as f64 / GIB as f64),
        b if b >= MIB => format!("{:.1} MiB", b as f64 / MIB as f64),
        b if b >= KIB => format!("{:.0} KiB", b as f64 / KIB as f64),
        b => format!("{b} B"),
    }
}

pub fn resource_input(text: &str, key: &str) -> String {
    let Some(value) = text
        .lines()
        .find_map(|line| line.split_once('=').filter(|(k, _)| *k == key).map(|(_, v)| v.trim().to_ascii_uppercase()))
    else {
        return String::new();
    };
    if key == "processors" {
        return value.parse::<u32>().map(|n| n.to_string()).unwrap_or_default();
    }
    match wsl_core::resource_mib(&value) {
        Some(mb) if mb % 1024 == 0 => (mb / 1024).to_string(),
        Some(mb) => format!("{mb}MB"),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_references_and_task_op_round_trip() {
        let mut job = ManagementRequest {
            op: TaskOp::CloneDistro,
            name: "ubuntu".into(),
            first: " Copy ".into(),
            second: "".into(),
            third: "".into(),
        };
        assert!(job.references("Ubuntu") && job.references("copy"));
        assert!(!job.references("Debian"));
        job.op = TaskOp::Backup;
        assert!(!job.references("Copy"));
        job.op = TaskOp::InstallHermes;
        assert!(job.references("Hermes-Agent"));
        job.op = TaskOp::Compact;
        job.name = "Debian".into();
        assert!(job.references("debian"));

        for i in 0..=16 {
            let op = TaskOp::from_json(&json!(i)).unwrap();
            assert_eq!(TaskOp::from_json(&json!(op.as_str())), Some(op));
            assert_eq!(TaskOp::from_kind(op.to_kind()), Some(op));
        }
    }

    #[test]
    fn wsl2_index_mapping_round_trips() {
        let cfg = Wsl2Config {
            networking_mode: Some("Mirrored".into()),
            dns_tunneling: Some("true".into()),
            firewall: Some("false".into()),
            auto_memory_reclaim: Some("gradual".into()),
            sparse_vhd: Some("true".into()),
            ..Default::default()
        };
        let (net, dns, fw, reclaim, sparse) = wsl2_config_indices(&cfg);
        assert_eq!((net, dns, fw, reclaim, sparse), (3, 2, 3, 3, 2));
        assert_eq!(
            wsl2_advanced_from_indices(net, dns, fw, reclaim, sparse),
            ["mirrored", "true", "false", "gradual", "true"]
        );
        assert_eq!(
            wsl2_advanced_from_indices(0, 1, 0, 4, 3),
            ["", "default", "", "dropcache", "false"]
        );
    }

    #[test]
    fn resource_fields_preserve_fractional_sizes() {
        let config = "config\nprocessors=8\nmemory=4096MB\nswap=0GB";
        assert_eq!(resource_input(config, "processors"), "8");
        assert_eq!(resource_input(config, "memory"), "4");
        assert_eq!(resource_input(config, "swap"), "0");
        assert_eq!(resource_input("memory=1536MiB", "memory"), "1536MB");
        assert_eq!(resource_input("memory=8G", "memory"), "8");
        assert_eq!(resource_input("memory=16GiB", "memory"), "16");
        assert_eq!(resource_input("swap=0", "swap"), "0");
    }
}
