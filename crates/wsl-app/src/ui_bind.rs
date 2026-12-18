use crate::{
    i18n::{self, Notice},
    journal, logging, platform, queue,
    task_op::ManagementRequest,
    AppState, CatalogRow, Dashboard, DistroRow, TaskRow,
};
use slint::{ComponentHandle, Model, SharedString, VecModel};
use std::{
    cell::Cell,
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex},
};
use wsl_core::{format_bytes, Distribution, DistroSystem};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(usize)]
pub enum NoticeSlot {
    Message = 0,
    Home = 1,
    Queue = 2,
    Management = 3,
    Light = 4,
    Advanced = 5,
    Catalog = 6,
    Hermes = 7,
    TaskCheck = 8,
    Log = 9,
    LogEmpty = 10,
    Mcp = 11,
    Proxy = 12,
    WslDiagnostic = 13,
}

const SLOT_COUNT: usize = 14;

#[derive(Default)]
pub struct NoticeStore {
    slots: [Notice; SLOT_COUNT],
}

impl NoticeStore {
    pub fn set(&mut self, window: &Dashboard, slot: NoticeSlot, notice: Notice) {
        self.slots[slot as usize] = notice;
        self.apply_slot(window, slot);
    }

    pub fn clear(&mut self, window: &Dashboard, slot: NoticeSlot) {
        self.set(window, slot, Notice::Empty);
    }

    pub fn reapply_all(&mut self, window: &Dashboard) {
        if window.get_home_notice().is_empty() {
            self.slots[NoticeSlot::Home as usize] = Notice::Empty;
        }
        if window.get_advanced_notice().is_empty() {
            self.slots[NoticeSlot::Advanced as usize] = Notice::Empty;
        }
        for idx in 0..SLOT_COUNT {
            if !self.slots[idx].is_empty() {
                let slot = match idx {
                    0 => NoticeSlot::Message,
                    1 => NoticeSlot::Home,
                    2 => NoticeSlot::Queue,
                    3 => NoticeSlot::Management,
                    4 => NoticeSlot::Light,
                    5 => NoticeSlot::Advanced,
                    6 => NoticeSlot::Catalog,
                    7 => NoticeSlot::Hermes,
                    8 => NoticeSlot::TaskCheck,
                    9 => NoticeSlot::Log,
                    10 => NoticeSlot::LogEmpty,
                    11 => NoticeSlot::Mcp,
                    12 => NoticeSlot::Proxy,
                    _ => NoticeSlot::WslDiagnostic,
                };
                self.apply_slot(window, slot);
            }
        }
    }

