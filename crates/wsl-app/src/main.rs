#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use controllers::AppContext;
use i18n::Notice;
use prefs::AppPrefs;
use slint::{ComponentHandle, ModelRc};
use std::fs;
use ui_bind::NoticeSlot;

slint::include_modules!();

fn disk_warnings(rows: &[wsl_core::Distribution]) -> Vec<Notice> {
    rows.iter().filter(|row| row.vhdx_bytes.unwrap_or(0) == 0).filter_map(|row| {
        let path = row.vhdx_path()?;
        Some(Notice::key("distro.disk_unavailable", &[
            ("name", &row.name), ("path", &path.to_string_lossy()),
        ]))
    }).collect()
}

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
            Ok(rows) => platform::append_log(
                &log_dir,
                &format!("在线目录验证通过，共 {} 个发行版", rows.len()),
            ),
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
                let warnings = disk_warnings(&rows);
                if !warnings.is_empty() {
                    platform::append_log(&log_dir, &Notice::Composite(warnings).render_current());
                    std::process::exit(1);
                }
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
    ui.global::<AppState>().on_same_name(|left, right| left.eq_ignore_ascii_case(&right));
    ui.set_app_version(env!("CARGO_PKG_VERSION").into());

    let (data, temporary_data) = platform::writable_data_dir();
    if temporary_data {
        ui.set_temporary_data_path(data.to_string_lossy().as_ref().into());
    }
    let log_dir = data.join("logs");
    ui.set_log_path(log_dir.to_string_lossy().as_ref().into());
    ui.set_log_folder(ui.get_log_path());

    let preferences = data.join("settings.toml");
    let app_prefs = AppPrefs::load(&preferences);
    let initial_dark = match app_prefs.theme.as_str() {
        "dark" => true,
        "light" => false,
        _ => platform::windows_prefers_dark().unwrap_or(false),
    };
    ui.set_dark(initial_dark);
    ui.set_theme_mode(app_prefs.theme.as_str().into());
    ui.set_vscode_path(app_prefs.editor_path.as_str().into());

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

    // Never start background jobs, open the queue or query WSL before consent.
    #[cfg(windows)]
    if !permissions::prepare(&ui)? {
        return Ok(());
    }

    let ctx = AppContext::new(&ui, data.clone(), preferences, app_prefs);
    controllers::install_ui_context(&ctx);
    ui.set_distros(ModelRc::from(ctx.distro_model.clone()));
    ui_bind::refresh_editor_options(&ui, &[], &ctx.prefs.borrow().editor_path);

    let _refresh_timer = controllers::instances::wire(&ctx);
    controllers::tasks::wire(&ctx);
    controllers::management::wire(&ctx);
    let _cleanup_timer = controllers::settings::wire(&ctx, language_file);
    controllers::network::wire(&ctx);

    ui.show()?;
    platform::apply_dark_titlebar(&ui, ui.get_dark());
    #[cfg(windows)]
    platform::watch_theme(ui.as_weak());

    // Consolidated background startup: keep file I/O, editor detection, logging cleanup,
    // DPAPI proxy decryption, journal snapshot, and queue recovery off the window-creation path.
    {
        let startup_data = data;
        std::thread::spawn(move || {
            let editors = wsl_core::detected_editors();
            let log_result = logging::cleanup(&startup_data, false)
                .map(|(settings, _)| settings)
                .or_else(|_| logging::Settings::load(&startup_data));
            let proxy_result = proxy::Profile::load(&startup_data);
            let tasks_result = journal::snapshot(&startup_data);
            let queue_result = queue::Queue::open(&startup_data).and_then(|mut queue| {
                queue.discard_dispatched(&journal::recorded(&startup_data)?)?;
                Ok(queue)
            });

            controllers::with_ui_context(move |startup_ctx, window| {
                *startup_ctx.detected_editors.borrow_mut() = editors;
                ui_bind::refresh_editor_options(
                    window,
                    &startup_ctx.detected_editors.borrow(),
                    &startup_ctx.prefs.borrow().editor_path,
                );

                match log_result {
                    Ok(settings) => ui_bind::apply_log_settings(window, &settings, true),
                    Err(error) => {
                        startup_ctx.set_notice(window, NoticeSlot::Log, Notice::raw(&error))
                    }
                }

                if !startup_ctx.user_touched_proxy.get() {
                    match proxy_result {
                        Ok(profile) => {
                            window.set_proxy_mode(profile.mode);
                            window.set_proxy_address(profile.address.into());
                            window.set_proxy_username(profile.username.into());
                            window.set_proxy_password(profile.password.into());
                            window.set_proxy_bypass(profile.bypass.into());
                            window.set_proxy_test_url(profile.test_url.into());
                        }
                        Err(error) => startup_ctx.set_notice(
                            window,
                            NoticeSlot::Proxy,
                            Notice::key("proxy.read_failed", &[("error", &error)]),
                        ),
                    }
                }

                ui_bind::apply_task_records(window, tasks_result);

                let mut pending = startup_ctx.pending_queue.borrow_mut();
                if pending.is_none() {
                    *pending = Some(queue_result);
                }
                match pending.as_ref() {
                    Some(Ok(queue)) => ui_bind::update_queue_view(
                        window,
                        queue,
                        startup_ctx.queue_running.get(),
                    ),
                    Some(Err(error)) => {
                        window.global::<AppState>().set_queue_paused(true);
                        startup_ctx.set_notice(window, NoticeSlot::Queue, Notice::raw(error));
                    }
                    None => {}
                }
                drop(pending);
                startup_ctx.schedule_queue();
            });
        });
    }

    ctx.run_action(None, false);
    let result = ui.run();
    controllers::clear_ui_context();
    result
}

