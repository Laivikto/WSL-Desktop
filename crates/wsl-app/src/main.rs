#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use i18n::Feedback;
use prefs::AppPrefs;
use slint::{ComponentHandle, Model};
use std::{
    cell::RefCell,
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use task_op::{
    human_bytes, resource_input, run_management, task_status, wsl2_advanced_from_indices,
    wsl2_config_indices, ManagementRequest, TaskOp,
};
use wsl_core::{Action, DistroSystem, Management, TaskProgress, TaskReporter};

slint::include_modules!();

fn main() -> Result<(), slint::PlatformError> {
    if std::env::args_os().nth(1).is_some_and(|arg| arg == "--mcp") {
        std::process::exit(match mcp::serve() {
            Ok(()) => 0,
            Err(error) => {
                eprintln!("WSL Desktop MCP: {error}");
                1
            }
        });
    }
    if std::env::args_os().nth(1).is_some_and(|arg| arg == "--check-catalog") {
        let log_dir = platform::data_dir().join("logs");
        match wsl_core::online_distributions() {
            Ok(rows) => {
                platform::append_log(&log_dir, &format!("在线目录验证通过，共 {} 个发行版", rows.len()))
            }
            Err(error) => {
                platform::append_log(&log_dir, &error.replace('\n', " "));
                std::process::exit(1);
            }
        }
        return Ok(());
    }
    if std::env::args_os().nth(1).is_some_and(|arg| arg == "--check-wsl") {
        let report = wsl_core::distributions();
        let log_dir = platform::data_dir().join("logs");
        match report {
            Ok(rows) => {
                let known = rows.iter().filter(|row| row.running.is_some()).count();
                platform::append_log(
                    &log_dir,
                    &format!("命令验证通过，共 {} 个发行版，其中 {known} 个已读取实时状态", rows.len()),
                );
            }
            Err(error) => {
                platform::append_log(&log_dir, &error.replace('\n', " "));
                std::process::exit(1);
            }
        }
        return Ok(());
    }

    let ui = Dashboard::new()?;
    ui.on_size_preview(|input| {
        let trimmed = input.trim();
        if trimmed.eq_ignore_ascii_case("default") {
            "default".into()
        } else {
            wsl_core::resource_mib(trimmed)
                .map(|mb| format!("{mb} MB").into())
                .unwrap_or_default()
        }
    });
    ui.on_same_name(|left, right| left.eq_ignore_ascii_case(&right));
    ui.set_app_version(env!("CARGO_PKG_VERSION").into());
    let (data, temporary_data) = platform::writable_data_dir();
    if temporary_data {
        ui.set_temporary_data_path(data.to_string_lossy().as_ref().into());
    }
    let log_dir = data.join("logs");
    let preferences = data.join("settings.toml");
    let app_prefs = Rc::new(RefCell::new(AppPrefs::load(&preferences)));
    let current = Arc::new(Mutex::new(Vec::new()));
    let language_file = data.join("language.txt");
    let language = fs::read_to_string(&language_file).unwrap_or_default();
    let index = match language.trim() {
        "en" => 1,
        "ja" => 2,
        _ => 0,
    };
    if ui_bind::apply_language(&ui, index).is_err() {
        let _ = ui_bind::apply_language(&ui, 0);
    }

    let detected_editors = Rc::new(wsl_core::detected_editors());
    {
        let editor_path = app_prefs.borrow().editor_path.clone();
        ui.set_vscode_path(editor_path.as_str().into());
        ui_bind::refresh_editor_options(&ui, &detected_editors, &editor_path);
    }

    type SharedQueue = Rc<RefCell<Result<queue::Queue, String>>>;
    let language_queue: Rc<RefCell<Option<SharedQueue>>> = Rc::new(RefCell::new(None));
    let language_ui = ui.as_weak();
    let language_data = data.clone();
    let language_queue_slot = Rc::clone(&language_queue);
    let language_prefs = Rc::clone(&app_prefs);
    let language_editors = Rc::clone(&detected_editors);
    ui.on_set_language(move |index| {
        let Some(window) = language_ui.upgrade() else { return };
        let result = ui_bind::apply_language(&window, index)
            .and_then(|code| ui_bind::save_language(&language_file, code).map_err(|error| error.to_string()));
        window.set_language_error(result.err().unwrap_or_default().into());
        ui_bind::refresh_editor_options(&window, &language_editors, &language_prefs.borrow().editor_path);
        window.invoke_refresh_tasks();
        if let Ok(settings) = logging::Settings::load(&language_data) {
            window.set_log_summary(settings.summary().into());
        }
        if let Some(pending) = language_queue_slot.borrow().as_ref() {
            if let Ok(queue) = pending.borrow().as_ref() {
                ui_bind::update_queue_view(&window, queue);
            }
        }
    });

    let initial_dark = match app_prefs.borrow().theme.as_str() {
        "dark" => true,
        "light" => false,
        _ => platform::windows_prefers_dark().unwrap_or(false),
    };
    ui.set_dark(initial_dark);
    ui.set_theme_mode(app_prefs.borrow().theme.as_str().into());

    #[cfg(windows)]
    platform::watch_theme(ui.as_weak());
    ui.set_log_path(log_dir.to_string_lossy().as_ref().into());
    ui.set_log_folder(ui.get_log_path());
    match logging::Settings::load(&data) {
        Ok(settings) => ui_bind::apply_log_settings(&ui, &settings, true),
        Err(error) => ui.set_log_notice_text(Feedback::raw(&error).into()),
    }
    match proxy::Profile::load(&data) {
        Ok(profile) => {
            ui.set_proxy_mode(profile.mode);
            ui.set_proxy_address(profile.address.into());
            ui.set_proxy_username(profile.username.into());
            ui.set_proxy_password(profile.password.into());
            ui.set_proxy_bypass(profile.bypass.into());
            ui.set_proxy_test_url(profile.test_url.into());
        }
        Err(error) => {
            ui.set_proxy_notice_text(Feedback::key("proxy.read_failed", &[("error", &error)]).into());
        }
    }

    let refresh_ui = ui.as_weak();
    let refresh_rows = Arc::clone(&current);
    let dashboard_session = Arc::new(Mutex::new(None));
    let worker_log = data.clone();
    let shutdown_session = Arc::clone(&dashboard_session);
    let run = Rc::new(move |action: Option<(String, Action)>, automatic: bool| {
        let Some(window) = refresh_ui.upgrade() else { return };
        let is_shutdown = matches!(action, Some((_, Action::Shutdown)));
        if is_shutdown
            && (window.get_busy()
                || window.get_light_busy()
                || window.get_hermes_busy()
                || window.get_queued_tasks().row_count() != 0)
        {
            return;
        }
        if window.get_busy() {
            if action.is_none() && !automatic {
                window.set_refresh_pending(true);
            }
            let Some((name, Action::OpenTerminal | Action::Start | Action::Stop | Action::Restart)) =
                action.as_ref()
            else {
                return;
            };
            if !ui_bind::can_run_light(&window, name) {
                return;
            }
        }
        window.set_light_busy(true);
        window.set_busy(true);
        if !automatic {
            window.set_home_loading(true);
            ui_bind::set_localized_default_notice(&window);
            window.set_failed(false);
            window.set_message_text(
                match &action {
                    Some((name, Action::Install)) => Feedback::key("catalog.installing", &[("name", name)]),
                    _ => Feedback::raw("正在与 WSL 通信…"),
                }
                .into(),
            );
        }

        let log = worker_log.clone();
        let reply = refresh_ui.clone();
        let rows = Arc::clone(&refresh_rows);
        let session = Arc::clone(&shutdown_session);
        std::thread::spawn(move || {
            let verify_state = match &action {
                Some((name, Action::Start)) => Some((name.clone(), true)),
                Some((name, Action::Stop)) => Some((name.clone(), false)),
                _ => None,
            };
            if is_shutdown {
                let _ = hermes_dashboard::stop(&session);
            }
            let action_error = action.and_then(|(name, action)| wsl_core::act(&name, action).err());
            let result = wsl_core::distributions();
            let action_error = action_error.or_else(|| {
                let (name, expected) = verify_state?;
                let state = result
                    .as_ref()
                    .ok()
                    .and_then(|list| list.iter().find(|row| row.name.eq_ignore_ascii_case(&name)))
                    .and_then(|row| row.running);
                if state == Some(expected) {
                    return None;
                }
                let target = if expected { "启动" } else { "停止" };
                Some(format!("暂时无法确认「{name}」是否已{target}。请刷新查看实时状态。"))
            });
            let status = match (&result, &action_error) {
                (_, Some(_)) => "发行版操作失败",
                (Err(_), _) => "发行版查询失败",
                (Ok(_), _) => "发行版状态已刷新",
            };
            if !automatic || result.is_err() {
                if let Err(error) = logging::append(&log, status) {
                    platform::append_log(&log.join("logs"), &error);
                }
            }
            let fallback = if result.as_ref().is_err_and(|e| e.contains("/E_ACCESSDENIED")) {
                wsl_core::registered_only().ok().filter(|rows| !rows.is_empty())
            } else {
                None
            };
            if fallback.is_some() {
                if let Err(error) = &result {
                    let _ = logging::append_level(&log, logging::Level::Warn, error);
                }
            }
            let _ = slint::invoke_from_event_loop(move || {
                let Some(window) = reply.upgrade() else { return };
                ui_bind::apply_refresh_result(&window, &rows, result, action_error, fallback);
                if is_shutdown {
                    window.set_panel_port("".into());
                }
                window.invoke_queue_wakeup();
            });
        });
    });

    let weak = ui.as_weak();
    let query_rows = Arc::clone(&current);
    ui.on_query_changed(move |_| {
        if let Some(window) = weak.upgrade() {
            ui_bind::show_rows(&window, &query_rows.lock().unwrap());
        }
    });

    let log_view_ui = ui.as_weak();
    let log_view_data = data.clone();
    ui.on_read_log_page(move |older| {
        let Some(window) = log_view_ui.upgrade() else { return };
        if window.get_log_view_busy() {
            return;
        }
        let (filename, end) = if older {
            if !window.get_log_view_has_older() {
                return;
            }
            let Ok(offset) = window.get_log_view_offset().parse::<u64>() else { return };
            (window.get_log_view_title().to_string(), Some(offset))
        } else {
            (String::new(), None)
        };
        window.set_log_view_busy(true);
        let reply = log_view_ui.clone();
        let data = log_view_data.clone();
        std::thread::spawn(move || {
            let result = logging::read_page(&data, &filename, end);
            let _ = slint::invoke_from_event_loop(move || {
                let Some(window) = reply.upgrade() else { return };
                match result {
                    Ok(Some(page)) => {
                        window.set_log_view_title(page.filename.into());
                        window.set_log_empty_text(Localized::default());
                        window.set_log_view_text(page.text.into());
                        window.set_log_view_offset(page.offset.to_string().into());
                        window.set_log_view_has_older(page.has_older);
                    }
                    Ok(None) if older => window.set_log_view_has_older(false),
                    Ok(None) => {
                        window.set_log_view_title("".into());
                        window.set_log_view_text("".into());
                        window.set_log_empty_text(Feedback::key("logs.empty", &[]).into());
                        window.set_log_view_has_older(false);
                    }
                    Err(error) => window.set_log_notice_text(Feedback::raw(&error).into()),
                }
                window.set_log_view_busy(false);
            });
        });
    });

    let diagnostic_ui = ui.as_weak();
    ui.on_check_wsl_environment(move || {
        let Some(window) = diagnostic_ui.upgrade() else { return };
        if window.get_wsl_diagnostic_busy() {
            return;
        }
        window.set_wsl_diagnostic_busy(true);
        let reply = diagnostic_ui.clone();
        std::thread::spawn(move || {
            let report = wsl_core::environment_report();
            let _ = slint::invoke_from_event_loop(move || {
                let Some(window) = reply.upgrade() else { return };
                let diagnostic = Feedback::new(|lang| {
                    report
                        .iter()
                        .map(|(flag, output)| {
                            let output = output
                                .as_ref()
                                .map_or_else(|error| i18n::render_notice(lang, error), |text| text.trim().to_owned());
                            format!("wsl {flag}\n{output}")
                        })
                        .collect::<Vec<_>>()
                        .join("\n\n")
                });
                window.set_wsl_diagnostic_text(diagnostic.into());
                window.set_wsl_diagnostic_busy(false);
            });
        });
    });

    let refresh = Rc::clone(&run);
    ui.on_refresh(move || refresh(None, false));
    let terminal = Rc::clone(&run);
    ui.on_terminal(move |name| terminal(Some((name.to_string(), Action::OpenTerminal)), false));
    let files_rows = Arc::clone(&current);
    let files_ui = ui.as_weak();
    ui.on_open_files_at(move |name, path| {
        let Some(window) = files_ui.upgrade() else { return };
        if !ui_bind::can_run_light(&window, &name) {
            return;
        }
        window.set_light_busy(true);
        window.set_busy(true);
        window.set_home_error(false);
        window.set_home_notice_text(Feedback::key("manage.working", &[]).into());
        let reply = window.as_weak();
        let stopped = ui_bind::was_stopped(&files_rows.lock().unwrap(), &name);
        let (name, path) = (name.to_string(), path.to_string());
        std::thread::spawn(move || {
            let result = wsl_core::open_files_at(&name, &path);
            let _ = slint::invoke_from_event_loop(move || {
                let Some(window) = reply.upgrade() else { return };
                let refresh = stopped && result.is_ok();
                window.set_home_error(result.is_err());
                window.set_home_notice_text(
                    result.err().map(|error| Feedback::raw(&error)).unwrap_or_default().into(),
                );
                ui_bind::finish_light(&window, refresh);
            });
        });
    });
    let stop = Rc::clone(&run);
    ui.on_stop(move |name| stop(Some((name.to_string(), Action::Stop)), false));
    let start = Rc::clone(&run);
    ui.on_start(move |name| start(Some((name.to_string(), Action::Start)), false));
    let shutdown = Rc::clone(&run);
    ui.on_shutdown(move || shutdown(Some((String::new(), Action::Shutdown)), false));
    let restart = Rc::clone(&run);
    ui.on_restart(move |name| restart(Some((name.to_string(), Action::Restart)), false));

    let manage_ui = ui.as_weak();
    #[cfg(windows)]
    {
        let dialog_ui = ui.as_weak();
        ui.on_pick_path(move |kind, value| {
            let Some(window) = dialog_ui.upgrade() else { return };
            if (window.get_busy() && !window.get_management_active()) || window.get_path_dialog_open() {
                return;
            }
            window.set_path_dialog_open(true);
            let reply = dialog_ui.clone();
            std::thread::spawn(move || {
                let result = platform::pick_path(kind, Path::new(value.as_str()));
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(window) = reply.upgrade() else { return };
                    window.set_path_dialog_open(false);
                    if let Some(path) = result {
                        match kind {
                            0 | 1 => window.set_archive_path(path.into()),
                            2 => window.set_move_path(path.into()),
                            3 => window.set_restore_path(path.into()),
                            4 => window.set_log_folder(path.into()),
                            5 => window.set_install_location(path.into()),
                            6 => window.set_vscode_path(path.into()),
                            _ => {}
                        }
                    }
                });
            });
        });
    }

    let post_manage = Rc::clone(&run);
    let management_data = data.clone();
    let journal_data = data.clone();
    let review_data = data.clone();
    let review_ui = ui.as_weak();
    ui.on_inspect_task(move |id| {
        let Some(window) = review_ui.upgrade() else { return };
        if window.get_task_check_running() {
            return;
        }
        window.set_task_check_running(true);
        window.set_task_check_result_text(Feedback::raw("正在核对任务结果…").into());
        let data = review_data.clone();
        let reply = review_ui.clone();
        std::thread::spawn(move || {
            let evidence = journal::inspect_pending(&data, id.as_str()).unwrap_or_else(|error| error);
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(window) = reply.upgrade() {
                    window.set_task_check_running(false);
                    window.set_task_check_result_text(evidence.into());
                }
            });
        });
    });

    let journal_ui = ui.as_weak();
    {
        let folder = journal_data.clone();
        let reply = journal_ui.clone();
        std::thread::spawn(move || ui_bind::update_task_view(&folder, reply));
    }
    ui.on_refresh_tasks(move || {
        let reply = journal_ui.clone();
        let data = journal_data.clone();
        std::thread::spawn(move || ui_bind::update_task_view(&data, reply));
    });

    let task_cancelled = Arc::new(AtomicBool::new(false));
    let cancel_flag = Arc::clone(&task_cancelled);
    let cancel_ui = ui.as_weak();
    ui.on_cancel_management(move || {
        let Some(window) = cancel_ui.upgrade() else { return };
        if window.get_management_can_cancel() {
            cancel_flag.store(true, Ordering::Release);
            window.set_management_can_cancel(false);
            window.set_management_message_text(Feedback::key("cancel.cleaning", &[]).into());
        }
    });

    let pending = Rc::new(RefCell::new(queue::Queue::open(&data).and_then(|mut queue| {
        queue.discard_dispatched(&journal::recorded(&data)?)?;
        Ok(queue)
    })));
    match &*pending.borrow() {
        Ok(queue) => ui_bind::update_queue_view(&ui, queue),
        Err(error) => {
            ui.set_queue_paused(true);
            ui.set_queue_notice_text(Feedback::raw(error).into());
        }
    }
    *language_queue.borrow_mut() = Some(Rc::clone(&pending));

    type QueueStep = Rc<dyn Fn()>;
    let in_flight = Rc::new(RefCell::new(None::<String>));
    let next_queue: Rc<RefCell<Option<QueueStep>>> = Rc::new(RefCell::new(None));
    let start_management = Rc::new(move |request: ManagementRequest, dispatch_id: Option<String>| {
        let ManagementRequest { op, name, first, second, third } = request;
        let Some(window) = manage_ui.upgrade() else { return };
        if window.get_busy() {
            let notice = if dispatch_id.is_some() || window.get_management_active() {
                "已有任务在执行，这项操作已进入等待队列。"
            } else {
                "已有任务在执行，请等当前任务结束再操作。"
            };
            window.set_queue_notice_text(Feedback::raw(notice).into());
            return;
        }
        window.set_busy(true);
        window.set_management_active(true);
        window.set_active_kind(op.to_kind());
        window.set_active_source(
            if matches!(op, TaskOp::CreateHermesEnv | TaskOp::InstallHermes) {
                wsl_core::hermes::DISTRO.into()
            } else {
                name.clone()
            },
        );
        window.set_active_target(
            if matches!(op, TaskOp::CloneDistro | TaskOp::MigrateWsl1) {
                first.clone()
            } else {
                "".into()
            },
        );
        window.set_management_progress(-1.0);
        task_cancelled.store(false, Ordering::Release);
        window.set_management_message_text(Feedback::key("manage.working", &[]).into());
        let reply = manage_ui.clone();
        let cancelled = Arc::clone(&task_cancelled);
        let folder = management_data.clone();
        let is_install = op == TaskOp::InstallOnline;
        let is_hermes_install = op == TaskOp::InstallHermes;
        if is_hermes_install {
            window.set_hermes_message_text(Feedback::key("hermes.installing", &[]).into());
        }
        if is_install {
            window.set_catalog_message_text(
                Feedback::key("catalog.installing", &[("name", &name)]).into(),
            );
        }
        std::thread::spawn(move || {
            let tracked = op.description_in(0, name.as_str(), first.as_str(), second.as_str());
            let started = tracked
                .map(|(title, subject)| {
                    journal::Journal::begin_dispatch(
                        &folder,
                        &title,
                        &subject,
                        op.context(name.as_str(), first.as_str(), second.as_str()),
                        dispatch_id.as_deref(),
                    )
                })
                .transpose();
            let (record, problem) = match started {
                Ok(record) => (record, None),
                Err(error) => (None, Some(error)),
            };
            let record = RefCell::new(record);
            let dispatched = problem.is_none();
            let journal_error = RefCell::new(None);
            let report = |event: TaskProgress| {
                if let Some(record) = record.borrow_mut().as_mut() {
                    if let Err(error) = record.step(event.stage) {
                        *journal_error.borrow_mut() = Some(error);
                    }
                }
                let reply = reply.clone();
                let cancelled = Arc::clone(&cancelled);
                let _ = slint::invoke_from_event_loop(move || {
                    if cancelled.load(Ordering::Acquire) {
                        return;
                    }
                    let Some(window) = reply.upgrade() else { return };
                    let fraction = event
                        .total
                        .filter(|&total| total > 0)
                        .map_or(-1.0, |total| (event.done as f32 / total as f32).min(1.0));
                    let speed = event
                        .bytes_per_second
                        .filter(|&speed| speed > 0)
                        .map_or(String::new(), |speed| format!(" · {}/s", human_bytes(speed)));
                    let message = Feedback::new(|lang| {
                        let stage = i18n::render_notice(lang, event.stage);
                        if fraction >= 0.0 {
                            format!("{stage} · {:.0}%{speed}", fraction * 100.0)
                        } else if event.done > 0 {
                            i18n::render(
                                lang,
                                "task.processed",
                                &[("stage", &stage), ("amount", &human_bytes(event.done)), ("speed", &speed)],
                            )
                        } else {
                            stage
                        }
                    });
                    window.set_management_progress(fraction);
                    window.set_management_can_cancel(event.can_cancel);
                    window.set_management_message_text(message.into());
                });
            };
            let scratch = |path: &Path, handed_off| {
                record
                    .borrow_mut()
                    .as_mut()
                    .ok_or("临时文件需要关联到任务记录。")?
                    .scratch(path, handed_off)
            };
            let task = TaskReporter { cancelled: &cancelled, report: &report, scratch: &scratch };
            let result = match problem {
                Some(error) => Err(error),
                None => run_management(
                    op,
                    name.as_str(),
                    first.as_str(),
                    second.as_str(),
                    third.as_str(),
                    &task,
                    &folder,
                ),
            };
            if let Some(mut record) = record.into_inner() {
                let message = match &result {
                    Ok(value) | Err(value) => value,
                };
                if let Err(error) = record.finish(task_status(&result), message) {
                    *journal_error.borrow_mut() = Some(error);
                }
                drop(record);
                ui_bind::update_task_view(&folder, reply.clone());
            }
            let refresh_after_install = is_install && dispatch_id.is_none() && result.is_ok();
            let cancelled_by_user = result
                .as_ref()
                .is_err_and(|e| e.starts_with("任务已取消") || e.starts_with("已请求停止"));
            let succeeded = result.is_ok() && journal_error.borrow().is_none();
            let journal_error = journal_error.into_inner();
            let _ = slint::invoke_from_event_loop(move || {
                let Some(window) = reply.upgrade() else { return };
                window.set_busy(window.get_light_busy());
                window.set_management_active(false);
                window.set_active_kind(TaskKind::None);
                window.set_active_source("".into());
                window.set_active_target("".into());
                window.set_management_can_cancel(false);
                window.set_management_progress(-1.0);
                let source = match &result {
                    Ok(text) | Err(text) => text,
                };
                let message = if result.is_err() && !cancelled_by_user {
                    Feedback::error("manage.failed", source)
                } else {
                    Feedback::raw(source)
                };
                if let Some(id) = dispatch_id {
                    window.invoke_queue_dispatched(id.into(), dispatched, succeeded, cancelled_by_user);
                }
                if is_install {
                    window.set_catalog_message_text(message.clone().into());
                    if refresh_after_install {
                        window.invoke_refresh();
                    }
                }
                if is_hermes_install {
                    window.set_hermes_message_text(message.clone().into());
                }
                let mut summary = message;
                if let Some(error) = journal_error {
                    for (lang, text) in summary.0.iter_mut().enumerate() {
                        text.push('\n');
                        text.push_str(&i18n::render_notice(lang as u8, &error));
                    }
                }
                window.set_management_message_text(summary.into());
                if !window.get_busy() {
                    window.invoke_queue_wakeup();
                }
            });
        });
    });

    let light_rows = Arc::clone(&current);
    let light_data = data.clone();
    let submit_pending = Rc::clone(&pending);
    let start_now = Rc::clone(&start_management);
    let submit_ui = ui.as_weak();
    let submit_next = Rc::clone(&next_queue);
    let submit: Rc<dyn Fn(ManagementRequest)> = Rc::new(move |request: ManagementRequest| {
        let Some(window) = submit_ui.upgrade() else { return };
        if request.description().is_none() && request.op.is_light() {
            let target = if request.op == TaskOp::OpenHermesTerm {
                wsl_core::hermes::DISTRO
            } else {
                request.name.as_str()
            };
            if !ui_bind::can_run_light(&window, target) {
                window.set_light_notice_text(Feedback::raw("已有任务正在运行，请完成后重试。").into());
                return;
            }
            window.set_light_busy(true);
            window.set_busy(true);
            window.set_light_notice_text(Feedback::key("manage.working", &[]).into());
            let home = window.get_page() == 0
                && matches!(request.op, TaskOp::OpenEditor | TaskOp::OpenEditorAt);
            let may_start =
                matches!(request.op, TaskOp::OpenHermesTerm | TaskOp::OpenEditor | TaskOp::OpenEditorAt)
                    && ui_bind::was_stopped(&light_rows.lock().unwrap(), target);
            if home {
                window.set_failed(false);
                window.set_home_error(false);
                window.set_home_notice_text(Feedback::key("manage.working", &[]).into());
            }
            let reply = window.as_weak();
            let folder = light_data.clone();
            std::thread::spawn(move || {
                let ManagementRequest { op, name, first, second, third } = request;
                let cancel = AtomicBool::new(false);
                let task = TaskReporter { cancelled: &cancel, report: &|_| {}, scratch: &|_, _| Ok(()) };
                let result = run_management(op, &name, &first, &second, &third, &task, &folder);
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(window) = reply.upgrade() else { return };
                    let failed = result.is_err();
                    if op == TaskOp::ReadResources {
                        if let Ok(text) = &result {
                            window.set_cpu_value(resource_input(text, "processors").into());
                            window.set_mem_value(resource_input(text, "memory").into());
                            window.set_swap_value(resource_input(text, "swap").into());
                        }
                    }
                    let source = result.unwrap_or_else(|e| e);
                    let message = Feedback::raw(&source);
                    if op == TaskOp::OpenHermesTerm {
                        window.set_hermes_message_text(message.clone().into());
                    }
                    if home {
                        window.set_home_error(failed);
                        window.set_home_notice_text(message.clone().into());
                    }
                    window.set_light_notice_text(message.into());
                    ui_bind::finish_light(&window, !failed && may_start);
                });
            });
            return;
        }
        if request.description().is_none() {
            if window.get_busy() {
                window.set_management_message_text(Feedback::raw("已有任务正在运行，请完成后重试。").into());
            } else {
                start_now(request, None);
            }
            return;
        }
        let mut state = submit_pending.borrow_mut();
        let notice = match state.as_mut() {
            Err(error) => Feedback::raw(error),
            Ok(queue) => {
                if request.references(&window.get_unregistering()) {
                    window.set_queue_notice_text(Feedback::raw("已有任务正在运行，请完成后重试。").into());
                    return;
                }
                let result = queue.enqueue(request);
                ui_bind::update_queue_view(&window, queue);
                match result {
                    Ok(()) if queue.paused => Feedback::raw("已保存。到「任务中心」继续队列。"),
                    Ok(()) => {
                        Feedback::key("queue.added", &[("count", &queue.entries.len().to_string())])
                    }
                    Err(error) => Feedback::raw(&error),
                }
            }
        };
        drop(state);
        window.set_queue_notice_text(notice.into());
        if let Some(next) = submit_next.borrow().as_ref() {
            next();
        }
    });

    ui_bind::wire_editor_callbacks(&ui, &app_prefs, &preferences, &detected_editors, &submit);

    let manage_submit = Rc::clone(&submit);
    ui.on_manage(move |kind, name, first, second, third| {
        if let Some(op) = TaskOp::from_kind(kind) {
            manage_submit(ManagementRequest { op, name, first, second, third });
        }
    });
    let install_submit = Rc::clone(&submit);
    ui.on_install_at(move |name, location| {
        install_submit(ManagementRequest {
            op: TaskOp::InstallOnline,
            name,
            first: location,
            second: "".into(),
            third: "".into(),
        });
    });

    let hermes_ui = ui.as_weak();
    let hermes_rows = Arc::clone(&current);
    let monitored_panel = Arc::clone(&dashboard_session);
    ui.on_hermes_action(move |action| {
        let Some(window) = hermes_ui.upgrade() else { return };
        // Stopping the local HTTP dashboard process does not touch WSL and must
        // work even during background refresh or disk resize operations.
        if action == 2 {
            if window.get_hermes_busy() {
                return;
            }
        } else if window.get_hermes_busy() || !ui_bind::can_run_light(&window, wsl_core::hermes::DISTRO) {
            return;
        }
        let stopped = ui_bind::was_stopped(&hermes_rows.lock().unwrap(), wsl_core::hermes::DISTRO);
        window.set_hermes_busy(true);
        window.set_hermes_message_text(
            match action {
                0 => Feedback::key("hermes.checking", &[]),
                2 => Feedback::key("hermes.stopping_panel", &[]),
                _ => Feedback::key("hermes.starting_panel", &[]),
            }
            .into(),
        );
        let reply = hermes_ui.clone();
        let session = Arc::clone(&dashboard_session);
        std::thread::spawn(move || {
            let result = if action == 0 {
                wsl_core::hermes::status().map(|version| match version {
                    Some(version) => format!("已安装 · {version}"),
                    None => "专用实例已就绪，可以安装 Hermes。".into(),
                })
            } else if action == 2 {
                hermes_dashboard::stop(&session)
            } else {
                hermes_dashboard::open(&session)
            };
            let port = hermes_dashboard::active_port(&session);
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(window) = reply.upgrade() {
                    window.set_hermes_busy(false);
                    window.set_panel_port(port.into());
                    if stopped && action != 2 && result.is_ok() {
                        window.set_refresh_pending(true);
                    }
                    window.invoke_queue_wakeup();
                    let source = result.unwrap_or_else(|error| error);
                    window.set_hermes_message_text(Feedback::raw(&source).into());
                }
            });
        });
    });

    let completing = Rc::clone(&in_flight);
    let completion_state = Rc::clone(&pending);
    let completion_ui = ui.as_weak();
    let completion_run = Rc::clone(&run);
    ui.on_queue_dispatched(move |id, recorded, succeeded, cancelled| {
        let Some(window) = completion_ui.upgrade() else { return };
        completing.borrow_mut().take();
        window.set_queue_running(false);
        let mut state = completion_state.borrow_mut();
        let Ok(queue) = state.as_mut() else { return };
        if recorded {
            match queue.remove_id(id.as_str()) {
                Ok(()) if succeeded => window.set_queue_notice_text(Localized::default()),
                Ok(()) => {
                    queue.paused = true;
                    window.set_queue_notice_text(
                        Feedback::key(
                            if cancelled { "queue.cancelled" } else { "queue.job_failed" },
                            &[],
                        )
                        .into(),
                    );
                }
                Err(error) => {
                    queue.paused = true;
                    window.set_queue_notice_text(Feedback::raw(&error).into());
                }
            }
        } else {
            queue.paused = true;
            window.set_queue_notice_text(Feedback::key("queue.cannot_start", &[]).into());
        }
        ui_bind::update_queue_view(&window, queue);
        drop(state);
        if recorded && window.get_light_busy() {
            window.set_refresh_pending(true);
        } else if recorded {
            window.set_refresh_pending(false);
            completion_run(None, true);
        }
    });

    let resume_state = Rc::clone(&pending);
    let resume_data = data.clone();
    let resume_ui = ui.as_weak();
    let resume_next = Rc::clone(&next_queue);
    ui.on_resume_queue(move || {
        let Some(window) = resume_ui.upgrade() else { return };
        let mut state = resume_state.borrow_mut();
        if state.is_err() {
            *state = queue::Queue::open(&resume_data);
        }
        let queue = match state.as_mut() {
            Ok(queue) => queue,
            Err(error) => {
                window.set_queue_notice_text(Feedback::raw(error).into());
                return;
            }
        };
        match journal::recorded(&resume_data).and_then(|rows| queue.discard_dispatched(&rows)) {
            Ok(()) => {
                queue.paused = false;
                window.set_queue_notice_text(Localized::default());
            }
            Err(error) => window.set_queue_notice_text(Feedback::raw(&error).into()),
        }
        ui_bind::update_queue_view(&window, queue);
        drop(state);
        if let Some(next) = resume_next.borrow().as_ref() {
            next();
        }
    });

    let remove_state = Rc::clone(&pending);
    let removing = Rc::clone(&in_flight);
    let remove_ui = ui.as_weak();
    ui.on_remove_queued(move |index| {
        let Some(window) = remove_ui.upgrade() else { return };
        let mut state = remove_state.borrow_mut();
        let Ok(queue) = state.as_mut() else { return };
        let offset = usize::from(removing.borrow().is_some());
        let Some(entry) = usize::try_from(index)
            .ok()
            .and_then(|index| queue.entries.get(index + offset))
        else {
            return;
        };
        let id = entry.id.clone();
        let notice = match queue.remove_id(&id) {
            Ok(()) => "已移除等待任务。".into(),
            Err(error) => error,
        };
        window.set_queue_notice_text(Feedback::raw(&notice).into());
        ui_bind::update_queue_view(&window, queue);
    });

    let scheduler_ui = ui.as_weak();
    let schedule_queue: Rc<dyn Fn()> = {
        let in_flight = Rc::clone(&in_flight);
        let pending = Rc::clone(&pending);
        let start_management = Rc::clone(&start_management);
        let ui = scheduler_ui.clone();
        Rc::new(move || {
            let Some(window) = ui.upgrade() else { return };
            if window.get_busy() || window.get_hermes_busy() || in_flight.borrow().is_some() {
                return;
            }
            let state = pending.borrow();
            let Ok(queue) = state.as_ref() else { return };
            if queue.paused {
                return;
            }
            if let Some(entry) = queue.entries.front() {
                if entry.request.op == TaskOp::InstallOnline && window.get_catalog_busy() {
                    return;
                }
                let entry = entry.clone();
                *in_flight.borrow_mut() = Some(entry.id.clone());
                window.set_queue_running(true);
                ui_bind::update_queue_view(&window, queue);
                start_management(entry.request, Some(entry.id));
            }
        })
    };
    *next_queue.borrow_mut() = Some(Rc::clone(&schedule_queue));
    let queue_wakeup = Rc::clone(&schedule_queue);
    let wake_ui = ui.as_weak();
    let pending_run = Rc::clone(&run);
    ui.on_queue_wakeup(move || {
        let Some(window) = wake_ui.upgrade() else { return };
        if !window.get_busy() && window.get_refresh_pending() {
            window.set_refresh_pending(false);
            pending_run(None, true);
        } else {
            queue_wakeup();
        }
    });
    schedule_queue();

    let refresh_ui = ui.as_weak();
    ui.on_return_to_instances(move || {
        if let Some(window) = refresh_ui.upgrade() {
            window.set_page(0);
        }
        post_manage(None, false);
    });

    let catalog_ui = ui.as_weak();
    ui.on_load_catalog(move || {
        let Some(window) = catalog_ui.upgrade() else { return };
        if window.get_catalog_busy() {
            return;
        }
        window.set_catalog_busy(true);
        window.set_catalog_message_text(Feedback::key("catalog.reading", &[]).into());
        let reply = catalog_ui.clone();
        std::thread::spawn(move || {
            let result = wsl_core::online_distributions();
            let _ = slint::invoke_from_event_loop(move || {
                let Some(window) = reply.upgrade() else { return };
                window.set_catalog_busy(false);
                match result {
                    Ok(items) => {
                        let count = items.len().to_string();
                        window.set_catalog_message_text(
                            Feedback::key("catalog.count", &[("count", &count)]).into(),
                        );
                        ui_bind::set_catalog(&window, items);
                    }
                    Err(error) => {
                        window.set_catalog_message_text(Feedback::error("catalog.failed", &error).into())
                    }
                }
                window.invoke_queue_wakeup();
            });
        });
    });

    const ATTENDED_INTERVAL: Duration = Duration::from_secs(30);
    const IDLE_INTERVAL: Duration = Duration::from_secs(300);
    let automatic_refresh = slint::Timer::default();
    let automatic_ui = ui.as_weak();
    let automatic_run = Rc::clone(&run);
    let last_automatic = Rc::new(RefCell::new(std::time::Instant::now()));
    let was_attended = Rc::new(std::cell::Cell::new(true));
    automatic_refresh.start(slint::TimerMode::Repeated, Duration::from_secs(5), move || {
        let Some(window) = automatic_ui.upgrade() else { return };
        if !window.get_hermes_busy()
            && !window.get_panel_port().is_empty()
            && hermes_dashboard::active_port(&monitored_panel).is_empty()
        {
            window.set_panel_port("".into());
            window.set_hermes_message_text(Feedback::raw("配置面板已停止。").into());
        }
        let attended = platform::window_is_attended(&window);
        if attended && !was_attended.get() {
            *last_automatic.borrow_mut() = std::time::Instant::now()
                .checked_sub(ATTENDED_INTERVAL)
                .unwrap_or_else(std::time::Instant::now);
        }
        was_attended.set(attended);
        let interval = if attended { ATTENDED_INTERVAL } else { IDLE_INTERVAL };
        if last_automatic.borrow().elapsed() < interval {
            return;
        }
        if window.get_failed() || !window.get_pending_stop().is_empty() {
            return;
        }
        *last_automatic.borrow_mut() = std::time::Instant::now();
        automatic_run(None, true);
    });

    let set_theme_ui = ui.as_weak();
    let set_theme_prefs_state = Rc::clone(&app_prefs);
    let set_theme_prefs_path = preferences.clone();
    ui.on_set_theme(move |mode| {
        let Some(window) = set_theme_ui.upgrade() else { return };
        let mode = mode.to_string();
        let dark = match mode.as_str() {
            "dark" => true,
            "light" => false,
            _ => platform::windows_prefers_dark().unwrap_or_else(|| window.get_dark()),
        };
        let normalised = if matches!(mode.as_str(), "dark" | "light") { mode.as_str() } else { "system" };
        window.set_dark(dark);
        window.set_theme_mode(normalised.into());
        platform::apply_dark_titlebar(&window, dark);
        let mut guard = set_theme_prefs_state.borrow_mut();
        guard.theme = normalised.to_owned();
        if let Err(error) = guard.save(&set_theme_prefs_path) {
            window.set_failed(true);
            window.set_message_text(
                Feedback::key("theme.save_failed", &[("error", &error.to_string())]).into(),
            );
        }
    });

    let read_adv_ui = ui.as_weak();
    ui.on_read_wsl2_advanced(move || {
        let Some(window) = read_adv_ui.upgrade() else { return };
        if !ui_bind::can_run_light(&window, "") {
            window.set_light_notice_text(Feedback::raw("已有任务正在运行，请完成后重试。").into());
            return;
        }
        window.set_light_busy(true);
        window.set_busy(true);
        window.set_light_notice_text(Feedback::key("manage.working", &[]).into());
        let reply = read_adv_ui.clone();
        std::thread::spawn(move || {
            let parsed = wsl_core::read_wsl2_config();
            let _ = slint::invoke_from_event_loop(move || {
                let Some(window) = reply.upgrade() else { return };
                match parsed {
                    Ok(cfg) => {
                        let (net, dns, fw, reclaim, sparse) = wsl2_config_indices(&cfg);
                        window.set_wsl2_networking_index(net);
                        window.set_wsl2_dns_index(dns);
                        window.set_wsl2_firewall_index(fw);
                        window.set_wsl2_reclaim_index(reclaim);
                        window.set_wsl2_sparse_index(sparse);
                        let summary = wsl_core::format_wsl2_advanced(&cfg);
                        window.set_light_notice_text(Feedback::raw(&summary).into());
                    }
                    Err(error) => window.set_light_notice_text(Feedback::raw(&error).into()),
                }
                ui_bind::finish_light(&window, false);
            });
        });
    });

    let save_adv_ui = ui.as_weak();
    ui.on_save_wsl2_advanced(move |net, dns, fw, reclaim, sparse| {
        let Some(window) = save_adv_ui.upgrade() else { return };
        if !ui_bind::can_run_light(&window, "") {
            window.set_light_notice_text(Feedback::raw("已有任务正在运行，请完成后重试。").into());
            return;
        }
        window.set_light_busy(true);
        window.set_busy(true);
        window.set_light_notice_text(Feedback::key("manage.working", &[]).into());
        let reply = save_adv_ui.clone();
        std::thread::spawn(move || {
            let [networking_mode, dns_tunneling, firewall, auto_memory_reclaim, sparse_vhd] =
                wsl2_advanced_from_indices(net, dns, fw, reclaim, sparse);
            let cancel = AtomicBool::new(false);
            let task = TaskReporter { cancelled: &cancel, report: &|_| {}, scratch: &|_, _| Ok(()) };
            let result = wsl_core::manage(
                Management::Wsl2Advanced {
                    networking_mode,
                    dns_tunneling,
                    firewall,
                    auto_memory_reclaim,
                    sparse_vhd,
                },
                &task,
            );
            let _ = slint::invoke_from_event_loop(move || {
                let Some(window) = reply.upgrade() else { return };
                let text = result.unwrap_or_else(|error| error);
                window.set_light_notice_text(Feedback::raw(&text).into());
                ui_bind::finish_light(&window, false);
            });
        });
    });

    let mcp_exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("WSL-Desktop.exe"));
    let refresh_mcp = {
        let mcp_exe = mcp_exe.clone();
        move |window: &Dashboard| {
            let config = ui_bind::mcp_client_config(&mcp_exe, window.get_mcp_distro().trim());
            window.set_mcp_config(config.into());
        }
    };
    refresh_mcp(&ui);
    let mcp_distro_ui = ui.as_weak();
    let refresh_on_change = refresh_mcp.clone();
    ui.on_copy_mcp_config(move |text| {
        let Some(window) = mcp_distro_ui.upgrade() else { return };
        match platform::copy_to_clipboard(text.as_str()) {
            Ok(()) => window.set_mcp_notice_text(Feedback::key("mcp.copied", &[]).into()),
            Err(error) => {
                window.set_mcp_notice_text(Feedback::key("mcp.copy_failed", &[("error", &error)]).into())
            }
        }
    });
    let distro_changed_ui = ui.as_weak();
    ui.on_mcp_distro_changed(move |_| {
        if let Some(window) = distro_changed_ui.upgrade() {
            refresh_on_change(&window);
        }
    });

    let log_ui = ui.as_weak();
    ui.on_open_logs(move || {
        let Some(window) = log_ui.upgrade() else { return };
        let log_dir = PathBuf::from(window.get_log_path().as_str());
        let result = fs::create_dir_all(&log_dir).and_then(|_| {
            let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
            std::process::Command::new(PathBuf::from(root).join("explorer.exe"))
                .arg(&log_dir)
                .spawn()
        });
        if let Err(error) = result {
            window.set_log_notice_text(
                Feedback::key("logs.open_failed", &[("error", &error.to_string())]).into(),
            );
        }
    });

    let save_logs_ui = ui.as_weak();
    let save_logs_data = data.clone();
    ui.on_save_logs(move |folder, retention, interval, max_mib, level, copy_history| {
        let Some(window) = save_logs_ui.upgrade() else { return };
        if window.get_log_busy() {
            return;
        }
        window.set_log_busy(true);
        let data = save_logs_data.clone();
        let reply = save_logs_ui.clone();
        std::thread::spawn(move || {
            let result = logging::save(
                &data,
                folder.as_str(),
                retention.as_str(),
                interval.as_str(),
                max_mib.as_str(),
                level.as_str(),
                copy_history,
            );
            let _ = slint::invoke_from_event_loop(move || {
                let Some(window) = reply.upgrade() else { return };
                window.set_log_busy(false);
                match result {
                    Ok((settings, history)) => {
                        ui_bind::apply_log_settings(&window, &settings, true);
                        window.set_copy_log_history(false);
                        let notice = match history {
                            Some(count) => Feedback::key(
                                "logs.history_copied",
                                &[
                                    ("copied", &count.copied.to_string()),
                                    ("skipped", &count.skipped.to_string()),
                                    ("failed", &count.failed.to_string()),
                                ],
                            ),
                            None => Feedback::key("logs.saved", &[]),
                        };
                        window.set_log_notice_text(notice.into());
                    }
                    Err(error) => window.set_log_notice_text(Feedback::raw(&error).into()),
                }
            });
        });
    });

    let cleanup_ui = ui.as_weak();
    let cleanup_data = data.clone();
    ui.on_cleanup_logs(move || {
        let Some(window) = cleanup_ui.upgrade() else { return };
        if window.get_log_busy() {
            return;
        }
        window.set_log_busy(true);
        ui_bind::check_logs(cleanup_data.clone(), cleanup_ui.clone(), true);
    });
    let automatic_cleanup = slint::Timer::default();
    let timer_ui = ui.as_weak();
    let timer_data = data.clone();
    automatic_cleanup.start(slint::TimerMode::Repeated, Duration::from_secs(3600), move || {
        ui_bind::check_logs(timer_data.clone(), timer_ui.clone(), false);
    });
    ui_bind::check_logs(data.clone(), ui.as_weak(), false);

    let proxy_ui = ui.as_weak();
    ui.on_proxy_action(move |kind| {
        let Some(window) = proxy_ui.upgrade() else { return };
        if window.get_proxy_busy() {
            return;
        }
        let inputs = (kind == 0 || kind == 1).then(|| {
            proxy::Profile::from_inputs(
                window.get_proxy_mode(),
                window.get_proxy_address().as_str(),
                window.get_proxy_username().as_str(),
                window.get_proxy_password().as_str(),
                window.get_proxy_bypass().as_str(),
                window.get_proxy_test_url().as_str(),
            )
        });
        let profile = match inputs {
            Some(Ok(profile)) => Some(profile),
            Some(Err(error)) => {
                window.set_proxy_notice_text(Feedback::raw(&error).into());
                return;
            }
            None => None,
        };
        if let Some(profile) = &profile {
            if profile.mode == 2 {
                window.set_proxy_address(profile.address.clone().into());
                window.set_proxy_username(profile.username.clone().into());
                window.set_proxy_password(profile.password.clone().into());
                window.set_proxy_bypass(profile.bypass.clone().into());
            }
            window.set_proxy_test_url(profile.test_url.clone().into());
        }
        window.set_proxy_busy(true);
        window.set_proxy_notice_text(
            if kind == 1 { Feedback::key("proxy.checking", &[]) } else { Feedback::key("proxy.reading", &[]) }
                .into(),
        );
        let reply = proxy_ui.clone();
        let folder = data.clone();
        std::thread::spawn(move || {
            let result = if let Some(profile) = profile {
                if kind == 1 {
                    profile.probe().map(|text| Feedback::raw(&text))
                } else {
                    profile.save(&folder).map(|()| Feedback::key("proxy.saved", &[]))
                }
            } else {
                let value = match kind {
                    3 => Some(true),
                    4 => Some(false),
                    _ => None,
                };
                let cancelled = AtomicBool::new(false);
                let report = TaskReporter { cancelled: &cancelled, report: &|_| {}, scratch: &|_, _| Ok(()) };
                wsl_core::manage(Management::WslAutoProxy(value), &report).map(|text| Feedback::raw(&text))
            };
            let _ = slint::invoke_from_event_loop(move || {
                let Some(window) = reply.upgrade() else { return };
                window.set_proxy_busy(false);
                window.set_proxy_notice_text(result.unwrap_or_else(|error| Feedback::raw(&error)).into());
            });
        });
    });

    let probe_ui = ui.as_weak();
    let systems_state = Arc::new(Mutex::new(Vec::<(String, DistroSystem)>::new()));
    let probe_current = Arc::clone(&current);
    ui_bind::set_systems(&ui, &[]);
    ui.on_probe_system(move |name| {
        let Some(window) = probe_ui.upgrade() else { return };
        if !ui_bind::can_run_light(&window, &name) {
            return;
        }
        window.set_light_busy(true);
        let target = name.to_string();
        let state = Arc::clone(&systems_state);
        let reply = probe_ui.clone();
        let rows_for_probe = Arc::clone(&probe_current);
        let was_stopped = rows_for_probe
            .lock()
            .unwrap()
            .iter()
            .any(|row| row.name.eq_ignore_ascii_case(&target) && row.running == Some(false));
        window.set_busy(true);
        window.set_home_error(false);
        window.set_home_notice_text(
            if was_stopped {
                Feedback::key("probe.starting", &[("target", &target)])
            } else {
                Feedback::key("probe.reading", &[("target", &target)])
            }
            .into(),
        );
        std::thread::spawn(move || {
            let result = wsl_core::probe_system(&target);
            let _ = slint::invoke_from_event_loop(move || {
                let Some(window) = reply.upgrade() else { return };
                let refresh = was_stopped && result.is_ok();
                match result {
                    Ok(info) => {
                        let mut list = state.lock().unwrap();
                        if let Some(slot) = list.iter_mut().find(|(n, _)| n.eq_ignore_ascii_case(&target)) {
                            slot.1 = info.clone();
                        } else {
                            list.push((target.clone(), info.clone()));
                        }
                        ui_bind::set_systems(&window, &list);
                        drop(list);
                        window.set_home_notice_text(
                            Feedback::key(
                                "probe.recognized",
                                &[("target", &target), ("name", info.pretty_name.as_str())],
                            )
                            .into(),
                        );
                        ui_bind::show_rows(&window, &rows_for_probe.lock().unwrap());
                    }
                    Err(error) => {
                        window.set_home_error(true);
                        window.set_home_notice_text(Feedback::error("probe.failed", &error).into());
                    }
                }
                ui_bind::finish_light(&window, refresh);
            });
        });
    });

    let make_default_ui = ui.as_weak();
    ui.on_make_default(move |name| {
        let Some(window) = make_default_ui.upgrade() else { return };
        let target = name.to_string();
        ui_bind::run_advanced(
            &window,
            &name,
            true,
            move || {
                wsl_core::set_default(&target)?;
                Ok(Feedback::key("distro.made_default", &[("target", &target)]))
            },
            |_| {},
        );
    });

    let read_rows = Arc::clone(&current);
    let read_user_ui = ui.as_weak();
    ui.on_read_default_user(move |name| {
        let Some(window) = read_user_ui.upgrade() else { return };
        let target = name.to_string();
        let weak = read_user_ui.clone();
        let stopped = ui_bind::was_stopped(&read_rows.lock().unwrap(), &name);
        ui_bind::run_advanced(
            &window,
            &name,
            stopped,
            move || {
                let user = wsl_core::default_user(&target)?;
                if let Some(value) = user.clone() {
                    let expected = target.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(window) = weak.upgrade() {
                            if window.get_advanced_distro().eq_ignore_ascii_case(&expected) {
                                window.set_default_user_input(value.into());
                            }
                        }
                    });
                }
                Ok(match user {
                    Some(user) => Feedback::key("user.current", &[("target", &target), ("user", &user)]),
                    None => Feedback::key("user.unknown", &[("target", &target)]),
                })
            },
            |_| {},
        );
    });

    let save_rows = Arc::clone(&current);
    let save_user_ui = ui.as_weak();
    ui.on_save_default_user(move |name, user| {
        let Some(window) = save_user_ui.upgrade() else { return };
        let target = name.to_string();
        let user = user.to_string();
        let stopped = ui_bind::was_stopped(&save_rows.lock().unwrap(), &name);
        ui_bind::run_advanced(
            &window,
            &name,
            stopped,
            move || {
                wsl_core::set_default_user(&target, &user)?;
                Ok(Feedback::key("user.saved", &[("target", &target), ("user", user.trim())]))
            },
            |_| {},
        );
    });

    let unregister_ui = ui.as_weak();
    ui.on_unregister_distro(move |name, confirmation| {
        let Some(window) = unregister_ui.upgrade() else { return };
        let target = name.to_string();
        if !ui_bind::can_run_light(&window, &name) {
            return;
        }
        match pending.borrow().as_ref() {
            Ok(queue) if !queue.entries.iter().any(|entry| entry.request.references(&target)) => {}
            Ok(_) => {
                window.set_advanced_notice_text(
                    Feedback::raw("请先完成或移除涉及该发行版的队列任务。").into(),
                );
                return;
            }
            Err(error) => {
                window.set_advanced_notice_text(Feedback::raw(error).into());
                return;
            }
        }
        window.set_unregistering(name.clone());
        let confirmation = confirmation.to_string();
        ui_bind::run_advanced(
            &window,
            &name,
            true,
            move || {
                wsl_core::unregister(&target, &confirmation)?;
                Ok(Feedback::key("distro.unregistered", &[("target", &target)]))
            },
            |window| {
                window.set_advanced_distro("".into());
            },
        );
    });

    run(None, false);
    ui.show()?;
    platform::apply_dark_titlebar(&ui, ui.get_dark());
    ui.run()
}