    fn apply_slot(&self, window: &Dashboard, slot: NoticeSlot) {
        let text: SharedString = self.slots[slot as usize].render_current().into();
        match slot {
            NoticeSlot::Message => window.set_message(text),
            NoticeSlot::Home => window.set_home_notice(text),
            NoticeSlot::Queue => window.global::<AppState>().set_queue_notice(text),
            NoticeSlot::Management => window.global::<AppState>().set_management_message(text),
            NoticeSlot::Light => window.set_light_notice(text),
            NoticeSlot::Advanced => window.set_advanced_notice(text),
            NoticeSlot::Catalog => window.set_catalog_message(text),
            NoticeSlot::Hermes => window.set_hermes_message(text),
            NoticeSlot::TaskCheck => window.set_task_check_result(text),
            NoticeSlot::Log => window.set_log_notice(text),
            NoticeSlot::LogEmpty => window.set_log_empty(text),
            NoticeSlot::Mcp => window.set_mcp_notice(text),
            NoticeSlot::Proxy => window.set_proxy_notice(text),
            NoticeSlot::WslDiagnostic => window.set_wsl_diagnostic(text),
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn apply_refresh_result(
    window: &Dashboard,
    rows: &Arc<Mutex<Vec<Distribution>>>,
    distro_model: &Rc<VecModel<DistroRow>>,
    rows_initialized: &Rc<Cell<bool>>,
    systems: &HashMap<String, DistroSystem>,
    result: Result<Vec<Distribution>, String>,
    action_error: Option<String>,
    fallback: Option<Vec<Distribution>>,
    notices: &mut NoticeStore,
) {
    let app = window.global::<AppState>();
    app.set_light_busy(false);
    app.set_busy(app.get_management_active());
    window.set_home_loading(false);
    let mut issue = action_error;
    let mut changed = !rows_initialized.get();
    {
        let mut current = rows.lock().unwrap();
        match result {
            Ok(list) => {
                if *current != list {
                    *current = list;
                    changed = true;
                }
            }
            Err(_) if fallback.is_some() && issue.is_none() => {
                let fb = fallback.unwrap();
                if *current != fb {
                    *current = fb;
                    changed = true;
                }
            }
            Err(error) => {
                let error = if let Some(list) = fallback {
                    if *current != list {
                        *current = list;
                        changed = true;
                    }
                    format!("正在显示本机登记的发行版，实时状态不可用。\n{error}")
                } else if !current.is_empty() {
                    for row in current.iter_mut() {
                        if row.running.is_some() {
                            row.running = None;
                            changed = true;
                        }
                    }
                    format!("正在显示上次查询的发行版，实时状态不可用。\n{error}")
                } else {
                    error
                };
                issue = Some(match issue {
                    Some(action_error) => format!("{action_error}\n\n{error}"),
                    None => error,
                });
            }
        }
        let pending_stop = window.get_pending_stop();
        if !pending_stop.is_empty()
            && !current
                .iter()
                .any(|row| row.name.eq_ignore_ascii_case(pending_stop.as_str()) && row.running == Some(true))
        {
            window.set_pending_stop("".into());
        }
        if changed {
            show_rows(window, distro_model, &current, systems);
            rows_initialized.set(true);
        }
    }
    window.set_failed(issue.is_some());
    if let Some(error) = issue {
        window.set_failed(true);
        notices.set(window, NoticeSlot::Message, Notice::raw(&error));
    }
}

pub fn apply_log_settings(window: &Dashboard, settings: &logging::Settings, populate: bool) {
    window.set_log_path(settings.folder.to_string_lossy().as_ref().into());
    window.set_log_summary(settings.summary().into());
    if populate {
        window.set_log_folder(window.get_log_path());
        window.set_log_retention(settings.retention.to_string().into());
        window.set_log_interval(settings.interval.to_string().into());
        window.set_log_max_mib((settings.max_bytes / (1024 * 1024)).max(1).to_string().into());
        window.set_log_level(settings.level.as_str().to_ascii_lowercase().into());
    }
}

pub fn check_logs(
    data: PathBuf,
    reply: slint::Weak<Dashboard>,
    notices: Arc<Mutex<NoticeStore>>,
    manual: bool,
) {
    std::thread::spawn(move || {
        let result = logging::cleanup(&data, manual);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(window) = reply.upgrade() else { return };
            if manual {
                window.set_log_busy(false);
            }
            match result {
                Ok((settings, summary)) => {
                    apply_log_settings(&window, &settings, false);
                    if let Some((count, bytes)) = summary.filter(|_| manual) {
                        notices.lock().unwrap().set(
                            &window,
                            NoticeSlot::Log,
                            Notice::key(
                                "logs.cleaned",
                                &[("count", &count.to_string()), ("bytes", &bytes.to_string())],
                            ),
                        );
                    }
                }
                Err(error) if manual => {
                    notices.lock().unwrap().set(&window, NoticeSlot::Log, Notice::raw(&error));
                }
                Err(_) => {}
            }
        });
    });
}

pub fn refresh_editor_options(
    window: &Dashboard,
    detected: &[wsl_core::EditorInfo],
    saved_path: &str,
) {
    let mut options: Vec<SharedString> = Vec::with_capacity(detected.len() + 2);
    options.push(i18n::t("editor.auto", &[]).into());
    for editor in detected {
        options.push(editor.name.into());
    }
    let trimmed = saved_path.trim();
    let selected_index = if trimmed.is_empty() {
        0
    } else if let Some(index) = detected
        .iter()
        .position(|editor| editor.path.to_string_lossy().eq_ignore_ascii_case(trimmed))
    {
        (index + 1) as i32
    } else {
        options.push(i18n::t("editor.custom", &[]).into());
        (detected.len() + 1) as i32
    };
    let label = if !trimmed.is_empty() {
        wsl_core::editor_display_name(Path::new(trimmed)).unwrap_or_default()
    } else {
        detected.first().map_or("", |editor| editor.name)
    };
    window.set_editor_options(slint::ModelRc::new(VecModel::from(options)));
    window.set_editor_option_index(selected_index);
    window.set_preferred_editor_label(label.into());
}

pub fn update_queue_view(window: &Dashboard, queue: &queue::Queue, queue_running: bool) {
    let rows: Vec<_> = queue
        .entries
        .iter()
        .skip(usize::from(queue_running))
        .filter_map(|entry| entry.request.description())
        .map(|(title, subject)| SharedString::from(format!("{title} · {subject}")))
        .collect();
    window.set_queued_tasks(slint::ModelRc::new(VecModel::from(rows)));
    window.global::<AppState>().set_queue_paused(queue.paused && !queue.entries.is_empty());
}

pub fn apply_task_records(
    window: &Dashboard,
    result: Result<Vec<journal::TaskRecord>, String>,
) {
    match result {
        Ok(entries) => {
            let rows: Vec<_> = entries
                .iter()
                .map(|entry| {
                    let scratch = if entry.scratch["handed_off"] == true {
                        i18n::t("task.scratch_kept", &[])
                    } else {
                        i18n::notice(entry.scratch_notice.as_deref().unwrap_or_default())
                    };
                    TaskRow {
                        id: entry.id.as_str().into(),
                        title: i18n::task_title(&entry.name).into(),
                        subject: i18n::task_subject(&entry.subject).into(),
                        status: entry.status.as_str().into(),
                        detail: i18n::notice(&entry.message).into(),
                        scratch: scratch.into(),
                        can_check: !entry.context.is_null(),
                    }
                })
                .collect();
            window.set_task_records(slint::ModelRc::new(VecModel::from(rows)));
            window.set_task_history_error("".into());
        }
        Err(error) => window.set_task_history_error(i18n::notice(&error).into()),
    }
}

pub fn update_task_view(folder: &Path, reply: slint::Weak<Dashboard>) {
    let result = journal::snapshot(folder);
    let _ = slint::invoke_from_event_loop(move || {
        let Some(window) = reply.upgrade() else { return };
        apply_task_records(&window, result);
    });
}

/// Build the MCP client snippet for this executable.
///
/// Lifecycle tools are only offered when a distribution is named, matching the
/// server's own `--allow-lifecycle NAME` contract.
pub fn mcp_client_config(executable: &Path, distro: &str) -> String {
    let mut args = vec!["--mcp".to_owned()];
    let distro = distro.trim();
    if !distro.is_empty() {
        args.push("--allow-lifecycle".into());
        args.push(distro.to_owned());
    }
    let config = serde_json::json!({
        "mcpServers": {
            "wsl-desktop": {
                "command": executable.to_string_lossy(),
                "args": args,
            }
        }
    });
    serde_json::to_string_pretty(&config).unwrap_or_default()
}

pub fn apply_language(ui: &Dashboard, index: i32) -> Result<&'static str, String> {
    let (locale, code) = match index {
        0 => ("", "zh"),
        1 => ("en", "en"),
        2 => ("ja", "ja"),
        _ => return Err("Invalid language selection.".into()),
    };
    slint::select_bundled_translation(locale).map_err(|error| error.to_string())?;
    i18n::set_language(index);
    ui.global::<AppState>().set_language_index(index);
    Ok(code)
}