mod controllers;
#[cfg(windows)]
mod permissions;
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
    use std::{
        cell::{Cell, RefCell},
        path::Path,
        rc::Rc,
    };

    #[test]
    fn disk_checks_distinguish_missing_storage_from_unknown_metadata() {
        let mut row = wsl_core::Distribution {
            name: "Study".into(), version: Some(2), running: Some(false),
            default: false, base_path: Some("E:/WSL/Study".into()), vhd_file_name: None,
            vhdx_bytes: None, vhdx_allocated_bytes: None,
        };
        let warnings = || disk_warnings(std::slice::from_ref(&row));
        for lang in 0..3 {
            let text = warnings()[0].render(lang);
            assert!(text.contains("Study") && text.contains("ext4.vhdx"));
        }
        row.vhd_file_name = Some("custom.vhdx".into());
        row.vhdx_bytes = Some(0);
        assert!(disk_warnings(std::slice::from_ref(&row))[0].render(1).contains("custom.vhdx"));
        row.vhdx_bytes = Some(8192);
        assert!(disk_warnings(std::slice::from_ref(&row)).is_empty());
        row.vhdx_bytes = None;
        row.version = Some(1);
        assert!(disk_warnings(std::slice::from_ref(&row)).is_empty());
        row.version = Some(2);
        row.base_path = None;
        assert!(disk_warnings(&[row]).is_empty());
    }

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
        let app = ui.global::<AppState>();
        app.on_same_name(|left, right| left.eq_ignore_ascii_case(&right));

        // 1. Busy/available guard checks with strongly typed TaskKind.
        app.set_busy(true);
        app.set_management_active(true);
        app.set_active_kind(TaskKind::Backup);
        app.set_active_source("Ubuntu".into());
        app.set_active_target("Copy".into());
        assert!(!ui_bind::can_run_light(&ui, "ubuntu"));
        assert!(!ui_bind::can_run_light(&ui, "COPY"));
        assert!(ui_bind::can_run_light(&ui, "Debian"));
        app.set_light_busy(true);
        assert!(!ui_bind::can_run_light(&ui, "Debian"));

        let notices = RefCell::new(ui_bind::NoticeStore::default());
        notices.borrow_mut().set(&ui, NoticeSlot::Home, Notice::key("proxy.saved", &[]));
        let refresh_pending = Cell::new(false);
        controllers::finish_light_state(&ui, &refresh_pending, true);
        assert!(app.get_busy() && refresh_pending.get());
        assert!(!app.get_light_busy());
        app.set_active_kind(TaskKind::Resize);
        assert!(!ui_bind::can_run_light(&ui, "Debian"));

        // 2. StableComboBox indices & lazy Notice re-rendering survive language switches.
        ui.set_wsl2_networking_index(3);
        ui.set_wsl2_reclaim_index(4);
        ui.set_proxy_mode(2);
        ui.set_page(3);
        ui_bind::apply_language(&ui, 1).unwrap();
        notices.borrow_mut().reapply_all(&ui);
        assert!(ui.get_home_notice().contains("saved"));
        assert_eq!(ui.get_wsl2_networking_index(), 3);
        assert_eq!(ui.get_wsl2_reclaim_index(), 4);
        assert_eq!(ui.get_proxy_mode(), 2);

        ui_bind::apply_language(&ui, 2).unwrap();
        notices.borrow_mut().reapply_all(&ui);
        assert!(ui.get_home_notice().contains("保存"));
        assert_eq!(ui.get_wsl2_networking_index(), 3);
        assert_eq!(ui.get_wsl2_reclaim_index(), 4);
        assert_eq!(ui.get_proxy_mode(), 2);

        ui_bind::apply_language(&ui, 0).unwrap();
        notices.borrow_mut().reapply_all(&ui);
        assert!(ui.get_home_notice().contains("已保存"));

        // A registry fallback must preserve both the query failure and disk diagnostics.
        let rows = std::sync::Arc::default();
        let model = Rc::new(slint::VecModel::default());
        let initialized = Rc::new(Cell::new(false));
        let fallback = vec![wsl_core::Distribution {
            name: "Study".into(), version: Some(2), running: None, default: true,
            base_path: Some("E:/WSL/Study".into()), vhd_file_name: None,
            vhdx_bytes: None, vhdx_allocated_bytes: None,
        }];
        let warnings = disk_warnings(&fallback);
        ui_bind::apply_refresh_result(
            &ui, &rows, &model, &initialized, &Default::default(),
            Err("Wsl/E_ACCESSDENIED".into()), None, Some(fallback), warnings,
            &mut notices.borrow_mut(),
        );
        assert!(ui.get_failed());
        assert!(ui.get_message().contains("Wsl/E_ACCESSDENIED"));
        assert!(ui.get_message().contains("ext4.vhdx"));
        assert_eq!(rows.lock().unwrap().len(), 1);
        ui_bind::apply_refresh_result(
            &ui, &rows, &model, &initialized, &Default::default(),
            Ok(Vec::new()), None, None, Vec::new(), &mut notices.borrow_mut(),
        );
        assert!(!ui.get_failed());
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
        let config =
            ui_bind::mcp_client_config(Path::new(r"C:\Tools\WSL-Desktop.exe"), "  Ubuntu-24.04  ");
        let parsed: serde_json::Value = serde_json::from_str(&config).unwrap();
        let args = parsed["mcpServers"]["wsl-desktop"]["args"].as_array().unwrap();
        assert_eq!(args.len(), 3);
        assert_eq!(args[1], "--allow-lifecycle");
        assert_eq!(args[2], "Ubuntu-24.04");
    }
}
