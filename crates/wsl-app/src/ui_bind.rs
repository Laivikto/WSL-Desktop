use crate::{
    i18n::{self, Feedback},
    journal, logging, platform,
    prefs::AppPrefs,
    queue,
    task_op::{human_bytes, ManagementRequest, TaskOp},
    CatalogRow, Dashboard, DistroRow, Localized, SystemRow, TaskRow,
};
use slint::{ComponentHandle, Model, SharedString, VecModel};
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex},
};
use wsl_core::Distribution;

pub fn apply_refresh_result(
    window: &Dashboard,
    rows: &Arc<Mutex<Vec<Distribution>>>,
    result: Result<Vec<Distribution>, String>,
    action_error: Option<String>,
    fallback: Option<Vec<Distribution>>,
) {
    window.set_light_busy(false);
    window.set_busy(window.get_management_active());
    window.set_home_loading(false);
    let mut issue = action_error;
    match result {
        Ok(list) => {
            *rows.lock().unwrap() = list;
        }
        Err(_) if fallback.is_some() && issue.is_none() => {
            *rows.lock().unwrap() = fallback.unwrap();
        }
        Err(error) => {
            let mut current = rows.lock().unwrap();
            let error = if let Some(list) = fallback {
                *current = list;
                format!("正在显示本机登记的发行版，实时状态不可用。\n{error}")
            } else if !current.is_empty() {
                for row in current.iter_mut() {
                    row.running = None;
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
    window.set_failed(issue.is_some());
    let current = rows.lock().unwrap();
    let pending_stop = window.get_pending_stop();
    if !pending_stop.is_empty()
        && !current
            .iter()
            .any(|row| row.name.eq_ignore_ascii_case(pending_stop.as_str()) && row.running == Some(true))
    {
        window.set_pending_stop("".into());
    }
    show_rows(window, &current);
    if let Some(error) = issue {
        window.set_failed(true);
        window.set_message_text(Feedback::raw(&error).into());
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

pub fn check_logs(data: PathBuf, reply: slint::Weak<Dashboard>, manual: bool) {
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
                        window.set_log_notice_text(
                            Feedback::key(
                                "logs.cleaned",
                                &[("count", &count.to_string()), ("bytes", &bytes.to_string())],
                            )
                            .into(),
                        );
                    }
                }
                Err(error) if manual => window.set_log_notice_text(Feedback::raw(&error).into()),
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

pub fn update_queue_view(window: &Dashboard, queue: &queue::Queue) {
    let rows: Vec<_> = queue
        .entries
        .iter()
        .skip(usize::from(window.get_queue_running()))
        .filter_map(|entry| entry.request.description())
        .map(|(title, subject)| SharedString::from(format!("{title} · {subject}")))
        .collect();
    window.set_queued_tasks(slint::ModelRc::new(VecModel::from(rows)));
    window.set_queue_paused(queue.paused && !queue.entries.is_empty());
}

pub fn update_task_view(folder: &Path, reply: slint::Weak<Dashboard>) {
    let result = journal::snapshot(folder);
    let _ = slint::invoke_from_event_loop(move || {
        let Some(window) = reply.upgrade() else { return };
        match result {
            Ok(entries) => {
                let rows: Vec<_> = entries
                    .iter()
                    .map(|entry| {
                        let field = |key: &str| SharedString::from(entry[key].as_str().unwrap_or_default());
                        let scratch = if entry["scratch"]["handed_off"] == true {
                            i18n::t("task.scratch_kept", &[])
                        } else {
                            i18n::notice(entry["scratch_notice"].as_str().unwrap_or_default())
                        };
                        TaskRow {
                            id: field("id"),
                            title: i18n::task_title(field("name").as_str()).into(),
                            subject: i18n::task_subject(field("subject").as_str()).into(),
                            status: field("status"),
                            detail: i18n::notice(field("message").as_str()).into(),
                            scratch: scratch.into(),
                            can_check: !entry["context"].is_null(),
                        }
                    })
                    .collect();
                window.set_task_records(slint::ModelRc::new(VecModel::from(rows)));
                window.set_task_history_error("".into());
            }
            Err(error) => window.set_task_history_error(i18n::notice(&error).into()),
        }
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
    ui.set_language_index(index);
    Ok(code)
}

pub fn save_language(path: &Path, code: &str) -> std::io::Result<()> {
    platform::write_text_atomic(path, &format!("{code}\n"))
}

pub fn was_stopped(rows: &[Distribution], name: &str) -> bool {
    rows.iter()
        .any(|row| row.name.eq_ignore_ascii_case(name) && row.running == Some(false))
}

pub fn finish_light(window: &Dashboard, refresh: bool) {
    window.set_light_busy(false);
    window.set_busy(window.get_management_active());
    if refresh {
        window.set_refresh_pending(true);
    }
    window.invoke_queue_wakeup();
}

pub fn can_run_light(window: &Dashboard, target: &str) -> bool {
    window.invoke_available(target.into())
}

pub fn selected_index(names: &[SharedString], selected: &str) -> i32 {
    names
        .iter()
        .position(|name| name.as_str() == selected)
        .map_or(-1, |index| index as i32)
}

pub fn show_rows(ui: &Dashboard, all: &[Distribution]) {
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
    let systems = ui.get_distro_systems();
    let lookup = |name: &str| -> Option<(String, String)> {
        for i in 0..systems.row_count() {
            let row = systems.row_data(i)?;
            if row.name.as_str().eq_ignore_ascii_case(name) {
                return Some((row.id.to_string(), row.pretty.to_string()));
            }
        }
        None
    };
    let rows: Vec<_> = all
        .iter()
        .filter(|item| item.name.to_lowercase().contains(&query))
        .map(|item| {
            let probe = lookup(&item.name);
            let (os_id, pretty) = probe.clone().unwrap_or_else(|| (String::new(), String::new()));
            let icon_id = if os_id.is_empty() {
                guess_id_from_name(&item.name)
            } else {
                os_id.clone()
            };
            let (mark, tint) = palette_for(&icon_id);
            let disk_size = match (item.vhdx_allocated_bytes, item.vhdx_bytes) {
                (Some(alloc), Some(logical)) if alloc.saturating_add(1024 * 1024) < logical => {
                    format!("{} / {}", human_bytes(alloc), human_bytes(logical))
                }
                (Some(alloc), _) => human_bytes(alloc),
                (None, Some(logical)) => human_bytes(logical),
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
    ui.set_distros(slint::ModelRc::new(VecModel::from(rows)));
}

pub fn run_advanced<F, T>(ui: &Dashboard, name: &str, refresh: bool, work: F, after: T)
where
    F: FnOnce() -> Result<Feedback, String> + Send + 'static,
    T: FnOnce(&Dashboard) + Send + 'static,
{
    let Some(window) = ui.as_weak().upgrade() else { return };
    if !can_run_light(&window, name) {
        window.set_advanced_notice_text(Feedback::raw("已有任务正在运行，请完成后重试。").into());
        return;
    }
    window.set_busy(true);
    window.set_light_busy(true);
    window.set_confirmation_mismatch(false);
    window.set_advanced_notice_text(Feedback::key("manage.working", &[]).into());
    let reply = ui.as_weak();
    let target = name.to_owned();
    std::thread::spawn(move || {
        let result = work();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(window) = reply.upgrade() else { return };
            let success = result.is_ok();
            let source = result.unwrap_or_else(|error| Feedback::raw(&error));
            window.set_unregistering("".into());
            if window.get_advanced_distro().eq_ignore_ascii_case(&target) {
                window.set_advanced_notice_text(source.into());
                if success {
                    after(&window);
                }
            }
            finish_light(&window, success && refresh);
        });
    });
}

pub fn wire_editor_callbacks(
    ui: &Dashboard,
    prefs: &Rc<RefCell<AppPrefs>>,
    preferences: &Path,
    detected: &[wsl_core::EditorInfo],
    submit: &Rc<dyn Fn(ManagementRequest)>,
) {
    let detected = detected.to_vec();
    let prefs_select = Rc::clone(prefs);
    let path_select = preferences.to_path_buf();
    let ui_select = ui.as_weak();
    let detected_select = detected.clone();
    ui.on_select_editor_option(move |index| {
        let Some(window) = ui_select.upgrade() else { return };
        let new_path = if index <= 0 {
            String::new()
        } else if let Some(editor) = detected_select.get((index - 1) as usize) {
            editor.path.to_string_lossy().into_owned()
        } else {
            return;
        };
        window.set_vscode_path(new_path.as_str().into());
        let mut guard = prefs_select.borrow_mut();
        guard.editor_path = new_path;
        let notice = match guard.save(&path_select) {
            Ok(()) => {
                refresh_editor_options(&window, &detected_select, &guard.editor_path);
                if guard.editor_path.is_empty() {
                    Feedback::key("editor.reset_auto", &[])
                } else {
                    let label = detected_select
                        .get((index - 1) as usize)
                        .map_or("Editor", |e| e.name);
                    Feedback::key("editor.default_saved", &[("editor", label)])
                }
            }
            Err(error) => Feedback::key("theme.save_failed", &[("error", &error.to_string())]),
        };
        window.set_light_notice_text(notice.into());
    });

    let prefs_save = Rc::clone(prefs);
    let path_save = preferences.to_path_buf();
    let ui_save = ui.as_weak();
    let detected_save = detected.clone();
    ui.on_save_editor_path(move |raw_path| {
        let Some(window) = ui_save.upgrade() else { return };
        let trimmed = raw_path.trim().to_owned();
        let notice = if trimmed.is_empty() {
            let mut guard = prefs_save.borrow_mut();
            guard.editor_path.clear();
            match guard.save(&path_save) {
                Ok(()) => {
                    refresh_editor_options(&window, &detected_save, "");
                    Feedback::key("editor.reset_auto", &[])
                }
                Err(error) => Feedback::key("theme.save_failed", &[("error", &error.to_string())]),
            }
        } else {
            let candidate = Path::new(&trimmed);
            match (candidate.is_file(), wsl_core::editor_display_name(candidate)) {
                (true, Some(name)) => {
                    let mut guard = prefs_save.borrow_mut();
                    guard.editor_path = trimmed.clone();
                    match guard.save(&path_save) {
                        Ok(()) => {
                            refresh_editor_options(&window, &detected_save, &trimmed);
                            Feedback::key("editor.default_saved", &[("editor", name)])
                        }
                        Err(error) => {
                            Feedback::key("theme.save_failed", &[("error", &error.to_string())])
                        }
                    }
                }
                _ => Feedback::key("editor.invalid", &[]),
            }
        };
        window.set_light_notice_text(notice.into());
    });

    let prefs_open = Rc::clone(prefs);
    let submit_open = Rc::clone(submit);
    ui.on_open_preferred_editor(move |distro| {
        let preferred = prefs_open.borrow().editor_path.clone();
        let trimmed = preferred.trim();
        let request = if trimmed.is_empty() {
            ManagementRequest {
                op: TaskOp::OpenEditor,
                name: distro,
                first: "".into(),
                second: "".into(),
                third: "".into(),
            }
        } else {
            ManagementRequest {
                op: TaskOp::OpenEditorAt,
                name: distro,
                first: trimmed.into(),
                second: "".into(),
                third: "".into(),
            }
        };
        submit_open(request);
    });
}

pub fn set_catalog(window: &Dashboard, items: Vec<(String, String)>) {
    let rows: Vec<_> = items
        .into_iter()
        .map(|(id, label)| CatalogRow { id: id.into(), label: label.into() })
        .collect();
    window.set_catalog(slint::ModelRc::new(VecModel::from(rows)));
}

pub fn set_systems(window: &Dashboard, list: &[(String, wsl_core::DistroSystem)]) {
    let rows: Vec<SystemRow> = list
        .iter()
        .map(|(n, s)| SystemRow {
            name: n.clone().into(),
            id: s.id.clone().into(),
            pretty: s.pretty_name.clone().into(),
        })
        .collect();
    window.set_distro_systems(slint::ModelRc::new(VecModel::from(rows)));
}

pub fn set_localized_default_notice(window: &Dashboard) {
    window.set_home_notice_text(Localized::default());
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
