use super::{with_ui_context, AppContext};
use crate::{
    hermes_dashboard,
    i18n::Notice,
    platform,
    task_op::{wsl2_advanced_from_indices, wsl2_config_indices, ManagementRequest, TaskOp},
    ui_bind::{self, NoticeSlot},
    AppState,
};
use slint::ComponentHandle;
use std::{path::Path, rc::Rc, sync::Arc};
use wsl_core::{CancelToken, Management, TaskReporter};

pub fn wire(ctx: &Rc<AppContext>) {
    let Some(ui) = ctx.ui.upgrade() else { return };

    {
        let ctx = Rc::clone(ctx);
        ui.on_manage(move |kind, name, first, second, third| {
            if let Some(op) = TaskOp::from_kind(kind) {
                ctx.submit_task(ManagementRequest { op, name, first, second, third });
            }
        });
    }

    #[cfg(windows)]
    {
        let ctx = Rc::clone(ctx);
        ui.on_pick_path(move |kind, value| {
            let Some(window) = ctx.ui.upgrade() else { return };
            let app = window.global::<AppState>();
            if (app.get_busy() && !app.get_management_active()) || app.get_path_dialog_open() {
                return;
            }
            app.set_path_dialog_open(true);
            std::thread::spawn(move || {
                let result = platform::pick_path(kind, Path::new(value.as_str()));
                with_ui_context(move |_ctx, window| {
                    window.global::<AppState>().set_path_dialog_open(false);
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

    {
        let ctx = Rc::clone(ctx);
        ui.on_read_wsl2_advanced(move || {
            let Some(window) = ctx.ui.upgrade() else { return };
            if !ui_bind::can_run_light(&window, "") {
                ctx.set_notice(
                    &window,
                    NoticeSlot::Light,
                    Notice::raw("已有任务正在运行，请完成后重试。"),
                );
                return;
            }
            let app = window.global::<AppState>();
            app.set_light_busy(true);
            app.set_busy(true);
            ctx.set_notice(&window, NoticeSlot::Light, Notice::key("manage.working", &[]));
            std::thread::spawn(move || {
                let parsed = wsl_core::read_wsl2_config();
                with_ui_context(move |ctx, window| {
                    match parsed {
                        Ok(cfg) => {
                            let (net, dns, fw, reclaim, sparse) = wsl2_config_indices(&cfg);
                            window.set_wsl2_networking_index(net);
                            window.set_wsl2_dns_index(dns);
                            window.set_wsl2_firewall_index(fw);
                            window.set_wsl2_reclaim_index(reclaim);
                            window.set_wsl2_sparse_index(sparse);
                            let summary = wsl_core::format_wsl2_advanced(&cfg);
                            ctx.set_notice(window, NoticeSlot::Light, Notice::raw(&summary));
                        }
                        Err(error) => {
                            ctx.set_notice(window, NoticeSlot::Light, Notice::raw(&error));
                        }
                    }
                    ctx.finish_light(window, false);
                });
            });
        });
    }

    {
        let ctx = Rc::clone(ctx);
        ui.on_save_wsl2_advanced(move |net, dns, fw, reclaim, sparse| {
            let Some(window) = ctx.ui.upgrade() else { return };
            if !ui_bind::can_run_light(&window, "") {
                ctx.set_notice(
                    &window,
                    NoticeSlot::Light,
                    Notice::raw("已有任务正在运行，请完成后重试。"),
                );
                return;
            }
            let app = window.global::<AppState>();
            app.set_light_busy(true);
            app.set_busy(true);
            ctx.set_notice(&window, NoticeSlot::Light, Notice::key("manage.working", &[]));
            std::thread::spawn(move || {
                let [networking_mode, dns_tunneling, firewall, auto_memory_reclaim, sparse_vhd] =
                    wsl2_advanced_from_indices(net, dns, fw, reclaim, sparse);
                let cancel = CancelToken::new();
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
                with_ui_context(move |ctx, window| {
                    let text = result.unwrap_or_else(|error| error);
                    ctx.set_notice(window, NoticeSlot::Light, Notice::raw(&text));
                    ctx.finish_light(window, false);
                });
            });
        });
    }

    {
        let ctx = Rc::clone(ctx);
        ui.on_hermes_action(move |action| {
            let Some(window) = ctx.ui.upgrade() else { return };
            let app = window.global::<AppState>();
            // Stopping the local HTTP dashboard process does not touch WSL and must
            // work even during background refresh or disk resize operations.
            if action == 2 {
                if app.get_hermes_busy() {
                    return;
                }
            } else if app.get_hermes_busy()
                || !ui_bind::can_run_light(&window, wsl_core::hermes::DISTRO)
            {
                return;
            }
            let stopped =
                ui_bind::was_stopped(&ctx.current_rows.lock().unwrap(), wsl_core::hermes::DISTRO);
            app.set_hermes_busy(true);
            ctx.set_notice(
                &window,
                NoticeSlot::Hermes,
                match action {
                    0 => Notice::key("hermes.checking", &[]),
                    2 => Notice::key("hermes.stopping_panel", &[]),
                    _ => Notice::key("hermes.starting_panel", &[]),
                },
            );
            let session = Arc::clone(&ctx.dashboard_session);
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
                with_ui_context(move |ctx, window| {
                    window.global::<AppState>().set_hermes_busy(false);
                    window.set_panel_port(port.into());
                    if stopped && action != 2 && result.is_ok() {
                        ctx.refresh_pending.set(true);
                    }
                    ctx.wakeup_queue(window);
                    let source = result.unwrap_or_else(|error| error);
                    ctx.set_notice(window, NoticeSlot::Hermes, Notice::raw(&source));
                });
            });
        });
    }

    {
        let ctx = Rc::clone(ctx);
        ui.on_select_editor_option(move |index| {
            let Some(window) = ctx.ui.upgrade() else { return };
            let detected = ctx.detected_editors.borrow();
            let (new_path, notice) = if index == 0 {
                (String::new(), Notice::key("editor.reset_auto", &[]))
            } else if let Some(editor) = index
                .checked_sub(1)
                .and_then(|i| usize::try_from(i).ok())
                .and_then(|i| detected.get(i))
            {
                (
                    editor.path.to_string_lossy().into_owned(),
                    Notice::key("editor.default_saved", &[("editor", editor.name)]),
                )
            } else {
                return;
            };
            let mut prefs = ctx.prefs.borrow_mut();
            prefs.editor_path = new_path.clone();
            let save_result = prefs.save(&ctx.preferences);
            drop(prefs);
            window.set_vscode_path(new_path.as_str().into());
            ui_bind::refresh_editor_options(&window, &detected, &new_path);
            let notice = match save_result {
                Ok(()) => notice,
                Err(error) => Notice::raw(&error.to_string()),
            };
            ctx.set_notice(&window, NoticeSlot::Light, notice);
        });
    }

    {
        let ctx = Rc::clone(ctx);
        ui.on_save_editor_path(move |path| {
            let Some(window) = ctx.ui.upgrade() else { return };
            let trimmed = path.trim();
            let detected = ctx.detected_editors.borrow();
            if trimmed.is_empty() {
                let mut prefs = ctx.prefs.borrow_mut();
                prefs.editor_path.clear();
                let save_result = prefs.save(&ctx.preferences);
                drop(prefs);
                window.set_vscode_path("".into());
                ui_bind::refresh_editor_options(&window, &detected, "");
                let notice = match save_result {
                    Ok(()) => Notice::key("editor.reset_auto", &[]),
                    Err(error) => Notice::raw(&error.to_string()),
                };
                ctx.set_notice(&window, NoticeSlot::Light, notice);
                return;
            }
            let candidate = Path::new(trimmed);
            let Some(label) = candidate.is_file().then(|| wsl_core::editor_display_name(candidate)).flatten()
            else {
                ctx.set_notice(&window, NoticeSlot::Light, Notice::key("editor.invalid", &[]));
                return;
            };
            let mut prefs = ctx.prefs.borrow_mut();
            prefs.editor_path = trimmed.to_owned();
            let save_result = prefs.save(&ctx.preferences);
            drop(prefs);
            window.set_vscode_path(trimmed.into());
            ui_bind::refresh_editor_options(&window, &detected, trimmed);
            let notice = match save_result {
                Ok(()) => Notice::key("editor.default_saved", &[("editor", label)]),
                Err(error) => Notice::raw(&error.to_string()),
            };
            ctx.set_notice(&window, NoticeSlot::Light, notice);
        });
    }

    {
        let ctx = Rc::clone(ctx);
        ui.on_open_preferred_editor(move |distro| {
            let preferred = ctx.prefs.borrow().editor_path.clone();
            ctx.submit_task(ui_bind::build_editor_request(distro, &preferred));
        });
    }
}
