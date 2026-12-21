use super::{with_ui_context, AppContext};
use crate::{
    hermes_dashboard,
    i18n::Notice,
    logging, platform,
    ui_bind::{self, NoticeSlot},
    AppState,
};
use slint::{ComponentHandle, Model};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};
use wsl_core::Action;

pub fn wire(ctx: &Rc<AppContext>) -> slint::Timer {
    let Some(ui) = ctx.ui.upgrade() else {
        return slint::Timer::default();
    };

    let run: super::RunActionFn = {
        let ctx = Rc::clone(ctx);
        Rc::new(move |action: Option<(String, Action)>, automatic: bool| {
            let Some(window) = ctx.ui.upgrade() else { return };
            let app = window.global::<AppState>();
            let is_shutdown = matches!(action, Some((_, Action::Shutdown)));
            if is_shutdown
                && (app.get_busy()
                    || app.get_light_busy()
                    || app.get_hermes_busy()
                    || window.get_queued_tasks().row_count() != 0)
            {
                return;
            }
            if app.get_busy() {
                if action.is_none() && !automatic {
                    ctx.refresh_pending.set(true);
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
            app.set_light_busy(true);
            app.set_busy(true);
            if !automatic {
                window.set_home_loading(true);
                ctx.clear_notice(&window, NoticeSlot::Home);
                window.set_failed(false);
                ctx.set_notice(&window, NoticeSlot::Message, Notice::raw("正在与 WSL 通信…"));
            }

            let log = ctx.data.clone();
            let session = Arc::clone(&ctx.dashboard_session);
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
                let fallback = if result.as_ref().is_err_and(|e| e.contains("/E_ACCESSDENIED")) {
                    wsl_core::registered_only().ok().filter(|rows| !rows.is_empty())
                } else {
                    None
                };
                let warnings = result.as_ref().ok().or(fallback.as_ref())
                    .map(|rows| crate::disk_warnings(rows)).unwrap_or_default();
                let status = match (&result, &action_error) {
                    (_, Some(_)) => "发行版操作失败",
                    (Err(_), _) => "发行版查询失败",
                    (Ok(_), _) if !warnings.is_empty() => "发行版虚拟磁盘不可用",
                    (Ok(_), _) => "发行版状态已刷新",
                };
                if !automatic || result.is_err() {
                    if let Err(error) = logging::append(&log, status) {
                        platform::append_log(&log.join("logs"), &error);
                    }
                }
                for warning in &warnings {
                    let _ = logging::append_level(&log, logging::Level::Warn, &warning.render_current());
                }
                if fallback.is_some() {
                    if let Err(error) = &result {
                        let _ = logging::append_level(&log, logging::Level::Warn, error);
                    }
                }
                with_ui_context(move |ctx, window| {
                    let systems = ctx.systems.lock().unwrap();
                    let mut notices = ctx.notices.lock().unwrap();
                    ui_bind::apply_refresh_result(
                        window,
                        &ctx.current_rows,
                        &ctx.distro_model,
                        &ctx.rows_initialized,
                        &systems,
                        result,
                        action_error,
                        fallback,
                        warnings,
                        &mut notices,
                    );
                    drop(notices);
                    drop(systems);
                    if is_shutdown {
                        window.set_panel_port("".into());
                    }
                    ctx.wakeup_queue(window);
                });
            });
        })
    };
    ctx.set_run_action(run);

    {
        let ctx = Rc::clone(ctx);
        ui.on_query_changed(move |_| {
            let Some(window) = ctx.ui.upgrade() else { return };
            ui_bind::show_rows(
                &window,
                &ctx.distro_model,
                &ctx.current_rows.lock().unwrap(),
                &ctx.systems.lock().unwrap(),
            );
        });
    }

    {
        let ctx = Rc::clone(ctx);
        ui.on_refresh(move || ctx.run_action(None, false));
    }
    {
        let ctx = Rc::clone(ctx);
        ui.on_terminal(move |name| ctx.run_action(Some((name.to_string(), Action::OpenTerminal)), false));
    }
    {
        let ctx = Rc::clone(ctx);
        ui.on_stop(move |name| ctx.run_action(Some((name.to_string(), Action::Stop)), false));
    }
    {
        let ctx = Rc::clone(ctx);
        ui.on_start(move |name| ctx.run_action(Some((name.to_string(), Action::Start)), false));
    }
    {
        let ctx = Rc::clone(ctx);
        ui.on_shutdown(move || ctx.run_action(Some((String::new(), Action::Shutdown)), false));
    }
    {
        let ctx = Rc::clone(ctx);
        ui.on_restart(move |name| ctx.run_action(Some((name.to_string(), Action::Restart)), false));
    }
    {
        let ctx = Rc::clone(ctx);
        ui.on_return_to_instances(move || {
            if let Some(window) = ctx.ui.upgrade() {
                window.set_page(0);
            }
            ctx.run_action(None, false);
        });
    }

    {
        let ctx = Rc::clone(ctx);
        ui.on_open_files_at(move |name, path| {
            let Some(window) = ctx.ui.upgrade() else { return };
            if !ui_bind::can_run_light(&window, &name) {
                return;
            }
            let app = window.global::<AppState>();
            app.set_light_busy(true);
            app.set_busy(true);
            window.set_home_error(false);
            ctx.set_notice(&window, NoticeSlot::Home, Notice::key("manage.working", &[]));
            let stopped = ui_bind::was_stopped(&ctx.current_rows.lock().unwrap(), &name);
            let (name, path) = (name.to_string(), path.to_string());
            std::thread::spawn(move || {
                let result = wsl_core::open_files_at(&name, &path);
                with_ui_context(move |ctx, window| {
                    let refresh = stopped && result.is_ok();
                    window.set_home_error(result.is_err());
                    ctx.set_notice(
                        window,
                        NoticeSlot::Home,
                        result.err().map(|e| Notice::raw(&e)).unwrap_or_default(),
                    );
                    ctx.finish_light(window, refresh);
                });
            });
        });
    }

    {
        let ctx = Rc::clone(ctx);
        ui.on_probe_system(move |name| {
            let Some(window) = ctx.ui.upgrade() else { return };
            if !ui_bind::can_run_light(&window, &name) {
                return;
            }
            let app = window.global::<AppState>();
            app.set_light_busy(true);
            app.set_busy(true);
            let target = name.to_string();
            let was_stopped = ui_bind::was_stopped(&ctx.current_rows.lock().unwrap(), &target);
            window.set_home_error(false);
            ctx.set_notice(
                &window,
                NoticeSlot::Home,
                Notice::key(
                    if was_stopped { "probe.starting" } else { "probe.reading" },
                    &[("target", &target)],
                ),
            );
            std::thread::spawn(move || {
                let result = wsl_core::probe_system(&target);
                with_ui_context(move |ctx, window| {
                    let refresh = was_stopped && result.is_ok();
                    match result {
                        Ok(info) => {
                            let mut map = ctx.systems.lock().unwrap();
                            map.insert(target.to_ascii_lowercase(), info.clone());
                            ctx.set_notice(
                                window,
                                NoticeSlot::Home,
                                Notice::key(
                                    "probe.recognized",
                                    &[("target", &target), ("name", info.pretty_name.as_str())],
                                ),
                            );
                            ui_bind::show_rows(
                                window,
                                &ctx.distro_model,
                                &ctx.current_rows.lock().unwrap(),
                                &map,
                            );
                        }
                        Err(error) => {
                            window.set_home_error(true);
                            ctx.set_notice(
                                window,
                                NoticeSlot::Home,
                                Notice::error("probe.failed", &error),
                            );
                        }
                    }
                    ctx.finish_light(window, refresh);
                });
            });
        });
    }

    {
        let ctx = Rc::clone(ctx);
        ui.on_make_default(move |name| {
            let Some(window) = ctx.ui.upgrade() else { return };
            let target = name.to_string();
            ctx.run_advanced(
                &window,
                &name,
                true,
                move || {
                    wsl_core::set_default(&target)?;
                    Ok(Notice::key("distro.made_default", &[("target", &target)]))
                },
                |_| {},
            );
        });
    }

    {
        let ctx = Rc::clone(ctx);
        ui.on_read_default_user(move |name| {
            let Some(window) = ctx.ui.upgrade() else { return };
            let target = name.to_string();
            let weak = ctx.ui.clone();
            let stopped = ui_bind::was_stopped(&ctx.current_rows.lock().unwrap(), &name);
            ctx.run_advanced(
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
                        Some(user) => Notice::key("user.current", &[("target", &target), ("user", &user)]),
                        None => Notice::key("user.unknown", &[("target", &target)]),
                    })
                },
                |_| {},
            );
        });
    }

    {
        let ctx = Rc::clone(ctx);
        ui.on_save_default_user(move |name, user| {
            let Some(window) = ctx.ui.upgrade() else { return };
            let target = name.to_string();
            let user = user.to_string();
            let stopped = ui_bind::was_stopped(&ctx.current_rows.lock().unwrap(), &name);
            ctx.run_advanced(
                &window,
                &name,
                stopped,
                move || {
                    wsl_core::set_default_user(&target, &user)?;
                    Ok(Notice::key("user.saved", &[("target", &target), ("user", user.trim())]))
                },
                |_| {},
            );
        });
    }

    {
        let ctx = Rc::clone(ctx);
        ui.on_unregister_distro(move |name, confirmation| {
            let Some(window) = ctx.ui.upgrade() else { return };
            let target = name.to_string();
            if !ui_bind::can_run_light(&window, &name) {
                return;
            }
            ctx.ensure_queue();
            match ctx.pending_queue.borrow().as_ref() {
                Some(Ok(queue)) if !queue.entries.iter().any(|entry| entry.request.references(&target)) => {}
                Some(Ok(_)) => {
                    ctx.set_notice(
                        &window,
                        NoticeSlot::Advanced,
                        Notice::raw("请先完成或移除涉及该发行版的队列任务。"),
                    );
                    return;
                }
                Some(Err(error)) => {
                    ctx.set_notice(&window, NoticeSlot::Advanced, Notice::raw(error));
                    return;
                }
                None => {}
            }
            *ctx.unregistering.borrow_mut() = target.clone();
            let confirmation = confirmation.to_string();
            ctx.run_advanced(
                &window,
                &name,
                true,
                move || {
                    wsl_core::unregister(&target, &confirmation)?;
                    Ok(Notice::key("distro.unregistered", &[("target", &target)]))
                },
                |window| {
                    window.set_advanced_distro("".into());
                },
            );
        });
    }

    const ATTENDED_INTERVAL: Duration = Duration::from_secs(30);
    const IDLE_INTERVAL: Duration = Duration::from_secs(300);
    let automatic_refresh = slint::Timer::default();
    let timer_ctx = Rc::clone(ctx);
    let last_automatic = Rc::new(RefCell::new(Instant::now()));
    let was_attended = Rc::new(Cell::new(true));
    automatic_refresh.start(slint::TimerMode::Repeated, Duration::from_secs(5), move || {
        let Some(window) = timer_ctx.ui.upgrade() else { return };
        let app = window.global::<AppState>();
        if !app.get_hermes_busy()
            && !window.get_panel_port().is_empty()
            && hermes_dashboard::active_port(&timer_ctx.dashboard_session).is_empty()
        {
            window.set_panel_port("".into());
            timer_ctx.set_notice(&window, NoticeSlot::Hermes, Notice::raw("配置面板已停止。"));
        }
        let attended = platform::window_is_attended(&window);
        if attended && !was_attended.get() {
            *last_automatic.borrow_mut() = Instant::now()
                .checked_sub(ATTENDED_INTERVAL)
                .unwrap_or_else(Instant::now);
        }
        was_attended.set(attended);
        let interval = if attended { ATTENDED_INTERVAL } else { IDLE_INTERVAL };
        if last_automatic.borrow().elapsed() < interval {
            return;
        }
        if window.get_failed() || !window.get_pending_stop().is_empty() {
            return;
        }
        *last_automatic.borrow_mut() = Instant::now();
        timer_ctx.run_action(None, true);
    });
    automatic_refresh
}
