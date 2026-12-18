use super::{with_ui_context, AppContext};
use crate::{
    i18n::Notice,
    logging, platform,
    ui_bind::{self, NoticeSlot},
};
use std::{fs, path::PathBuf, rc::Rc, sync::Arc, time::Duration};

pub fn wire(ctx: &Rc<AppContext>, language_file: PathBuf) -> slint::Timer {
    let Some(ui) = ctx.ui.upgrade() else {
        return slint::Timer::default();
    };

    {
        let ctx = Rc::clone(ctx);
        ui.on_set_language(move |index| {
            let Some(window) = ctx.ui.upgrade() else { return };
            let result = ui_bind::apply_language(&window, index)
                .and_then(|code| ui_bind::save_language(&language_file, code).map_err(|e| e.to_string()));
            window.set_language_error(result.err().unwrap_or_default().into());
            ctx.notices.lock().unwrap().reapply_all(&window);
            ui_bind::refresh_editor_options(
                &window,
                &ctx.detected_editors.borrow(),
                &ctx.prefs.borrow().editor_path,
            );
            window.invoke_refresh_tasks();
            if let Ok(settings) = logging::Settings::load(&ctx.data) {
                window.set_log_summary(settings.summary().into());
            }
            if let Some(Ok(queue)) = ctx.pending_queue.borrow().as_ref() {
                ui_bind::update_queue_view(&window, queue, ctx.queue_running.get());
            }
        });
    }

    {
        let ctx = Rc::clone(ctx);
        ui.on_set_theme(move |mode| {
            let Some(window) = ctx.ui.upgrade() else { return };
            let mode = mode.to_string();
            let dark = match mode.as_str() {
                "dark" => true,
                "light" => false,
                _ => platform::windows_prefers_dark().unwrap_or_else(|| window.get_dark()),
            };
            let normalised =
                if matches!(mode.as_str(), "dark" | "light") { mode.as_str() } else { "system" };
            window.set_dark(dark);
            window.set_theme_mode(normalised.into());
            platform::apply_dark_titlebar(&window, dark);
            let mut guard = ctx.prefs.borrow_mut();
            guard.theme = normalised.to_owned();
            if let Err(error) = guard.save(&ctx.preferences) {
                window.set_failed(true);
                ctx.set_notice(
                    &window,
                    NoticeSlot::Message,
                    Notice::key("theme.save_failed", &[("error", &error.to_string())]),
                );
            }
        });
    }

    {
        let ctx = Rc::clone(ctx);
        ui.on_check_wsl_environment(move || {
            let Some(window) = ctx.ui.upgrade() else { return };
            if window.get_wsl_diagnostic_busy() {
                return;
            }
            window.set_wsl_diagnostic_busy(true);
            std::thread::spawn(move || {
                let report = wsl_core::environment_report();
                with_ui_context(move |ctx, window| {
                    ctx.set_notice(
                        window,
                        NoticeSlot::WslDiagnostic,
                        Notice::Diagnostic(report.to_vec()),
                    );
                    window.set_wsl_diagnostic_busy(false);
                });
            });
        });
    }

    {
        let ctx = Rc::clone(ctx);
        ui.on_read_log_page(move |older| {
            let Some(window) = ctx.ui.upgrade() else { return };
            if window.get_log_view_busy() {
                return;
            }
            let (filename, end) = if older {
                if !window.get_log_view_has_older() {
                    return;
                }
                (window.get_log_view_title().to_string(), Some(ctx.log_view_offset.get()))
            } else {
                (String::new(), None)
            };
            window.set_log_view_busy(true);
            let data = ctx.data.clone();
            std::thread::spawn(move || {
                let result = logging::read_page(&data, &filename, end);
                with_ui_context(move |ctx, window| {
                    match result {
                        Ok(Some(page)) => {
                            window.set_log_view_title(page.filename.into());
                            ctx.clear_notice(window, NoticeSlot::LogEmpty);
                            window.set_log_view_text(page.text.into());
                            ctx.log_view_offset.set(page.offset);
                            window.set_log_view_has_older(page.has_older);
                        }
                        Ok(None) if older => window.set_log_view_has_older(false),
                        Ok(None) => {
                            window.set_log_view_title("".into());
                            window.set_log_view_text("".into());
                            ctx.set_notice(
                                window,
                                NoticeSlot::LogEmpty,
                                Notice::key("logs.empty", &[]),
                            );
                            window.set_log_view_has_older(false);
                        }
                        Err(error) => ctx.set_notice(window, NoticeSlot::Log, Notice::raw(&error)),
                    }
                    window.set_log_view_busy(false);
                });
            });
        });
    }

    let mcp_exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("WSL-Desktop.exe"));
    ui.set_mcp_config(ui_bind::mcp_client_config(&mcp_exe, ui.get_mcp_distro().trim()).into());
    {
        let ctx = Rc::clone(ctx);
        ui.on_copy_mcp_config(move |text| {
            let Some(window) = ctx.ui.upgrade() else { return };
            match platform::copy_to_clipboard(text.as_str()) {
                Ok(()) => ctx.set_notice(&window, NoticeSlot::Mcp, Notice::key("mcp.copied", &[])),
                Err(error) => ctx.set_notice(
                    &window,
                    NoticeSlot::Mcp,
                    Notice::key("mcp.copy_failed", &[("error", &error)]),
                ),
            }
        });
    }
    {
        let weak = ctx.ui.clone();
        ui.on_mcp_distro_changed(move |_| {
            if let Some(window) = weak.upgrade() {
                let config = ui_bind::mcp_client_config(&mcp_exe, window.get_mcp_distro().trim());
                window.set_mcp_config(config.into());
            }
        });
    }

    {
        let ctx = Rc::clone(ctx);
        ui.on_open_logs(move || {
            let Some(window) = ctx.ui.upgrade() else { return };
            let log_dir = PathBuf::from(window.get_log_path().as_str());
            let result = fs::create_dir_all(&log_dir).and_then(|_| {
                std::process::Command::new(wsl_core::system_program("explorer.exe"))
                    .arg(&log_dir)
                    .spawn()
            });
            if let Err(error) = result {
                ctx.set_notice(
                    &window,
                    NoticeSlot::Log,
                    Notice::key("logs.open_failed", &[("error", &error.to_string())]),
                );
            }
        });
    }

    {
        let ctx = Rc::clone(ctx);
        ui.on_save_logs(move |folder, retention, interval, max_mib, level, copy_history| {
            let Some(window) = ctx.ui.upgrade() else { return };
            if window.get_log_busy() {
                return;
            }
            window.set_log_busy(true);
            let data = ctx.data.clone();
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
                with_ui_context(move |ctx, window| {
                    window.set_log_busy(false);
                    match result {
                        Ok((settings, history)) => {
                            ui_bind::apply_log_settings(window, &settings, true);
                            window.set_copy_log_history(false);
                            let notice = match history {
                                Some(count) => Notice::key(
                                    "logs.history_copied",
                                    &[
                                        ("copied", &count.copied.to_string()),
                                        ("skipped", &count.skipped.to_string()),
                                        ("failed", &count.failed.to_string()),
                                    ],
                                ),
                                None => Notice::key("logs.saved", &[]),
                            };
                            ctx.set_notice(window, NoticeSlot::Log, notice);
                        }
                        Err(error) => ctx.set_notice(window, NoticeSlot::Log, Notice::raw(&error)),
                    }
                });
            });
        });
    }

    {
        let ctx = Rc::clone(ctx);
        ui.on_cleanup_logs(move || {
            let Some(window) = ctx.ui.upgrade() else { return };
            if window.get_log_busy() {
                return;
            }
            window.set_log_busy(true);
            ui_bind::check_logs(
                ctx.data.clone(),
                ctx.ui.clone(),
                Arc::clone(&ctx.notices),
                true,
            );
        });
    }

    let automatic_cleanup = slint::Timer::default();
    let timer_ui = ctx.ui.clone();
    let timer_data = ctx.data.clone();
    let timer_notices = Arc::clone(&ctx.notices);
    automatic_cleanup.start(slint::TimerMode::Repeated, Duration::from_secs(3600), move || {
        ui_bind::check_logs(
            timer_data.clone(),
            timer_ui.clone(),
            Arc::clone(&timer_notices),
            false,
        );
    });
    automatic_cleanup
}
