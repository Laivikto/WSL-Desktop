#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use i18n::Feedback;
use slint::{ComponentHandle, Model, SharedString, VecModel};
use std::{
    cell::RefCell,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, SystemTime},
};
use wsl_core::{Action, Distribution, DistroSystem, Management, TaskProgress, TaskReporter};

slint::include_modules!();

fn main() -> Result<(), slint::PlatformError> {
    if std::env::args_os().nth(1).is_some_and(|arg| arg == "--mcp") {
        std::process::exit(match mcp::serve() {
            Ok(()) => 0,
            Err(error) => { eprintln!("WSL Desktop MCP: {error}"); 1 },
        });
    }
    if std::env::args_os().nth(1).is_some_and(|arg| arg == "--check-catalog") {
        let log_dir = data_dir().join("logs");
        match wsl_core::online_distributions() {
            Ok(rows) => append_log(&log_dir, &format!("在线目录验证通过，共 {} 个发行版", rows.len())),
            Err(error) => {
                append_log(&log_dir, &error.replace('\n', " "));
                std::process::exit(1);
            }
        }
        return Ok(());
    }
    if std::env::args_os().nth(1).is_some_and(|arg| arg == "--check-wsl") {
        let report = wsl_core::distributions();
        let log_dir = data_dir().join("logs");
        match report {
            Ok(rows) => {
                let known = rows.iter().filter(|row| row.running.is_some()).count();
                append_log(&log_dir, &format!("命令验证通过，共 {} 个发行版，其中 {known} 个已读取实时状态", rows.len()));
            }
            Err(error) => {
                append_log(&log_dir, &error.replace('\n', " "));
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
    let (data, temporary_data) = writable_data_dir();
    if temporary_data {
        ui.set_temporary_data_path(data.to_string_lossy().as_ref().into());
    }
    let log_dir = data.join("logs");
    let preferences = data.join("settings.toml");
    let current = Arc::new(Mutex::new(Vec::new()));
    let stored = fs::read_to_string(&preferences).unwrap_or_default();
    let language_file = data.join("language.txt");
    let language = fs::read_to_string(&language_file).unwrap_or_default();
    let index = match language.trim() { "en" => 1, "ja" => 2, _ => 0 };
    if apply_language(&ui, index).is_err() { let _ = apply_language(&ui, 0); }
    // The queue is opened further down; the language handler needs it to
    // re-render the queue view, so it is registered through this slot.
    type SharedQueue = Rc<RefCell<Result<queue::Queue, String>>>;
    let language_queue: Rc<RefCell<Option<SharedQueue>>> = Rc::new(RefCell::new(None));
    let language_ui = ui.as_weak();
    let language_data = data.clone();
    let language_queue_slot = Rc::clone(&language_queue);
    ui.on_set_language(move |index| {
        let Some(window) = language_ui.upgrade() else { return };
        let result = apply_language(&window, index)
            .and_then(|code| save_language(&language_file, code).map_err(|error| error.to_string()));
        window.set_language_error(result.err().unwrap_or_default().into());
        window.invoke_refresh_tasks();
        // Re-render the already-painted dynamic text: it was formatted in the
        // previous language and otherwise stays stale until something changes.
        if let Ok(settings) = logging::Settings::load(&language_data) {
            window.set_log_summary(settings.summary().into());
        }
        if let Some(pending) = language_queue_slot.borrow().as_ref() {
            if let Ok(queue) = pending.borrow().as_ref() {
                update_queue_view(&window, queue);
            }
        }
    });
    let theme_mode = stored.lines()
        .find_map(|line| line.trim().strip_prefix("theme = "))
        .map(|value| value.trim().trim_matches('"').to_owned())
        .filter(|value| matches!(value.as_str(), "system" | "dark" | "light"))
        .unwrap_or_else(|| "system".into());
    // "system" follows the Windows app theme; the explicit modes pin one look.
    let initial_dark = match theme_mode.as_str() {
        "dark" => true,
        "light" => false,
        _ => windows_prefers_dark().unwrap_or(false),
    };
    ui.set_dark(initial_dark);
    ui.set_theme_mode(theme_mode.as_str().into());

    #[cfg(windows)]
    watch_theme(ui.as_weak());
    ui.set_log_path(log_dir.to_string_lossy().as_ref().into());
    ui.set_log_folder(ui.get_log_path());
    match logging::Settings::load(&data) {
        Ok(settings) => apply_log_settings(&ui, &settings, true),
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
        Err(error) => ui.set_proxy_notice_text(Feedback::key("proxy.read_failed", &[("error", &error)]).into()),
    }

    let refresh_ui = ui.as_weak();
    let refresh_rows = Arc::clone(&current);

    let dashboard_session = Arc::new(Mutex::new(None));
    let worker_log = data.clone();
    let shutdown_session = Arc::clone(&dashboard_session);
    let run = Rc::new(move |action: Option<(String, Action)>, automatic: bool| {
        let Some(window) = refresh_ui.upgrade() else { return };
        let is_shutdown = matches!(action, Some((_, Action::Shutdown)));
        if is_shutdown && (window.get_busy() || window.get_light_busy()
            || window.get_hermes_busy() || window.get_queued_tasks().row_count() != 0) { return; }
        if window.get_busy() {
            if action.is_none() && !automatic { window.set_refresh_pending(true); }
            let Some((name, Action::OpenTerminal | Action::Start | Action::Stop | Action::Restart)) = action.as_ref() else { return };
            if !can_run_light(&window, name) { return; }
        }
        window.set_light_busy(true);
        window.set_busy(true);
        if !automatic {
            window.set_home_loading(true);
            window.set_home_notice_text(Localized::default());
            window.set_failed(false);
            window.set_message_text(match &action {
                Some((name, Action::Install)) => Feedback::key("catalog.installing", &[("name", name)]).into(),
                _ => Feedback::raw("正在与 WSL 通信…").into(),
            });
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
            let action_error = action.and_then(|(name, action)| {
                wsl_core::act(&name, action).err()
            });
            let result = wsl_core::distributions();
            let action_error = action_error.or_else(|| {
                let (name, expected) = verify_state?;
                let state = result.as_ref().ok()
                    .and_then(|list| list.iter().find(|row| row.name.eq_ignore_ascii_case(&name)))
                    .and_then(|row| row.running);
                if state == Some(expected) { return None; }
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
                    append_log(&log.join("logs"), &error);
                }
            }
            let fallback = if result.as_ref().is_err_and(|e| e.contains("/E_ACCESSDENIED")) {
                wsl_core::registered_only().ok().filter(|rows| !rows.is_empty())
            } else { None };
            if fallback.is_some() {
                if let Err(error) = &result {
                    let _ = logging::append_level(&log, logging::Level::Warn, error);
                }
            }
            // Post the result straight to the UI thread: the previous 100 ms
            // polling timer kept waking an idle window ~10 times a second.
            let _ = slint::invoke_from_event_loop(move || {
                let Some(window) = reply.upgrade() else { return };
                apply_refresh_result(&window, &rows, result, action_error, fallback);
                if is_shutdown { window.set_panel_port("".into()); }
                window.invoke_queue_wakeup();
            });
        });
    });
    let weak = ui.as_weak();
    let query_rows = Arc::clone(&current);
    ui.on_query_changed(move |_| {
        if let Some(window) = weak.upgrade() { show_rows(&window, &query_rows.lock().unwrap()); }
    });

    let log_view_ui = ui.as_weak();
    let log_view_data = data.clone();
    ui.on_read_log_page(move |older| {
        let Some(window) = log_view_ui.upgrade() else { return };
        if window.get_log_view_busy() { return; }
        let (filename, end) = if older {
            if !window.get_log_view_has_older() { return; }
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
        if window.get_wsl_diagnostic_busy() { return; }
        window.set_wsl_diagnostic_busy(true);
        let reply = diagnostic_ui.clone();
        std::thread::spawn(move || {
            let report = wsl_core::environment_report();
            let _ = slint::invoke_from_event_loop(move || {
                let Some(window) = reply.upgrade() else { return };
                let diagnostic = Feedback::new(|lang| {
                    report.iter().map(|(flag, output)| {
                        let output = output.as_ref().map_or_else(|error| i18n::render_notice(lang, error), |text| text.trim().to_owned());
                        format!("wsl {flag}\n{output}")
                    }).collect::<Vec<_>>().join("\n\n")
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
        if !can_run_light(&window, &name) { return; }
        window.set_light_busy(true);
        window.set_busy(true);
        window.set_home_error(false);
        window.set_home_notice_text(Feedback::key("manage.working", &[]).into());
        let reply = window.as_weak();
        let stopped = was_stopped(&files_rows.lock().unwrap(), &name);
        let (name, path) = (name.to_string(), path.to_string());
        std::thread::spawn(move || {
            let result = wsl_core::open_files_at(&name, &path);
            let _ = slint::invoke_from_event_loop(move || {
                let Some(window) = reply.upgrade() else { return };
                let refresh = stopped && result.is_ok();
                window.set_home_error(result.is_err());
                window.set_home_notice_text(result.err().map(|error| Feedback::raw(&error)).unwrap_or_default().into());
                finish_light(&window, refresh);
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
            if (window.get_busy() && !window.get_management_active()) || window.get_path_dialog_open() { return; }
            window.set_path_dialog_open(true);
            let reply = dialog_ui.clone();
            std::thread::spawn(move || {
                let result = pick_path(kind, Path::new(value.as_str()));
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
        if window.get_task_check_running() { return; }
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
        std::thread::spawn(move || update_task_view(&folder, reply));
    }
    ui.on_refresh_tasks(move || {
        let reply = journal_ui.clone();
        let data = journal_data.clone();
        std::thread::spawn(move || update_task_view(&data, reply));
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
        Ok(queue) => update_queue_view(&ui, queue),
        Err(error) => { ui.set_queue_paused(true); ui.set_queue_notice_text(Feedback::raw(error).into()); }
    }
    // Publish the queue to the language handler now that it exists.
    *language_queue.borrow_mut() = Some(Rc::clone(&pending));
    // The id of the queue entry currently executing, and the callback that
    // advances the queue. Both are wired after the queue helpers exist so the
    // worker can settle a task without a polling timer.
    type QueueStep = Rc<dyn Fn()>;
    let in_flight = Rc::new(RefCell::new(None::<String>));
    let next_queue: Rc<RefCell<Option<QueueStep>>> = Rc::new(RefCell::new(None));
    let start_management = Rc::new(move |request: ManagementRequest, dispatch_id: Option<String>| {
        let ManagementRequest { kind, name, first, second, third } = request;
        let Some(window) = manage_ui.upgrade() else { return };
        if window.get_busy() {
            // Silently dropping the click looked like a dead button. Say why,
            // and say where the work went if the queue took it instead.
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
        window.set_active_kind(kind);
        window.set_active_source(if matches!(kind, 8 | 14) { wsl_core::hermes::DISTRO.into() } else { name.clone() });
        window.set_active_target(if matches!(kind, 11 | 12) { first.clone() } else { "".into() });
        window.set_management_progress(-1.0);
        task_cancelled.store(false, Ordering::Release);
        window.set_management_message_text(Feedback::key("manage.working", &[]).into());
        let reply = manage_ui.clone();
        let cancelled = Arc::clone(&task_cancelled);
        let folder = management_data.clone();
        let is_install = kind == 13;
        let is_hermes_install = kind == 14;
        if is_hermes_install { window.set_hermes_message_text(Feedback::key("hermes.installing", &[]).into()); }
        if is_install {
            window.set_catalog_message_text(Feedback::key("catalog.installing", &[("name", &name)]).into());
        }
        std::thread::spawn(move || {
            let tracked = task_description_in(0, kind, name.as_str(), first.as_str(), second.as_str());
            let started = tracked.map(|(title, subject)| journal::Journal::begin_dispatch(&folder, &title, &subject,
                task_context(kind, name.as_str(), first.as_str(), second.as_str()), dispatch_id.as_deref())).transpose();
            let (record, problem) = match started {
                Ok(record) => (record, None),
                Err(error) => (None, Some(error)),
            };
            let record = RefCell::new(record);
            let dispatched = problem.is_none();
            let journal_error = RefCell::new(None);
            // The reporter may be called from the WSL streaming thread, which
            // requires the callback to be Sync. RefCell is not, so the two shared
            // cells are wrapped in Mutex here and unwrapped for the inner use.
            let report = |event: TaskProgress| {
                if let Some(record) = record.borrow_mut().as_mut() {
                    if let Err(error) = record.step(event.stage) {
                        *journal_error.borrow_mut() = Some(error);
                    }
                }
                let reply = reply.clone();
                let cancelled = Arc::clone(&cancelled);
                let _ = slint::invoke_from_event_loop(move || {
                    if cancelled.load(Ordering::Acquire) { return; }
                    let Some(window) = reply.upgrade() else { return };
                    let fraction = event.total.filter(|&total| total > 0)
                        .map_or(-1.0, |total| (event.done as f32 / total as f32).min(1.0));
                    let speed = event.bytes_per_second
                        .filter(|&speed| speed > 0)
                        .map_or(String::new(), |speed| format!(" · {}/s", human_bytes(speed)));
                    let message = Feedback::new(|lang| {
                        let stage = i18n::render_notice(lang, event.stage);
                        if fraction >= 0.0 {
                            format!("{stage} · {:.0}%{speed}", fraction * 100.0)
                        } else if event.done > 0 {
                            i18n::render(lang, "task.processed", &[("stage", &stage), ("amount", &human_bytes(event.done)), ("speed", &speed)])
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
                record.borrow_mut().as_mut().ok_or("临时文件需要关联到任务记录。")?.scratch(path, handed_off)
            };
            let task = TaskReporter { cancelled: &cancelled, report: &report, scratch: &scratch };
            let result = match problem {
                Some(error) => Err(error),
                None => run_management(kind, name.as_str(), first.as_str(), second.as_str(), third.as_str(), &task, &folder),
            };
            if let Some(mut record) = record.into_inner() {
                let message = match &result { Ok(value) | Err(value) => value };
                if let Err(error) = record.finish(task_status(&result), message) {
                    *journal_error.borrow_mut() = Some(error);
                }
                drop(record);
                update_task_view(&folder, reply.clone());
            }
            let refresh_after_install = is_install && dispatch_id.is_none() && result.is_ok();
            let cancelled_by_user = result.as_ref().is_err_and(|e| e.starts_with("任务已取消") || e.starts_with("已请求停止"));
            let succeeded = result.is_ok() && journal_error.borrow().is_none();
            let journal_error = journal_error.into_inner();
            let _ = slint::invoke_from_event_loop(move || {
                let Some(window) = reply.upgrade() else { return };
                window.set_busy(window.get_light_busy());
                window.set_management_active(false);
                window.set_active_kind(-1);
                window.set_active_source("".into());
                window.set_active_target("".into());
                window.set_management_can_cancel(false);
                window.set_management_progress(-1.0);
                let source = match &result { Ok(text) | Err(text) => text };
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
                    if refresh_after_install { window.invoke_refresh(); }
                }
                if is_hermes_install { window.set_hermes_message_text(message.clone().into()); }
                let mut summary = message;
                if let Some(error) = journal_error {
                    for (lang, text) in summary.0.iter_mut().enumerate() {
                        text.push('\n');
                        text.push_str(&i18n::render_notice(lang as u8, &error));
                    }
                }
                window.set_management_message_text(summary.into());
                if !window.get_busy() { window.invoke_queue_wakeup(); }
            });
        });
    });
    let light_rows = Arc::clone(&current);
    let light_data = data.clone();
    let submit_pending = Rc::clone(&pending);
    let start_now = Rc::clone(&start_management);
    let submit_ui = ui.as_weak();
    let submit_next = Rc::clone(&next_queue);
    let submit = Rc::new(move |request: ManagementRequest| {
        let Some(window) = submit_ui.upgrade() else { return };
        if request.description().is_none() && matches!(request.kind, 0 | 1 | 2 | 7 | 9 | 10 | 15) {
            let target = if request.kind == 9 { wsl_core::hermes::DISTRO } else { request.name.as_str() };
            if !can_run_light(&window, target) {
                window.set_light_notice_text(Feedback::raw("已有任务正在运行，请完成后重试。").into());
                return;
            }
            window.set_light_busy(true);
            window.set_busy(true);
            window.set_light_notice_text(Feedback::key("manage.working", &[]).into());
            let home = window.get_page() == 0 && matches!(request.kind, 10 | 15);
            let may_start = matches!(request.kind, 9 | 10 | 15) && was_stopped(&light_rows.lock().unwrap(), target);
            if home {
                window.set_failed(false);
                window.set_home_error(false);
                window.set_home_notice_text(Feedback::key("manage.working", &[]).into());
            }
            let reply = window.as_weak();
            let folder = light_data.clone();
            std::thread::spawn(move || {
                let ManagementRequest { kind, name, first, second, third } = request;
                let cancel = AtomicBool::new(false);
                let task = TaskReporter { cancelled: &cancel, report: &|_| {}, scratch: &|_, _| Ok(()) };
                let result = run_management(kind, &name, &first, &second, &third, &task, &folder);
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(window) = reply.upgrade() else { return };
                    let failed = result.is_err();
                    if kind == 0 {
                        if let Ok(text) = &result {
                            window.set_cpu_value(resource_input(text, "processors").into());
                            window.set_mem_value(resource_input(text, "memory").into());
                            window.set_swap_value(resource_input(text, "swap").into());
                        }
                    }
                    let source = result.unwrap_or_else(|e| e);
                    let message = Feedback::raw(&source);
                    if kind == 9 { window.set_hermes_message_text(message.clone().into()); }
                    if home {
                        window.set_home_error(failed);
                        window.set_home_notice_text(message.clone().into());
                    }
                    window.set_light_notice_text(message.into());
                    finish_light(&window, !failed && may_start);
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
                update_queue_view(&window, queue);
                match result {
                    Ok(()) if queue.paused => Feedback::raw("已保存。到「任务中心」继续队列。"),
                    Ok(()) => Feedback::key("queue.added", &[("count", &queue.entries.len().to_string())]),
                    Err(error) => Feedback::raw(&error),
                }
            }
        };
        drop(state);
        window.set_queue_notice_text(notice.into());
        // Kick the queue immediately; no timer is running to notice the new job.
        if let Some(next) = submit_next.borrow().as_ref() { next(); }
    });
    let manage_submit = Rc::clone(&submit);
    ui.on_manage(move |kind, name, first, second, third| {
        manage_submit(ManagementRequest { kind, name, first, second, third });
    });
    let install_submit = Rc::clone(&submit);
    ui.on_install_at(move |name, location| {
        install_submit(ManagementRequest {
            kind: 13, name, first: location, second: "".into(), third: "".into(),
        });
    });
    let hermes_ui = ui.as_weak();
    let hermes_rows = Arc::clone(&current);
    let monitored_panel = Arc::clone(&dashboard_session);
    ui.on_hermes_action(move |action| {
        let Some(window) = hermes_ui.upgrade() else { return };
        if window.get_hermes_busy() || !can_run_light(&window, wsl_core::hermes::DISTRO) { return; }
        let stopped = was_stopped(&hermes_rows.lock().unwrap(), wsl_core::hermes::DISTRO);
        window.set_hermes_busy(true);
        window.set_hermes_message_text(match action {
            0 => Feedback::key("hermes.checking", &[]),
            2 => Feedback::key("hermes.stopping_panel", &[]),
            _ => Feedback::key("hermes.starting_panel", &[]),
        }.into());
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
                    if stopped && action != 2 && result.is_ok() { window.set_refresh_pending(true); }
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
                    window.set_queue_notice_text(Feedback::key(if cancelled { "queue.cancelled" } else { "queue.job_failed" }, &[]).into());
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
        update_queue_view(&window, queue);
        drop(state);
        // A finished job may have registered or unregistered an instance, so
        // refresh now rather than waiting for the next timed tick.
        if recorded && window.get_light_busy() { window.set_refresh_pending(true); }
        else if recorded {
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
        if state.is_err() { *state = queue::Queue::open(&resume_data); }
        let queue = match state.as_mut() {
            Ok(queue) => queue,
            Err(error) => { window.set_queue_notice_text(Feedback::raw(error).into()); return; }
        };
        match journal::recorded(&resume_data).and_then(|rows| queue.discard_dispatched(&rows)) {
            Ok(()) => {
                queue.paused = false;
                window.set_queue_notice_text(Localized::default());
            }
            Err(error) => window.set_queue_notice_text(Feedback::raw(&error).into()),
        }
        update_queue_view(&window, queue);
        drop(state);
        if let Some(next) = resume_next.borrow().as_ref() { next(); }
    });
    let remove_state = Rc::clone(&pending);
    let removing = Rc::clone(&in_flight);
    let remove_ui = ui.as_weak();
    ui.on_remove_queued(move |index| {
        let Some(window) = remove_ui.upgrade() else { return };
        let mut state = remove_state.borrow_mut();
        let Ok(queue) = state.as_mut() else { return };
        let offset = usize::from(removing.borrow().is_some());
        let Some(entry) = usize::try_from(index).ok().and_then(|index| queue.entries.get(index + offset)) else { return };
        let id = entry.id.clone();
        let notice = match queue.remove_id(&id) {
            Ok(()) => "已移除等待任务。".into(),
            Err(error) => error,
        };
        window.set_queue_notice_text(Feedback::raw(&notice).into());
        update_queue_view(&window, queue);
    });
    // The queue used to be drained by a 150 ms timer that woke an idle window
    // forever. It is now scheduled only when there is work to look at: after an
    // enqueue, after a resume, and after a task settles.
    let scheduler_ui = ui.as_weak();
    let schedule_queue: Rc<dyn Fn()> = {
        let in_flight = Rc::clone(&in_flight);
        let pending = Rc::clone(&pending);
        let start_management = Rc::clone(&start_management);
        let ui = scheduler_ui.clone();
        Rc::new(move || {
            let Some(window) = ui.upgrade() else { return };
            if window.get_busy() || window.get_hermes_busy() || in_flight.borrow().is_some() { return; }
            let state = pending.borrow();
            let Ok(queue) = state.as_ref() else { return };
            if queue.paused { return; }
            if let Some(entry) = queue.entries.front() {
                if entry.request.kind == 13 && window.get_catalog_busy() { return; }
                let entry = entry.clone();
                *in_flight.borrow_mut() = Some(entry.id.clone());
                window.set_queue_running(true);
                update_queue_view(&window, queue);
                start_management(entry.request, Some(entry.id));
            }
        })
    };
    // Run once at startup so a restored queue resumes without a timer.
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
        if let Some(window) = refresh_ui.upgrade() { window.set_page(0); }
        post_manage(None, false);
    });
    let catalog_ui = ui.as_weak();
    ui.on_load_catalog(move || {
        let Some(window) = catalog_ui.upgrade() else { return };
        if window.get_catalog_busy() { return; }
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
                        window.set_catalog_message_text(Feedback::key("catalog.count", &[("count", &count)]).into());
                        let rows: Vec<_> = items.into_iter().map(|(id, label)| CatalogRow {
                            id: id.into(), label: label.into(),
                        }).collect();
                        window.set_catalog(slint::ModelRc::new(VecModel::from(rows)));
                    }
                    Err(error) => window.set_catalog_message_text(Feedback::error("catalog.failed", &error).into()),
                }
                window.invoke_queue_wakeup();
            });
        });
    });

    // Automatic refresh runs on a fast tick but only actually queries WSL when
    // enough time has passed for the current attention state: 30 s while the
    // window is in the foreground, 5 min while minimised or in the background.
    // The timer ticks every 5 s so the switch back to foreground is noticed
    // quickly without polling WSL itself.
    const ATTENDED_INTERVAL: Duration = Duration::from_secs(30);
    const IDLE_INTERVAL: Duration = Duration::from_secs(300);
    let automatic_refresh = slint::Timer::default();
    let automatic_ui = ui.as_weak();
    let automatic_run = Rc::clone(&run);
    let last_automatic = Rc::new(RefCell::new(std::time::Instant::now()));
    let was_attended = Rc::new(std::cell::Cell::new(true));
    automatic_refresh.start(slint::TimerMode::Repeated, Duration::from_secs(5), move || {
        let Some(window) = automatic_ui.upgrade() else { return };
        if !window.get_hermes_busy() && !window.get_panel_port().is_empty()
            && hermes_dashboard::active_port(&monitored_panel).is_empty() {
            window.set_panel_port("".into());
            window.set_hermes_message_text(Feedback::raw("配置面板已停止。").into());
        }
        let attended = window_is_attended(&window);
        // Coming back to the foreground should not wait out the idle interval.
        if attended && !was_attended.get() {
            *last_automatic.borrow_mut() = std::time::Instant::now().checked_sub(ATTENDED_INTERVAL).unwrap_or_else(std::time::Instant::now);
        }
        was_attended.set(attended);
        let interval = if attended { ATTENDED_INTERVAL } else { IDLE_INTERVAL };
        if last_automatic.borrow().elapsed() < interval { return; }
        if window.get_failed() || !window.get_pending_stop().is_empty() { return; }
        *last_automatic.borrow_mut() = std::time::Instant::now();
        automatic_run(None, true);
    });

    let set_theme_ui = ui.as_weak();
    let set_theme_prefs = preferences.clone();
    ui.on_set_theme(move |mode| {
        let Some(window) = set_theme_ui.upgrade() else { return };
        let mode = mode.to_string();
        let dark = match mode.as_str() {
            "dark" => true,
            "light" => false,
            // "system" and anything unexpected re-read the Windows app theme.
            _ => windows_prefers_dark().unwrap_or_else(|| window.get_dark()),
        };
        let normalised = if matches!(mode.as_str(), "dark" | "light") { mode.as_str() } else { "system" };
        window.set_dark(dark);
        window.set_theme_mode(normalised.into());
        apply_dark_titlebar(&window, dark);
        if let Err(error) = write_text_atomic(&set_theme_prefs, &format!("theme = {normalised}\n")) {
            window.set_failed(true);
            window.set_message_text(Feedback::key("theme.save_failed", &[("error", &error.to_string())]).into());
        }
    });

    let read_adv_ui = ui.as_weak();
    ui.on_read_wsl2_advanced(move || {
        let Some(window) = read_adv_ui.upgrade() else { return };
        if !can_run_light(&window, "") {
            window.set_light_notice_text(Feedback::raw("已有任务正在运行，请完成后重试。").into());
            return;
        }
        window.set_light_busy(true);
        window.set_busy(true);
        window.set_light_notice_text(Feedback::key("manage.working", &[]).into());
        let reply = read_adv_ui.clone();
        std::thread::spawn(move || {
            let cancel = AtomicBool::new(false);
            let task = TaskReporter { cancelled: &cancel, report: &|_| {}, scratch: &|_, _| Ok(()) };
            let parsed = wsl_core::read_wsl2_config();
            let notice = wsl_core::manage(Management::ReadWsl2Advanced, &task);
            let _ = slint::invoke_from_event_loop(move || {
                let Some(window) = reply.upgrade() else { return };
                if let Ok(cfg) = &parsed {
                    let (net, dns, fw, reclaim, sparse) = wsl2_config_indices(cfg);
                    window.set_wsl2_networking_index(net);
                    window.set_wsl2_dns_index(dns);
                    window.set_wsl2_firewall_index(fw);
                    window.set_wsl2_reclaim_index(reclaim);
                    window.set_wsl2_sparse_index(sparse);
                }
                let text = notice.unwrap_or_else(|error| error);
                window.set_light_notice_text(Feedback::raw(&text).into());
                finish_light(&window, false);
            });
        });
    });

    let save_adv_ui = ui.as_weak();
    ui.on_save_wsl2_advanced(move |net, dns, fw, reclaim, sparse| {
        let Some(window) = save_adv_ui.upgrade() else { return };
        if !can_run_light(&window, "") {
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
                finish_light(&window, false);
            });
        });
    });

    // ---- MCP client configuration ----
    let mcp_exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("WSL-Desktop.exe"));
    let refresh_mcp = {
        let mcp_exe = mcp_exe.clone();
        move |window: &Dashboard| {
            let config = mcp_client_config(&mcp_exe, window.get_mcp_distro().trim());
            window.set_mcp_config(config.into());
        }
    };
    refresh_mcp(&ui);
    let mcp_distro_ui = ui.as_weak();
    let refresh_on_change = refresh_mcp.clone();
    ui.on_copy_mcp_config(move |text| {
        let Some(window) = mcp_distro_ui.upgrade() else { return };
        match copy_to_clipboard(text.as_str()) {
            Ok(()) => window.set_mcp_notice_text(Feedback::key("mcp.copied", &[]).into()),
            Err(error) => window.set_mcp_notice_text(Feedback::key("mcp.copy_failed", &[("error", &error)]).into()),
        }
    });
    let distro_changed_ui = ui.as_weak();
    ui.on_mcp_distro_changed(move |_| {
        if let Some(window) = distro_changed_ui.upgrade() { refresh_on_change(&window); }
    });
    let log_ui = ui.as_weak();
    ui.on_open_logs(move || {
        let Some(window) = log_ui.upgrade() else { return };
        let log_dir = PathBuf::from(window.get_log_path().as_str());
        let result = fs::create_dir_all(&log_dir).and_then(|_| {
            let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
            std::process::Command::new(PathBuf::from(root).join("explorer.exe")).arg(&log_dir).spawn()
        });
        if let Err(error) = result {
            window.set_log_notice_text(Feedback::key("logs.open_failed", &[("error", &error.to_string())]).into());
        }
    });
    let save_logs_ui = ui.as_weak();
    let save_logs_data = data.clone();
    ui.on_save_logs(move |folder, retention, interval, max_mib, level, copy_history| {
        let Some(window) = save_logs_ui.upgrade() else { return };
        if window.get_log_busy() { return; }
        window.set_log_busy(true);
        let data = save_logs_data.clone();
        let reply = save_logs_ui.clone();
        std::thread::spawn(move || {
            let result = logging::save(&data, folder.as_str(), retention.as_str(), interval.as_str(),
                max_mib.as_str(), level.as_str(), copy_history);
            let _ = slint::invoke_from_event_loop(move || {
                let Some(window) = reply.upgrade() else { return };
                window.set_log_busy(false);
                match result {
                    Ok((settings, history)) => {
                        apply_log_settings(&window, &settings, true);
                        window.set_copy_log_history(false);
                        let notice = match history {
                            Some(count) => Feedback::key("logs.history_copied", &[
                                ("copied", &count.copied.to_string()),
                                ("skipped", &count.skipped.to_string()),
                                ("failed", &count.failed.to_string()),
                            ]),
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
        if window.get_log_busy() { return; }
        window.set_log_busy(true);
        check_logs(cleanup_data.clone(), cleanup_ui.clone(), true);
    });
    let automatic_cleanup = slint::Timer::default();
    let timer_ui = ui.as_weak();
    let timer_data = data.clone();
    automatic_cleanup.start(slint::TimerMode::Repeated, Duration::from_secs(3600), move || {
        check_logs(timer_data.clone(), timer_ui.clone(), false);
    });
    check_logs(data.clone(), ui.as_weak(), false);

    let proxy_ui = ui.as_weak();
    ui.on_proxy_action(move |kind| {
        let Some(window) = proxy_ui.upgrade() else { return };
        if window.get_proxy_busy() { return; }
        let inputs = (kind == 0 || kind == 1).then(|| proxy::Profile::from_inputs(
            window.get_proxy_mode(),
            window.get_proxy_address().as_str(),
            window.get_proxy_username().as_str(),
            window.get_proxy_password().as_str(),
            window.get_proxy_bypass().as_str(),
            window.get_proxy_test_url().as_str(),
        ));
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
        window.set_proxy_notice_text(if kind == 1 {
            Feedback::key("proxy.checking", &[])
        } else {
            Feedback::key("proxy.reading", &[])
        }.into());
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
                let value = match kind { 3 => Some(true), 4 => Some(false), _ => None };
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

    // ---- distro system probe ----
    let probe_ui = ui.as_weak();
    let systems_state = Arc::new(Mutex::new(Vec::<(String, DistroSystem)>::new()));
    let probe_current = Arc::clone(&current);
    ui.set_distro_systems(slint::ModelRc::new(VecModel::from(Vec::<SystemRow>::new())));
    ui.on_probe_system(move |name| {
        let Some(window) = probe_ui.upgrade() else { return };
        if !can_run_light(&window, &name) { return; }
        window.set_light_busy(true);
        let target = name.to_string();
        let state = Arc::clone(&systems_state);
        let reply = probe_ui.clone();
        let rows_for_probe = Arc::clone(&probe_current);
        // `probe_system` starts a stopped distribution, so warn instead of
        // silently undoing a stop the user just performed.
        let was_stopped = rows_for_probe.lock().unwrap().iter()
            .any(|row| row.name.eq_ignore_ascii_case(&target) && row.running == Some(false));
        window.set_busy(true);
        window.set_home_error(false);
        window.set_home_notice_text(if was_stopped {
            Feedback::key("probe.starting", &[("target", &target)]).into()
        } else {
            Feedback::key("probe.reading", &[("target", &target)]).into()
        });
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
                        let rows: Vec<SystemRow> = list.iter().map(|(n, s)| SystemRow {
                            name: n.clone().into(),
                            id: s.id.clone().into(),
                            pretty: s.pretty_name.clone().into(),
                        }).collect();
                        drop(list);
                        window.set_distro_systems(slint::ModelRc::new(VecModel::from(rows)));
                        window.set_home_notice_text(Feedback::key("probe.recognized",
                            &[("target", &target), ("name", info.pretty_name.as_str())]).into());
                        show_rows(&window, &rows_for_probe.lock().unwrap());
                    }
                    Err(error) => {
                        window.set_home_error(true);
                        window.set_home_notice_text(Feedback::error("probe.failed", &error).into());
                    }
                }
                finish_light(&window, refresh);
            });
        });
    });

    // ---- advanced distro actions ----
    // Each action runs off the UI thread and reports through `advanced-notice`.
    // The closure is `FnOnce` because it owns the captured names and is moved
    // into a one-shot worker thread.
    fn run_advanced<F, T>(ui: &Dashboard, name: &str, refresh: bool, work: F, after: T)
    where F: FnOnce() -> Result<Feedback, String> + Send + 'static,
          T: FnOnce(&Dashboard) + Send + 'static {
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
                    if success { after(&window); }
                }
                finish_light(&window, success && refresh);
            });
        });
    }
    let make_default_ui = ui.as_weak();
    ui.on_make_default(move |name| {
        let Some(window) = make_default_ui.upgrade() else { return };
        let target = name.to_string();
        run_advanced(&window, &name, true, move || {
            wsl_core::set_default(&target)?;
            Ok(Feedback::key("distro.made_default", &[("target", &target)]))
        }, |_| {});
    });
    let read_rows = Arc::clone(&current);
    let read_user_ui = ui.as_weak();
    ui.on_read_default_user(move |name| {
        let Some(window) = read_user_ui.upgrade() else { return };
        let target = name.to_string();
        let weak = read_user_ui.clone();
        let stopped = was_stopped(&read_rows.lock().unwrap(), &name);
        run_advanced(&window, &name, stopped, move || {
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
        }, |_| {});
    });
    let save_rows = Arc::clone(&current);
    let save_user_ui = ui.as_weak();
    ui.on_save_default_user(move |name, user| {
        let Some(window) = save_user_ui.upgrade() else { return };
        let target = name.to_string();
        let user = user.to_string();
        let stopped = was_stopped(&save_rows.lock().unwrap(), &name);
        run_advanced(&window, &name, stopped, move || {
            wsl_core::set_default_user(&target, &user)?;
            Ok(Feedback::key("user.saved", &[("target", &target), ("user", user.trim())]))
        }, |_| {});
    });
    let unregister_ui = ui.as_weak();
    ui.on_unregister_distro(move |name, confirmation| {
        let Some(window) = unregister_ui.upgrade() else { return };
        let target = name.to_string();
        if !can_run_light(&window, &name) { return; }
        match pending.borrow().as_ref() {
            Ok(queue) if !queue.entries.iter().any(|entry| entry.request.references(&target)) => {}
            Ok(_) => {
                window.set_advanced_notice_text(Feedback::raw("请先完成或移除涉及该发行版的队列任务。").into());
                return;
            }
            Err(error) => { window.set_advanced_notice_text(Feedback::raw(error).into()); return; }
        }
        window.set_unregistering(name.clone());
        let confirmation = confirmation.to_string();
        // Closing the panel matters: the removed distribution would otherwise
        // stay on screen as if it still existed.
        run_advanced(&window, &name, true, move || {
            wsl_core::unregister(&target, &confirmation)?;
            Ok(Feedback::key("distro.unregistered", &[("target", &target)]))
        }, |window| {
            window.set_advanced_distro("".into());
        });
    });
    run(None, false);
    ui.show()?;
    apply_dark_titlebar(&ui, ui.get_dark());
    ui.run()
}

mod mcp;
mod journal;
mod hermes_dashboard;
mod queue;
mod scratch;
mod logging;
mod proxy;
mod i18n;

/// Apply a finished refresh query to the window and the shared row cache.
///
/// Called on the UI thread by the worker's `invoke_from_event_loop`, so an idle
/// window performs no polling at all.
fn apply_refresh_result(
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
        Ok(list) => { *rows.lock().unwrap() = list; }
        Err(_) if fallback.is_some() && issue.is_none() => {
            // The list header and each row already indicate unknown live status.
            *rows.lock().unwrap() = fallback.unwrap();
        }
        Err(error) => {
            let mut current = rows.lock().unwrap();
            let error = if let Some(list) = fallback {
                *current = list;
                format!("正在显示本机登记的发行版，实时状态不可用。\n{error}")
            } else if !current.is_empty() {
                for row in current.iter_mut() { row.running = None; }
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
        && !current.iter().any(|row| row.name.eq_ignore_ascii_case(pending_stop.as_str()) && row.running == Some(true))
    {
        window.set_pending_stop("".into());
    }
    show_rows(window, &current);
    if let Some(error) = issue {
        window.set_failed(true);
        window.set_message_text(Feedback::raw(&error).into());
    }
}

fn apply_log_settings(window: &Dashboard, settings: &logging::Settings, populate: bool) {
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

fn check_logs(data: PathBuf, reply: slint::Weak<Dashboard>, manual: bool) {
    std::thread::spawn(move || {
        let result = logging::cleanup(&data, manual);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(window) = reply.upgrade() else { return };
            if manual { window.set_log_busy(false); }
            match result {
                Ok((settings, summary)) => {
                    apply_log_settings(&window, &settings, false);
                    if let Some((count, bytes)) = summary.filter(|_| manual) {
                        window.set_log_notice_text(Feedback::key("logs.cleaned",
                            &[("count", &count.to_string()), ("bytes", &bytes.to_string())]).into());
                    }
                }
                Err(error) if manual => window.set_log_notice_text(Feedback::raw(&error).into()),
                Err(_) => {}
            }
        });
    });
}

#[cfg(windows)]
fn pick_path(kind: i32, current: &Path) -> Option<String> {
    let mut dialog = rfd::FileDialog::new();
    if let Some(parent) = current.parent().filter(|path| path.is_absolute() && path.is_dir()) {
        dialog = dialog.set_directory(parent);
    }
    let chosen = match kind {
        0 => dialog.set_title(i18n::t("dialog.pick_backup", &[]))
            // A bare `.gz` is not a WSL export and the backend rejects it, so do
            // not offer it in the picker in the first place.
            .add_filter(i18n::t("dialog.filter_backup", &[]), &["tar", "tar.gz", "tgz"])
            .pick_file()?,
        1 => {
            let filename = current.file_name().and_then(|part| part.to_str()).unwrap_or("wsl-backup.tar.gz");
            let file = dialog.set_title(i18n::t("dialog.save_backup", &[])).set_file_name(filename)
                .add_filter(i18n::t("dialog.filter_archive", &[]), &["tar.gz"])
                .add_filter(i18n::t("dialog.filter_tar", &[]), &["tar"]).save_file()?;
            let lower = file.file_name().unwrap_or_default().to_string_lossy().to_ascii_lowercase();
            if !lower.ends_with(".tar") && !lower.ends_with(".tar.gz") && !lower.ends_with(".tgz") {
                let mut name = file.into_os_string();
                name.push(".tar.gz");
                PathBuf::from(name)
            } else {
                file
            }
        }
        2 | 3 => {
            let parent = dialog.set_title(i18n::t("dialog.pick_parent", &[])).pick_folder()?;
            let default = i18n::t(if kind == 2 { "dialog.name_move" } else { "dialog.name_new" }, &[]);
            let leaf = current.file_name().and_then(|part| part.to_str()).unwrap_or(&default);
            let mut candidate = parent.join(leaf);
            if candidate.exists() {
                candidate = (2..=1000).map(|number| parent.join(format!("{leaf}-{number}")))
                    .find(|path| !path.exists())?;
            }
            candidate
        }
        4 => {
            if current.is_dir() { dialog = dialog.set_directory(current); }
            dialog.set_title(i18n::t("dialog.pick_log_dir", &[])).pick_folder()?
        }
        5 => {
            // Suggest a not-yet-existing child under the chosen folder.
            let parent = dialog.set_title(i18n::t("dialog.pick_install_parent", &[])).pick_folder()?;
            let default = i18n::t("dialog.name_install", &[]);
            let mut candidate = parent.join(&default);
            if candidate.exists() {
                candidate = (2..=1000).map(|number| parent.join(format!("{default}-{number}")))
                    .find(|path| !path.exists())?;
            }
            candidate
        }
        6 => {
            if current.is_file() {
                if let Some(parent) = current.parent() { dialog = dialog.set_directory(parent); }
            }
            dialog.set_title(i18n::t("dialog.pick_code", &[]))
                .add_filter(i18n::t("dialog.filter_vscode", &[]), &["exe"])
                .pick_file()?
        }
        _ => return None,
    };
    Some(chosen.to_str()?.to_owned())
}

fn task_status<T>(result: &Result<T, String>) -> &'static str {
    match result {
        Ok(_) => "已完成",
        Err(error) if error.starts_with("任务已取消") => "已取消",
        Err(error) if error.starts_with("已请求停止") => "待核对",
        Err(error) if error.contains("超时") || error.contains("无法确认") || error.contains("无法核对 WSL 版本")
            || error.starts_with("导入未完成") => "待核对",
        Err(_) => "未完成",
    }
}

fn task_description(kind: i32, name: &str, first: &str, second: &str) -> Option<(String, String)> {
    task_description_in(i18n::language_index(), kind, name, first, second)
}

fn task_description_in(language: u8, kind: i32, name: &str, first: &str, second: &str) -> Option<(String, String)> {
    let title = |id: &str| i18n::render(language, id, &[]);
    Some(match kind {
        3 => (title("kind.move"), format!("{name} → {first}")),
        4 => (title("kind.resize"), format!("{name} → {first}{}", if first.trim().ends_with(|c: char| c.is_ascii_digit()) { " GiB" } else { "" })),
        5 => (title("kind.backup"), format!("{name} → {first}")),
        6 => (title("kind.restore"), format!("{first} → {name} · {second}")),
        8 => (title("kind.hermes_env"), format!("{first} → Hermes-Agent · {second}")),
        11 => (title("kind.clone"), format!("{name} → {first} · {second}")),
        12 => (title("kind.migrate"), format!("{name} → {first} · {second}")),
        13 if first.trim().is_empty() => (
            title("kind.install"),
            format!("{name} · {}", i18n::render(language, "task.default_location", &[])),
        ),
        13 => (title("kind.install"), format!("{name} → {first}")),
        14 => (title("kind.hermes_install"), wsl_core::hermes::DISTRO.into()),
        16 => (title("kind.compact"), name.to_owned()),
        _ => return None,
    })
}

#[derive(Clone, PartialEq)]
struct ManagementRequest {
    kind: i32,
    name: SharedString,
    first: SharedString,
    second: SharedString,
    third: SharedString,
}

impl ManagementRequest {
    fn references(&self, name: &str) -> bool {
        if name.is_empty() { return false; }
        let source = if matches!(self.kind, 8 | 14) { wsl_core::hermes::DISTRO } else { self.name.trim() };
        source.eq_ignore_ascii_case(name) || (matches!(self.kind, 11 | 12) && self.first.trim().eq_ignore_ascii_case(name))
    }

    fn description(&self) -> Option<(String, String)> {
        task_description(self.kind, self.name.as_str(), self.first.as_str(), self.second.as_str())
    }
}

fn update_queue_view(window: &Dashboard, queue: &queue::Queue) {
    let rows: Vec<_> = queue.entries.iter().skip(usize::from(window.get_queue_running())).filter_map(|entry| entry.request.description())
        .map(|(title, subject)| SharedString::from(format!("{title} · {subject}"))).collect();
    window.set_queued_tasks(slint::ModelRc::new(VecModel::from(rows)));
    window.set_queue_paused(queue.paused && !queue.entries.is_empty());
}

fn task_context(kind: i32, name: &str, first: &str, second: &str) -> serde_json::Value {
    let (instance, target, directory) = match kind {
        3 => (name, first, true),
        4 => (name, "", false),
        5 => ("", first, false),
        6 => (name, second, true),
        8 => ("Hermes-Agent", second, true),
        11 | 12 => (first, second, true),
        13 => (name, first, true),
        14 => (wsl_core::hermes::DISTRO, "", true),
        16 => (name, "", false),
        _ => ("", "", false),
    };
    serde_json::json!({"instance": instance, "target": target, "directory": directory})
}

fn update_task_view(folder: &Path, reply: slint::Weak<Dashboard>) {
    let result = journal::snapshot(folder);
    let _ = slint::invoke_from_event_loop(move || {
        let Some(window) = reply.upgrade() else { return };
        match result {
            Ok(entries) => {
                let rows: Vec<_> = entries.iter().map(|entry| {
                    let field = |key: &str| SharedString::from(entry[key].as_str().unwrap_or_default());
                    let scratch = if entry["scratch"]["handed_off"] == true {
                        i18n::t("task.scratch_kept", &[])
                    } else {
                        i18n::notice(entry["scratch_notice"].as_str().unwrap_or_default())
                    };
                    TaskRow {
                        id: field("id"), title: i18n::task_title(field("name").as_str()).into(), subject: i18n::task_subject(field("subject").as_str()).into(),
                        status: field("status"), detail: i18n::notice(field("message").as_str()).into(), scratch: scratch.into(),
                        can_check: !entry["context"].is_null(),
                    }                }).collect();
                window.set_task_records(slint::ModelRc::new(VecModel::from(rows)));
                window.set_task_history_error("".into());
            }
            Err(error) => window.set_task_history_error(i18n::notice(&error).into()),
        }
    });
}

fn run_management(kind: i32, name: &str, first: &str, second: &str, third: &str, task: &TaskReporter<'_>, data: &Path) -> Result<String, String> {
    if kind == 14 {
        let profile = proxy::Profile::load(data)?;
        let address = profile.hermes_proxy()?;
        return wsl_core::hermes::install(task, address.as_deref().map(|address| (address, profile.bypass.as_str())));
    }
    if kind == 13 {
        if wsl_core::distributions()?.iter().any(|row| row.name.eq_ignore_ascii_case(name)) {
            return Err(format!("「{name}」已注册，可在「我的发行版」打开。"));
        }
        task.phase("WSL 正在下载并注册发行版", true);
        // Surface the download/registration percentage while it runs instead of
        // a single static stage label. The reporter renders the numbers itself,
        // so only the raw percentage or byte count is passed along.
        wsl_core::install_online_cancellable(name, Some(first), &|sample| {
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
        }, &|| task.cancelled.load(Ordering::Acquire))?;
        task.phase("正在核对新发行版的注册信息", false);
        if wsl_core::distributions()?.iter().any(|row| row.name.eq_ignore_ascii_case(name)) {
            return Ok(format!("「{name}」已安装并注册。"));
        }
        return Err("安装命令已结束，暂时无法确认发行版是否已注册。".into());
    }
    let operation = match kind {
        0 => Management::ReadResources,
        1 => Management::Resources { cpu: first, memory: second, swap: third },
        2 => Management::DiskInfo { distro: name },
        3 => Management::Move { distro: name, destination: first },
        4 => Management::Resize { distro: name, size: first },
        5 => Management::Backup { distro: name, archive: first, level: second },
        6 => Management::Restore { distro: name, archive: first, destination: second, version: third },
        7 => Management::Ssh { distro: name, mode: first },
        8 => Management::Restore { distro: "Hermes-Agent", archive: first, destination: second, version: "2" },
        9 => Management::Hermes { distro: "Hermes-Agent" },
        10 => Management::VsCode { distro: name },
        15 => Management::VsCodeAt { distro: name, executable: first },
        11 => Management::Clone { source: name, name: first, destination: second },
        12 => Management::MigrateWsl1 { source: name, name: first, destination: second },
        16 => Management::Compact { distro: name },
        _ => return Err("不能识别此管理操作。".into()),
    };
    wsl_core::manage(operation, task)
}

/// Build the MCP client snippet for this executable.
///
/// Lifecycle tools are only offered when a distribution is named, matching the
/// server's own `--allow-lifecycle NAME` contract.
fn mcp_client_config(executable: &Path, distro: &str) -> String {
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

fn apply_language(ui: &Dashboard, index: i32) -> Result<&'static str, String> {
    let (locale, code) = match index {
        0 => ("", "zh"), 1 => ("en", "en"), 2 => ("ja", "ja"),
        _ => return Err("Invalid language selection.".into()),
    };
    slint::select_bundled_translation(locale).map_err(|error| error.to_string())?;
    // Keep the Rust-side message table in step with the interface language.
    i18n::set_language(index);
    ui.set_language_index(index);
    Ok(code)
}

fn write_text_atomic(path: &Path, content: &str) -> std::io::Result<()> {
    let folder = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    let mut file = tempfile::NamedTempFile::new_in(folder)?;
    file.write_all(content.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

fn wsl2_config_indices(cfg: &wsl_core::Wsl2Config) -> (i32, i32, i32, i32, i32) {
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

fn wsl2_advanced_from_indices(net: i32, dns: i32, fw: i32, reclaim: i32, sparse: i32) -> [&'static str; 5] {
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

fn save_language(path: &Path, code: &str) -> std::io::Result<()> {
    let folder = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    let mut file = tempfile::NamedTempFile::new_in(folder)?;
    writeln!(file, "{code}")?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

/// Render a byte count with a unit that keeps the number readable.
fn human_bytes(bytes: u64) -> String {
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

fn was_stopped(rows: &[Distribution], name: &str) -> bool {
    rows.iter().any(|row| row.name.eq_ignore_ascii_case(name) && row.running == Some(false))
}

fn finish_light(window: &Dashboard, refresh: bool) {
    window.set_light_busy(false);
    window.set_busy(window.get_management_active());
    if refresh { window.set_refresh_pending(true); }
    window.invoke_queue_wakeup();
}

fn can_run_light(window: &Dashboard, target: &str) -> bool {
    window.invoke_available(target.into())
}

fn resource_input(text: &str, key: &str) -> String {
    let Some(value) = text.lines().find_map(|line| line.split_once('=')
        .filter(|(k, _)| *k == key).map(|(_, v)| v.trim().to_ascii_uppercase())) else { return String::new() };
    if key == "processors" {
        return value.parse::<u32>().map(|n| n.to_string()).unwrap_or_default();
    }
    match wsl_core::resource_mib(&value) {
        Some(mb) if mb % 1024 == 0 => (mb / 1024).to_string(),
        Some(mb) => format!("{mb}MB"),
        None => String::new(),
    }
}

fn selected_index(names: &[SharedString], selected: &str) -> i32 {
    names.iter().position(|name| name.as_str() == selected).map_or(-1, |index| index as i32)
}

fn show_rows(ui: &Dashboard, all: &[Distribution]) {
    let names: Vec<slint::SharedString> = all.iter().map(|row| row.name.as_str().into()).collect();
    let selected = ui.get_management_name();
    let model = ui.get_management_names();
    if model.row_count() != names.len() || names.iter().enumerate().any(|(i, name)| model.row_data(i).as_ref() != Some(name)) {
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
    let rows: Vec<_> = all.iter().filter(|item| item.name.to_lowercase().contains(&query)).map(|item| {
        let probe = lookup(&item.name);
        let (os_id, pretty) = probe.clone().unwrap_or_else(|| (String::new(), String::new()));
        let icon_id = if os_id.is_empty() {
            guess_id_from_name(&item.name)
        } else {
            os_id.clone()
        };
        let (mark, tint) = palette_for(&icon_id);
        DistroRow {
            name: item.name.as_str().into(),
            badge: match item.version { Some(1) => "WSL 1", Some(2) => "WSL 2", _ => "WSL" }.into(),
            mark: mark.into(),
            tint: slint::Color::from_rgb_u8(tint.0, tint.1, tint.2),
            running: item.running == Some(true),
            state_known: item.running.is_some(),
            is_default: item.default,
            os_id: icon_id.clone().into(),
            os_pretty: pretty.into(),
            os_known: !os_id.is_empty(),
            storage_path: item.base_path.as_deref().map_or_else(String::new, wsl_core::display_windows_path).into(),
            disk_size: item.vhdx_bytes.map(human_bytes).unwrap_or_default().into(),
        }
    }).collect();
    ui.set_distro_count(all.len() as i32);
    ui.set_running_count(all.iter().filter(|item| item.running == Some(true)).count() as i32);
    ui.set_unknown_count(all.iter().filter(|item| item.running.is_none()).count() as i32);
    ui.set_distros(slint::ModelRc::new(VecModel::from(rows)));
}

/// Best-effort distro id when no probe is available.
fn guess_id_from_name(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    for key in ["ubuntu", "debian", "fedora", "arch", "alpine", "opensuse", "suse", "centos", "kali", "oracle", "rocky", "alma", "mint", "manjaro", "void", "gentoo", "nixos"] {
        if lower.contains(key) { return key.to_string(); }
    }
    "linux".into()
}

/// Map a distro id to its brand mark and tint color (RGB).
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

fn data_dir() -> PathBuf {
    writable_data_dir().0
}

fn writable_data_dir() -> (PathBuf, bool) {
    let executable = std::env::current_exe().ok().and_then(|path| path.parent().map(Path::to_owned));
    let writable = |folder: &Path| {
        fs::create_dir_all(folder).is_ok() && tempfile::NamedTempFile::new_in(folder).is_ok()
    };
    if let Some(folder) = executable.filter(|folder| {
        writable(folder) && fs::create_dir_all(folder.join("logs")).is_ok()
    }) {
        return (folder, false);
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).filter(|p| p.is_absolute()) {
        let folder = local.join("WSL-Desktop");
        if writable(&folder) && fs::create_dir_all(folder.join("logs")).is_ok() {
            return (folder, false);
        }
    }
    let temporary = std::env::temp_dir().join("WSL-Desktop");
    if writable(&temporary) && fs::create_dir_all(temporary.join("logs")).is_ok() {
        (temporary, true)
    } else {
        let _ = fs::create_dir_all(std::env::temp_dir().join("logs"));
        (std::env::temp_dir(), true)
    }
}

/// Read whether Windows is currently using a light or dark app theme.
/// Returns `None` when the value is missing or unreadable.
#[cfg(windows)]
const THEME_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";

#[cfg(windows)]
fn windows_prefers_dark() -> Option<bool> {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let key: Vec<u16> = THEME_KEY.encode_utf16().chain([0]).collect();
    let name: Vec<u16> = "AppsUseLightTheme".encode_utf16().chain([0]).collect();
    let mut value = 0u32;
    let mut bytes = size_of::<u32>() as u32;
    let code = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), RRF_RT_REG_DWORD,
            std::ptr::null_mut(), std::ptr::from_mut(&mut value).cast(), &mut bytes)
    };
    (code == 0 && bytes == size_of::<u32>() as u32).then_some(value == 0)
}

#[cfg(not(windows))]
fn windows_prefers_dark() -> Option<bool> { None }

/// Put UTF-16 text on the Windows clipboard.
#[cfg(windows)]
fn copy_to_clipboard(text: &str) -> Result<(), String> {
    #[link(name = "user32")]
    extern "system" {
        fn OpenClipboard(owner: *mut core::ffi::c_void) -> i32;
        fn EmptyClipboard() -> i32;
        fn CloseClipboard() -> i32;
        fn SetClipboardData(format: u32, memory: *mut core::ffi::c_void) -> *mut core::ffi::c_void;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalAlloc(flags: u32, bytes: usize) -> *mut core::ffi::c_void;
        fn GlobalLock(memory: *mut core::ffi::c_void) -> *mut core::ffi::c_void;
        fn GlobalUnlock(memory: *mut core::ffi::c_void) -> i32;
        fn GlobalFree(memory: *mut core::ffi::c_void) -> *mut core::ffi::c_void;
    }
    const GMEM_MOVEABLE: u32 = 0x0002;
    const CF_UNICODETEXT: u32 = 13;
    let mut units: Vec<u16> = text.encode_utf16().collect();
    units.push(0);
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 { return Err("剪贴板正被其他程序占用。".into()); }
        let result = (|| {
            if EmptyClipboard() == 0 { return Err("无法清空剪贴板。".into()); }
            let bytes = units.len() * 2;
            let memory = GlobalAlloc(GMEM_MOVEABLE, bytes);
            if memory.is_null() { return Err("无法分配剪贴板内存。".into()); }
            let target = GlobalLock(memory);
            if target.is_null() { GlobalFree(memory); return Err("无法写入剪贴板内存。".into()); }
            std::ptr::copy_nonoverlapping(units.as_ptr() as *const u8, target as *mut u8, bytes);
            GlobalUnlock(memory);
            // Ownership transfers to the system on success, so do not free here.
            if SetClipboardData(CF_UNICODETEXT, memory).is_null() {
                GlobalFree(memory);
                return Err("无法设置剪贴板内容。".into());
            }
            Ok::<(), String>(())
        })();
        CloseClipboard();
        result
    }
}

#[cfg(not(windows))]
fn copy_to_clipboard(_: &str) -> Result<(), String> { Err("仅支持 Windows。".into()) }

#[cfg(windows)]
fn watch_theme(ui: slint::Weak<Dashboard>) {
    use windows_sys::Win32::System::Registry::{
        RegOpenKeyExW, RegNotifyChangeKeyValue, RegCloseKey, HKEY_CURRENT_USER, KEY_NOTIFY,
        REG_NOTIFY_CHANGE_LAST_SET,
    };
    std::thread::spawn(move || {
        let path: Vec<u16> = THEME_KEY.encode_utf16().chain([0]).collect();
        let mut key = std::ptr::null_mut();
        // This thread owns the key and blocks until a registry value changes.
        unsafe {
            if RegOpenKeyExW(HKEY_CURRENT_USER, path.as_ptr(), 0, KEY_NOTIFY, &mut key) != 0 { return; }
            while RegNotifyChangeKeyValue(key, 0, REG_NOTIFY_CHANGE_LAST_SET, std::ptr::null_mut(), 0) == 0 {
                if ui.upgrade_in_event_loop(|window| {
                    if window.get_theme_mode() != "system" { return; }
                    if let Some(dark) = windows_prefers_dark() {
                        window.set_dark(dark);
                        apply_dark_titlebar(&window, dark);
                    }
                }).is_err() { break; }
            }
            RegCloseKey(key);
        }
    });
}

#[cfg(windows)]
fn window_handle(ui: &Dashboard) -> Option<windows_sys::Win32::Foundation::HWND> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    match ui.window().window_handle().window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get() as _),
        _ => None,
    }
}

#[cfg(windows)]
fn apply_dark_titlebar(ui: &Dashboard, dark: bool) {
    #[link(name = "dwmapi")]
    extern "system" {
        fn DwmSetWindowAttribute(hwnd: *mut core::ffi::c_void, attribute: u32, value: *const core::ffi::c_void, size: u32) -> i32;
    }
    let Some(hwnd) = window_handle(ui) else { return };
    let value: i32 = if dark { 1 } else { 0 };
    // 20 is the stable attribute id on Windows 11; 19 covers older builds.
    for attribute in [20u32, 19u32] {
        let result = unsafe {
            DwmSetWindowAttribute(hwnd, attribute, &value as *const i32 as *const core::ffi::c_void, 4)
        };
        if result == 0 { break; }
    }
}

#[cfg(not(windows))]
fn apply_dark_titlebar(_: &Dashboard, _: bool) {}

#[cfg(windows)]
fn window_is_attended(ui: &Dashboard) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, IsIconic};
    let Some(hwnd) = window_handle(ui) else { return false };
    unsafe { GetForegroundWindow() == hwnd && IsIconic(hwnd) == 0 }
}

#[cfg(not(windows))]
fn window_is_attended(_: &Dashboard) -> bool { true }

/// Log a one-off status line for the CLI self-check modes.
///
/// This used to write `logs/wsl-desktop.log` directly, which the UI never read,
/// so `--check-wsl` and `--check-catalog` results were invisible in the log
/// viewer. Route everything through the shared daily log instead.
fn append_log(folder: &Path, status: &str) {
    // `folder` is `<data>/logs`; the shared writer expects `<data>`.
    let data = folder.parent().unwrap_or(folder);
    if let Err(error) = logging::append(data, status) {
        // The log folder itself may be unwritable; fall back to the same file
        // the shared writer would have used so the reason is not lost.
        let fallback = folder.join("wsl-desktop.log");
        if let Ok(mut log) = OpenOptions::new().create(true).append(true).open(fallback) {
            let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
            let _ = writeln!(log, "{} [WARN] {status}\\n日志目录不可写：{error}", now.as_secs());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dashboard_keeps_feedback_and_defers_refresh_during_backup() {
        use slint::platform::{Platform, WindowAdapter, software_renderer::MinimalSoftwareWindow};
        struct Headless;
        impl Platform for Headless {
            fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
                Ok(MinimalSoftwareWindow::new(Default::default()))
            }
        }
        slint::platform::set_platform(Box::new(Headless)).unwrap();
        let ui = Dashboard::new().unwrap();
        ui.on_same_name(|left, right| left.eq_ignore_ascii_case(&right));
        ui.set_busy(true);
        ui.set_management_active(true);
        ui.set_active_kind(5);
        ui.set_active_source("Ubuntu".into());
        ui.set_active_target("Copy".into());
        assert!(!can_run_light(&ui, "ubuntu"));
        assert!(!can_run_light(&ui, "COPY"));
        assert!(can_run_light(&ui, "Debian"));
        ui.set_light_busy(true);
        assert!(!can_run_light(&ui, "Debian"));
        ui.set_home_notice_text(Feedback::key("proxy.saved", &[]).into());
        finish_light(&ui, true);
        assert!(ui.get_busy() && ui.get_refresh_pending());
        assert!(!ui.get_light_busy());
        ui.set_active_kind(4);
        assert!(!can_run_light(&ui, "Debian"));
        ui.set_language_index(1);
        assert!(ui.get_home_notice().contains("saved"));
        ui.set_language_index(2);
        assert!(ui.get_home_notice().contains("保存"));
        ui.set_language_index(0);
        assert!(ui.get_home_notice().contains("已保存"));
    }

    #[test]
    fn selection_survives_reordering_and_clears_on_removal() {
        let names = ["Ubuntu".into(), "Debian".into()];
        assert_eq!(selected_index(&names, ""), -1);
        assert_eq!(selected_index(&names, "Debian"), 1);
        assert_eq!(selected_index(&names[..1], "Debian"), -1);
        assert_eq!(selected_index(&names[1..], "Debian"), 0);
    }

    #[test]
    fn queued_references_cover_both_clone_ends_and_hermes() {
        let mut job = ManagementRequest { kind: 11, name: "ubuntu".into(), first: " Copy ".into(), second: "".into(), third: "".into() };
        assert!(job.references("Ubuntu") && job.references("copy"));
        assert!(!job.references("Debian"));
        job.kind = 5;
        assert!(!job.references("Copy"));
        job.kind = 14;
        assert!(job.references("Hermes-Agent"));
        job.kind = 16;
        job.name = "Debian".into();
        assert!(job.references("debian"));
    }

    #[test]
    fn wsl2_index_mapping_round_trips() {
        let cfg = wsl_core::Wsl2Config {
            networking_mode: Some("Mirrored".into()),
            dns_tunneling: Some("true".into()),
            firewall: Some("false".into()),
            auto_memory_reclaim: Some("gradual".into()),
            sparse_vhd: Some("true".into()),
            ..Default::default()
        };
        let (net, dns, fw, reclaim, sparse) = wsl2_config_indices(&cfg);
        assert_eq!((net, dns, fw, reclaim, sparse), (3, 2, 3, 3, 2));
        assert_eq!(wsl2_advanced_from_indices(net, dns, fw, reclaim, sparse), ["mirrored", "true", "false", "gradual", "true"]);
        assert_eq!(wsl2_advanced_from_indices(0, 1, 0, 4, 3), ["", "default", "", "dropcache", "false"]);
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

    #[test]
    fn mcp_config_omits_lifecycle_without_a_distro() {
        let config = mcp_client_config(Path::new(r"C:\Tools\WSL-Desktop.exe"), "");
        let parsed: serde_json::Value = serde_json::from_str(&config).unwrap();
        let server = &parsed["mcpServers"]["wsl-desktop"];
        assert_eq!(server["args"].as_array().unwrap().len(), 1);
        assert_eq!(server["args"][0], "--mcp");
        assert_eq!(server["command"], r"C:\Tools\WSL-Desktop.exe");
    }

    #[test]
    fn mcp_config_adds_lifecycle_for_a_named_distro() {
        let config = mcp_client_config(Path::new(r"C:\Tools\WSL-Desktop.exe"), "  Ubuntu-24.04  ");
        let parsed: serde_json::Value = serde_json::from_str(&config).unwrap();
        let args = parsed["mcpServers"]["wsl-desktop"]["args"].as_array().unwrap();
        assert_eq!(args.len(), 3);
        assert_eq!(args[1], "--allow-lifecycle");
        // The name is trimmed so the server receives exactly what it validates.
        assert_eq!(args[2], "Ubuntu-24.04");
    }
}