pub fn save_language(path: &Path, code: &str) -> std::io::Result<()> {
    platform::write_text_atomic(path, &format!("{code}\n"))
}

pub fn was_stopped(rows: &[Distribution], name: &str) -> bool {
    rows.iter()
        .any(|row| row.name.eq_ignore_ascii_case(name) && row.running == Some(false))
}

pub fn can_run_light(window: &Dashboard, target: &str) -> bool {
    window.global::<AppState>().invoke_available(target.into())
}

pub fn selected_index(names: &[SharedString], selected: &str) -> i32 {
    names
        .iter()
        .position(|name| name.as_str() == selected)
        .map_or(-1, |index| index as i32)
}

pub fn show_rows(
    ui: &Dashboard,
    distro_model: &Rc<VecModel<DistroRow>>,
    all: &[Distribution],
    systems: &HashMap<String, DistroSystem>,
) {
    let names: Vec<SharedString> = all.iter().map(|row| row.name.as_str().into()).collect();
    let selected = ui.get_management_name();
    let model = ui.get_management_names();
    if model.row_count() != names.len()
        || names.iter().enumerate().any(|(i, name)| model.row_data(i).as_ref() != Some(name))
    {
        let index = selected_index(&names, &selected);
        ui.set_management_names(slint::ModelRc::new(VecModel::from(names)));
        ui.set_management_index(index);
        if index < 0 && !selected.is_empty() {
            ui.set_move_path("".into());
            ui.set_archive_path("".into());
            ui.set_disk_capacity("".into());
        }
        ui.set_management_name(if index >= 0 { selected } else { SharedString::default() });
    }
    let query = ui.get_query().trim().to_lowercase();
    let rows: Vec<_> = all
        .iter()
        .filter(|item| item.name.to_lowercase().contains(&query))
        .map(|item| {
            let probe = systems.get(&item.name.to_ascii_lowercase());
            let (os_id, pretty) = probe
                .map(|s| (s.id.as_str(), s.pretty_name.as_str()))
                .unwrap_or(("", ""));
            let icon_id = if os_id.is_empty() {
                guess_id_from_name(&item.name)
            } else {
                os_id.to_owned()
            };
            let (mark, tint) = palette_for(&icon_id);
            let disk_size = match (item.vhdx_allocated_bytes, item.vhdx_bytes) {
                (Some(alloc), Some(logical)) if alloc.saturating_add(1024 * 1024) < logical => {
                    format!("{} / {}", format_bytes(alloc), format_bytes(logical))
                }
                (Some(alloc), _) => format_bytes(alloc),
                (None, Some(logical)) => format_bytes(logical),
                (None, None) => String::new(),
            };
            DistroRow {
                name: item.name.as_str().into(),
                badge: match item.version {
                    Some(1) => "WSL 1",
                    Some(2) => "WSL 2",
                    _ => "WSL",
                }
                .into(),
                mark: mark.into(),
                tint: slint::Color::from_rgb_u8(tint.0, tint.1, tint.2),
                running: item.running == Some(true),
                state_known: item.running.is_some(),
                is_default: item.default,
                os_id: icon_id.into(),
                os_pretty: pretty.into(),
                os_known: !os_id.is_empty(),
                storage_path: item
                    .base_path
                    .as_deref()
                    .map_or_else(String::new, wsl_core::display_windows_path)
                    .into(),
                disk_size: disk_size.into(),
            }
        })
        .collect();
    ui.set_distro_count(all.len() as i32);
    ui.set_running_count(all.iter().filter(|item| item.running == Some(true)).count() as i32);
    ui.set_unknown_count(all.iter().filter(|item| item.running.is_none()).count() as i32);

    let existing = distro_model.row_count();
    let common = existing.min(rows.len());
    for (i, new_row) in rows.iter().take(common).enumerate() {
        if distro_model.row_data(i).as_ref() != Some(new_row) {
            distro_model.set_row_data(i, new_row.clone());
        }
    }
    for new_row in rows.iter().skip(common) {
        distro_model.push(new_row.clone());
    }
    while distro_model.row_count() > rows.len() {
        distro_model.remove(distro_model.row_count() - 1);
    }
}

