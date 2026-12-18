pub mod disk;
pub mod editor;
pub mod lifecycle;
pub mod ssh;
pub mod wslconfig;

use super::{distributions, Distribution};
use crate::archive::TaskReporter;
use std::path::{Path, PathBuf};

pub use disk::{
    disk_snapshot, disk_snapshot_for, vhdx_sizes, CompactMode, DiskSnapshot, RootUsage, VhdxSize,
};
pub use editor::{detected_editors, editor_display_name, EditorInfo};
pub use wslconfig::{format_wsl2_advanced, read_wsl2_config, resource_mib, Wsl2Config};

pub enum Management<'a> {
    Resources { cpu: &'a str, memory: &'a str, swap: &'a str },
    ReadResources,
    Wsl2Advanced {
        networking_mode: &'a str,
        dns_tunneling: &'a str,
        firewall: &'a str,
        auto_memory_reclaim: &'a str,
        sparse_vhd: &'a str,
    },
    WslAutoProxy(Option<bool>),
    DiskInfo { distro: &'a str },
    Compact { distro: &'a str, mode: CompactMode },
    Move { distro: &'a str, destination: &'a str },
    Resize { distro: &'a str, size: &'a str },
    Backup { distro: &'a str, archive: &'a str, level: &'a str },
    Restore { distro: &'a str, archive: &'a str, destination: &'a str, version: &'a str },
    Clone { source: &'a str, name: &'a str, destination: &'a str },
    MigrateWsl1 { source: &'a str, name: &'a str, destination: &'a str },
    Ssh { distro: &'a str, mode: &'a str },
    Editor { distro: &'a str, executable: &'a str },
    Hermes { distro: &'a str },
}

pub fn manage(operation: Management<'_>, task: &TaskReporter<'_>) -> Result<String, String> {
    match operation {
        Management::ReadResources => wslconfig::read_resources(),
        Management::Wsl2Advanced {
            networking_mode,
            dns_tunneling,
            firewall,
            auto_memory_reclaim,
            sparse_vhd,
        } => wslconfig::save_advanced(
            networking_mode,
            dns_tunneling,
            firewall,
            auto_memory_reclaim,
            sparse_vhd,
        ),
        Management::WslAutoProxy(value) => wslconfig::manage_auto_proxy(value),
        Management::Resources { cpu, memory, swap } => wslconfig::save_resources(cpu, memory, swap),
        Management::DiskInfo { distro } => disk::format_disk_info(&disk_snapshot(distro)?),
        Management::Compact { distro, mode } => disk::compact_vhdx(distro, mode, task),
        Management::Move { distro, destination } => disk::move_distro(distro, destination, task),
        Management::Resize { distro, size } => disk::resize_distro(distro, size, task),
        Management::Backup { distro, archive, level } => {
            lifecycle::backup_distro(distro, archive, level, task)
        }
        Management::Restore { distro, archive, destination, version } => {
            lifecycle::restore_distro(distro, archive, destination, version, task)
        }
        Management::Clone { source, name, destination } => {
            lifecycle::clone_distro(source, name, destination, task)
        }
        Management::MigrateWsl1 { source, name, destination } => {
            lifecycle::migrate_wsl1(source, name, destination, task)
        }
        Management::Ssh { distro, mode } => ssh::manage_ssh(distro, mode),
        Management::Editor { distro, executable } => {
            let trimmed = executable.trim();
            editor::open_in_editor(distro, (!trimmed.is_empty()).then_some(trimmed))
        }
        Management::Hermes { distro } => {
            if !distro.eq_ignore_ascii_case(crate::hermes::DISTRO) {
                return Err("请选择 Hermes 专用实例。".into());
            }
            crate::hermes::terminal()?;
            Ok("已打开 Hermes-Agent 专用终端。".into())
        }
    }
}

pub(super) fn instance(name: &str) -> Result<Distribution, String> {
    distributions()?
        .into_iter()
        .find(|row| row.name.eq_ignore_ascii_case(name.trim()))
        .ok_or_else(|| format!("找不到发行版「{}」。", name.trim()))
}

pub(super) fn registered_instance(name: &str) -> Result<Distribution, String> {
    let trimmed = name.trim();
    #[cfg(windows)]
    if let Ok(rows) = super::registered_from_registry() {
        if let Some(row) = rows.into_iter().find(|row| row.name.eq_ignore_ascii_case(trimmed)) {
            return Ok(row);
        }
    }
    instance(trimmed)
}

pub(super) fn base_path_of(row: &Distribution) -> Result<PathBuf, String> {
    match row.base_path.as_deref() {
        Some(path) if !path.trim().is_empty() => Ok(PathBuf::from(path)),
        _ => storage(&row.name),
    }
}

#[cfg(windows)]
pub(super) fn storage(name: &str) -> Result<PathBuf, String> {
    super::registered_only()?
        .into_iter()
        .find(|row| row.name.eq_ignore_ascii_case(name.trim()))
        .and_then(|row| row.base_path)
        .map(PathBuf::from)
        .ok_or_else(|| "找不到已注册的存储位置。".into())
}

#[cfg(not(windows))]
pub(super) fn storage(_: &str) -> Result<PathBuf, String> {
    Err("仅支持 Windows。".into())
}

pub(super) fn io_error(error: impl std::fmt::Display) -> String {
    error.to_string()
}

/// Render a byte count with a unit that keeps the number readable.
pub fn format_bytes(bytes: u64) -> String {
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

pub(super) fn absolute(value: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(value.trim());
    if !path.is_absolute() {
        return Err("请输入完整的绝对路径。".into());
    }
    Ok(path)
}

pub(super) fn path_text(path: &Path) -> Result<&str, String> {
    path.to_str().ok_or_else(|| "路径包含无法传递给 WSL 的字符。".into())
}