mod hermes_dashboard;
mod i18n;
mod journal;
mod logging;
mod mcp;
mod platform;
mod prefs;
mod proxy;
mod queue;
mod scratch;
mod task_op;
mod ui_bind;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dashboard_keeps_feedback_selection_and_stable_combos_across_languages() {
        use slint::platform::{software_renderer::MinimalSoftwareWindow, Platform, WindowAdapter};
        struct Headless;
        impl Platform for Headless {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
                Ok(MinimalSoftwareWindow::new(Default::default()))
            }
        }
        let _ = slint::platform::set_platform(Box::new(Headless));
        let ui = Dashboard::new().unwrap();
        ui.on_same_name(|left, right| left.eq_ignore_ascii_case(&right));

        // 1. Busy/available guard checks with strongly typed TaskKind.
        ui.set_busy(true);
        ui.set_management_active(true);
        ui.set_active_kind(TaskKind::Backup);
        ui.set_active_source("Ubuntu".into());
        ui.set_active_target("Copy".into());
        assert!(!ui_bind::can_run_light(&ui, "ubuntu"));
        assert!(!ui_bind::can_run_light(&ui, "COPY"));
        assert!(ui_bind::can_run_light(&ui, "Debian"));
        ui.set_light_busy(true);
        assert!(!ui_bind::can_run_light(&ui, "Debian"));
        ui.set_home_notice_text(Feedback::key("proxy.saved", &[]).into());
        ui_bind::finish_light(&ui, true);
        assert!(ui.get_busy() && ui.get_refresh_pending());
        assert!(!ui.get_light_busy());
        ui.set_active_kind(TaskKind::Resize);
        assert!(!ui_bind::can_run_light(&ui, "Debian"));

        // 2. StableComboBox indices & Feedback localization survive language switches.
        ui.set_wsl2_networking_index(3);
        ui.set_wsl2_reclaim_index(4);
        ui.set_proxy_mode(2);
        ui.set_page(3);
        ui_bind::apply_language(&ui, 1).unwrap();
        assert!(ui.get_home_notice().contains("saved"));
        assert_eq!(ui.get_wsl2_networking_index(), 3);
        assert_eq!(ui.get_wsl2_reclaim_index(), 4);
        assert_eq!(ui.get_proxy_mode(), 2);

        ui_bind::apply_language(&ui, 2).unwrap();
        assert!(ui.get_home_notice().contains("保存"));
        assert_eq!(ui.get_wsl2_networking_index(), 3);
        assert_eq!(ui.get_wsl2_reclaim_index(), 4);
        assert_eq!(ui.get_proxy_mode(), 2);

        ui_bind::apply_language(&ui, 0).unwrap();
        assert!(ui.get_home_notice().contains("已保存"));
        assert_eq!(ui.get_wsl2_networking_index(), 3);
        assert_eq!(ui.get_wsl2_reclaim_index(), 4);
        assert_eq!(ui.get_proxy_mode(), 2);
    }

    #[test]
    fn selection_survives_reordering_and_clears_on_removal() {
        let names = ["Ubuntu".into(), "Debian".into()];
        assert_eq!(ui_bind::selected_index(&names, ""), -1);
        assert_eq!(ui_bind::selected_index(&names, "Debian"), 1);
        assert_eq!(ui_bind::selected_index(&names[..1], "Debian"), -1);
        assert_eq!(ui_bind::selected_index(&names[1..], "Debian"), 0);
    }

    #[test]
    fn mcp_config_omits_lifecycle_without_a_distro() {
        let config = ui_bind::mcp_client_config(Path::new(r"C:\Tools\WSL-Desktop.exe"), "");
        let parsed: serde_json::Value = serde_json::from_str(&config).unwrap();
        let server = &parsed["mcpServers"]["wsl-desktop"];
        assert_eq!(server["args"].as_array().unwrap().len(), 1);
        assert_eq!(server["args"][0], "--mcp");
        assert_eq!(server["command"], r"C:\Tools\WSL-Desktop.exe");
    }

    #[test]
    fn mcp_config_adds_lifecycle_for_a_named_distro() {
        let config = ui_bind::mcp_client_config(Path::new(r"C:\Tools\WSL-Desktop.exe"), "  Ubuntu-24.04  ");
        let parsed: serde_json::Value = serde_json::from_str(&config).unwrap();
        let args = parsed["mcpServers"]["wsl-desktop"]["args"].as_array().unwrap();
        assert_eq!(args.len(), 3);
        assert_eq!(args[1], "--allow-lifecycle");
        assert_eq!(args[2], "Ubuntu-24.04");
    }
}