pub fn set_catalog(window: &Dashboard, items: Vec<(String, String)>) {
    let rows: Vec<_> = items
        .into_iter()
        .map(|(id, label)| CatalogRow { id: id.into(), label: label.into() })
        .collect();
    window.set_catalog(slint::ModelRc::new(VecModel::from(rows)));
}

pub fn build_editor_request(distro: SharedString, preferred: &str) -> ManagementRequest {
    ManagementRequest {
        op: crate::task_op::TaskOp::OpenEditor,
        name: distro,
        first: preferred.trim().into(),
        second: "".into(),
        third: "".into(),
    }
}

fn guess_id_from_name(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    for key in [
        "ubuntu", "debian", "fedora", "arch", "alpine", "opensuse", "suse", "centos", "kali",
        "oracle", "rocky", "alma", "mint", "manjaro", "void", "gentoo", "nixos",
    ] {
        if lower.contains(key) {
            return key.to_string();
        }
    }
    "linux".into()
}

fn palette_for(id: &str) -> (&'static str, (u8, u8, u8)) {
    match id {
        "ubuntu" => ("U", (233, 84, 32)),
        "debian" => ("D", (215, 10, 83)),
        "fedora" => ("F", (60, 110, 180)),
        "arch" => ("A", (23, 147, 209)),
        "alpine" => ("α", (13, 89, 127)),
        "opensuse" | "suse" => ("S", (115, 186, 37)),
        "centos" => ("C", (147, 80, 158)),
        "kali" => ("K", (38, 120, 191)),
        "oracle" => ("O", (200, 16, 46)),
        "rocky" => ("R", (16, 179, 130)),
        "alma" => ("L", (18, 35, 56)),
        "mint" => ("M", (135, 195, 62)),
        "manjaro" => ("M", (52, 190, 90)),
        "void" => ("V", (71, 130, 90)),
        "gentoo" => ("G", (84, 74, 138)),
        "nixos" => ("N", (82, 119, 195)),
        _ => ("W", (124, 58, 237)),
    }
}
