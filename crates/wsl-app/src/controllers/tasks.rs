use super::{with_ui_context, AppContext};
use crate::{
    i18n::Notice,
    journal, queue,
    task_op::{resource_input, run_management, task_status, ManagementRequest, TaskOp},
    ui_bind::{self, NoticeSlot},
    AppState, TaskKind,
};
use slint::ComponentHandle;
use std::{cell::RefCell, path::Path, rc::Rc, sync::Arc};
use wsl_core::{CancelToken, TaskProgress, TaskReporter};

pub fn wire(ctx: &Rc<AppContext>) {
    let Some(ui) = ctx.ui.upgrade() else { return };

    let start_management: Rc<dyn Fn(ManagementRequest, Option<String>)> = {
        let ctx = Rc::clone(ctx);
        Rc::new(move |request: ManagementRequest, dispatch_id: Option<String>| {
            let ManagementRequest { op, name, first, second, third } = request;
            let Some(window) = ctx.ui.upgrade() else { return };
            let app = window.global::<AppState>();
            if app.get_busy() {
                let notice = if dispatch_id.is_some() || app.get_management_active() {
                    "已有任务在执行，这项操作已进入等待队列。"
                } else {
                    "已有任务在执行，请等当前任务结束再操作。"
                };
                ctx.set_notice(&window, NoticeSlot::Queue, Notice::raw(notice));
                return;
            }
            app.set_busy(true);
            app.set_management_active(true);
            app.set_active_kind(op.to_kind());
            app.set_active_source(
                if matches!(op, TaskOp::CreateHermesEnv | TaskOp::InstallHermes) {
                    wsl_core::hermes::DISTRO.into()
                } else {
                    name.clone()
                },
            );
            app.set_active_target(
                if matches!(op, TaskOp::CloneDistro | TaskOp::MigrateWsl1) {
                    first.clone()
                } else {
                    "".into()
                },
            );
            app.set_management_progress(-1.0);
            ctx.task_cancelled.reset();
            ctx.set_notice(&window, NoticeSlot::Management, Notice::key("manage.working", &[]));
            let is_install = op == TaskOp::InstallOnline;
            let is_hermes_install = op == TaskOp::InstallHermes;
            if is_hermes_install {
                ctx.set_notice(&window, NoticeSlot::Hermes, Notice::key("hermes.installing", &[]));
            }
            if is_install {
                ctx.set_notice(
                    &window,
                    NoticeSlot::Catalog,
                    Notice::key("catalog.installing", &[("name", &name)]),
                );
            }

            let reply = ctx.ui.clone();
            let cancelled = Arc::clone(&ctx.task_cancelled);
            let folder = ctx.data.clone();
            let notices = Arc::clone(&ctx.notices);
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
                    let notices = Arc::clone(&notices);
                    let _ = slint::invoke_from_event_loop(move || {
                        if cancelled.is_cancelled() {
                            return;
                        }
                        let Some(window) = reply.upgrade() else { return };
                        let fraction = event
                            .total
                            .filter(|&total| total > 0)
                            .map_or(-1.0, |total| (event.done as f32 / total as f32).min(1.0));
                        let app = window.global::<AppState>();
                        app.set_management_progress(fraction);
                        app.set_management_can_cancel(event.can_cancel);
                        notices.lock().unwrap().set(
                            &window,
                            NoticeSlot::Management,
                            Notice::Progress {
                                stage: event.stage,
                                done: event.done,
                                total: event.total,
                                speed: event.bytes_per_second,
                            },
                        );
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
                with_ui_context(move |ctx, window| {
                    let app = window.global::<AppState>();
                    app.set_busy(app.get_light_busy());
                    app.set_management_active(false);
                    app.set_active_kind(TaskKind::None);
                    app.set_active_source("".into());
                    app.set_active_target("".into());
                    app.set_management_can_cancel(false);
                    app.set_management_progress(-1.0);
                    let source = match &result {
                        Ok(text) | Err(text) => text,
                    };
                    let message = if result.is_err() && !cancelled_by_user {
                        Notice::error("manage.failed", source)
                    } else {
                        Notice::raw(source)
                    };
                    if let Some(id) = dispatch_id {
                        ctx.notify_queue_dispatched(id, dispatched, succeeded, cancelled_by_user);
                    }
                    if is_install {
                        ctx.set_notice(window, NoticeSlot::Catalog, message.clone());
                        if refresh_after_install {
                            ctx.run_action(None, false);
                        }
                    }
                    if is_hermes_install {
                        ctx.set_notice(window, NoticeSlot::Hermes, message.clone());
                    }
                    let summary = match journal_error {
                        Some(error) => Notice::Composite(vec![message, Notice::raw(&error)]),
                        None => message,
                    };
                    ctx.set_notice(window, NoticeSlot::Management, summary);
                    if !app.get_busy() {
                        ctx.wakeup_queue(window);
                    }
                });
            });
        })
    };

    {
        let submit_ctx = Rc::clone(ctx);
        let start_now = Rc::clone(&start_management);
        ctx.set_submit_task(Rc::new(move |request: ManagementRequest| {
            let ctx = &submit_ctx;
            let Some(window) = ctx.ui.upgrade() else { return };
            if request.description().is_none() && request.op.is_light() {
                let target = if request.op == TaskOp::OpenHermesTerm {
                    wsl_core::hermes::DISTRO
                } else {
                    request.name.as_str()
                };
                if !ui_bind::can_run_light(&window, target) {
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
                let home = window.get_page() == 0 && request.op == TaskOp::OpenEditor;
                let may_start = matches!(request.op, TaskOp::OpenHermesTerm | TaskOp::OpenEditor)
                    && ui_bind::was_stopped(&ctx.current_rows.lock().unwrap(), target);
                if home {
                    window.set_failed(false);
                    window.set_home_error(false);
                    ctx.set_notice(&window, NoticeSlot::Home, Notice::key("manage.working", &[]));
                }
                let folder = ctx.data.clone();
                std::thread::spawn(move || {
                    let ManagementRequest { op, name, first, second, third } = request;
                    let cancel = CancelToken::new();
                    let task = TaskReporter { cancelled: &cancel, report: &|_| {}, scratch: &|_, _| Ok(()) };
                    let result = run_management(op, &name, &first, &second, &third, &task, &folder);
                    with_ui_context(move |ctx, window| {
                        let failed = result.is_err();
                        if op == TaskOp::ReadResources {
                            if let Ok(text) = &result {
                                window.set_cpu_value(resource_input(text, "processors").into());
                                window.set_mem_value(resource_input(text, "memory").into());
                                window.set_swap_value(resource_input(text, "swap").into());
                            }
                        }
                        let source = result.unwrap_or_else(|e| e);
                        let message = Notice::raw(&source);
                        if op == TaskOp::OpenHermesTerm {
                            ctx.set_notice(window, NoticeSlot::Hermes, message.clone());
                        }
                        if home {
                            window.set_home_error(failed);
                            ctx.set_notice(window, NoticeSlot::Home, message.clone());
                        }
                        ctx.set_notice(window, NoticeSlot::Light, message);
                        ctx.finish_light(window, !failed && may_start);
                    });
                });
                return;
            }
            if request.description().is_none() {
                if window.global::<AppState>().get_busy() {
                    ctx.set_notice(
                        &window,
                        NoticeSlot::Management,
                        Notice::raw("已有任务正在运行，请完成后重试。"),
                    );
                } else {
                    start_now(request, None);
                }
                return;
            }
            ctx.ensure_queue();
            let mut state = ctx.pending_queue.borrow_mut();
            let notice = match state.as_mut() {
                Some(Err(error)) => Notice::raw(error),
                Some(Ok(queue)) => {
                    if request.references(&ctx.unregistering.borrow()) {
                        ctx.set_notice(
                            &window,
                            NoticeSlot::Queue,
                            Notice::raw("已有任务正在运行，请完成后重试。"),
                        );
                        return;
                    }
                    let result = queue.enqueue(request);
                    ui_bind::update_queue_view(&window, queue, ctx.queue_running.get());
                    match result {
                        Ok(()) if queue.paused => Notice::raw("已保存。到「任务中心」继续队列。"),
                        Ok(()) => Notice::key("queue.added", &[("count", &queue.entries.len().to_string())]),
                        Err(error) => Notice::raw(&error),
                    }
                }
                None => Notice::Empty,
            };
            drop(state);
            ctx.set_notice(&window, NoticeSlot::Queue, notice);
            ctx.schedule_queue();
        }));
    }

    {
        let ctx = Rc::clone(ctx);
        ui.on_cancel_management(move || {
            let Some(window) = ctx.ui.upgrade() else { return };
            let app = window.global::<AppState>();
            if app.get_management_can_cancel() {
                ctx.task_cancelled.cancel();
                app.set_management_can_cancel(false);
                ctx.set_notice(&window, NoticeSlot::Management, Notice::key("cancel.cleaning", &[]));
            }
        });
    }

    {
        let ctx = Rc::clone(ctx);
        ui.on_inspect_task(move |id| {
            let Some(window) = ctx.ui.upgrade() else { return };
            if window.get_task_check_running() {
                return;
            }
            window.set_task_check_running(true);
            ctx.set_notice(&window, NoticeSlot::TaskCheck, Notice::raw("正在核对任务结果…"));
            let data = ctx.data.clone();
            std::thread::spawn(move || {
                let evidence = journal::inspect_pending(&data, id.as_str()).unwrap_or_else(|e| e);
                with_ui_context(move |ctx, window| {
                    window.set_task_check_running(false);
                    ctx.set_notice(window, NoticeSlot::TaskCheck, evidence);
                });
            });
        });
    }

    {
        let ctx = Rc::clone(ctx);
        ui.on_refresh_tasks(move || {
            let reply = ctx.ui.clone();
            let data = ctx.data.clone();
            std::thread::spawn(move || ui_bind::update_task_view(&data, reply));
        });
    }

    {
        let dispatch_ctx = Rc::clone(ctx);
        ctx.set_queue_dispatched(Rc::new(move |id, recorded, succeeded, cancelled| {
            let ctx = &dispatch_ctx;
            let Some(window) = ctx.ui.upgrade() else { return };
            ctx.in_flight_queue_id.borrow_mut().take();
            ctx.queue_running.set(false);
            let mut state = ctx.pending_queue.borrow_mut();
            let Some(Ok(queue)) = state.as_mut() else { return };
            if recorded {
                match queue.remove_id(&id) {
                    Ok(()) if succeeded => ctx.clear_notice(&window, NoticeSlot::Queue),
                    Ok(()) => {
                        queue.paused = true;
                        ctx.set_notice(
                            &window,
                            NoticeSlot::Queue,
                            Notice::key(
                                if cancelled { "queue.cancelled" } else { "queue.job_failed" },
                                &[],
                            ),
                        );
                    }
                    Err(error) => {
                        queue.paused = true;
                        ctx.set_notice(&window, NoticeSlot::Queue, Notice::raw(&error));
                    }
                }
            } else {
                queue.paused = true;
                ctx.set_notice(&window, NoticeSlot::Queue, Notice::key("queue.cannot_start", &[]));
            }
            ui_bind::update_queue_view(&window, queue, ctx.queue_running.get());
            drop(state);
            if recorded && window.global::<AppState>().get_light_busy() {
                ctx.refresh_pending.set(true);
            } else if recorded {
                ctx.refresh_pending.set(false);
                ctx.run_action(None, true);
            }
        }));
    }

    {
        let ctx = Rc::clone(ctx);
        ui.on_resume_queue(move || {
            let Some(window) = ctx.ui.upgrade() else { return };
            ctx.ensure_queue();
            let mut state = ctx.pending_queue.borrow_mut();
            let Some(slot) = state.as_mut() else { return };
            if slot.is_err() {
                *slot = queue::Queue::open(&ctx.data);
            }
            let queue = match slot.as_mut() {
                Ok(queue) => queue,
                Err(error) => {
                    ctx.set_notice(&window, NoticeSlot::Queue, Notice::raw(error));
                    return;
                }
            };
            match journal::recorded(&ctx.data).and_then(|rows| queue.discard_dispatched(&rows)) {
                Ok(()) => {
                    queue.paused = false;
                    ctx.clear_notice(&window, NoticeSlot::Queue);
                }
                Err(error) => ctx.set_notice(&window, NoticeSlot::Queue, Notice::raw(&error)),
            }
            ui_bind::update_queue_view(&window, queue, ctx.queue_running.get());
            drop(state);
            ctx.schedule_queue();
        });
    }

    {
        let ctx = Rc::clone(ctx);
        ui.on_remove_queued(move |index| {
            let Some(window) = ctx.ui.upgrade() else { return };
            let mut state = ctx.pending_queue.borrow_mut();
            let Some(Ok(queue)) = state.as_mut() else { return };
            let offset = usize::from(ctx.in_flight_queue_id.borrow().is_some());
            let Some(entry) = usize::try_from(index)
                .ok()
                .and_then(|idx| queue.entries.get(idx + offset))
            else {
                return;
            };
            let id = entry.id.clone();
            let notice = match queue.remove_id(&id) {
                Ok(()) => Notice::raw("已移除等待任务。"),
                Err(error) => Notice::raw(&error),
            };
            ctx.set_notice(&window, NoticeSlot::Queue, notice);
            ui_bind::update_queue_view(&window, queue, ctx.queue_running.get());
        });
    }

    {
        let sched_ctx = Rc::clone(ctx);
        let start_management = Rc::clone(&start_management);
        ctx.set_schedule_queue(Rc::new(move || {
            let ctx = &sched_ctx;
            let Some(window) = ctx.ui.upgrade() else { return };
            let app = window.global::<AppState>();
            if app.get_busy() || app.get_hermes_busy() || ctx.in_flight_queue_id.borrow().is_some() {
                return;
            }
            let state = ctx.pending_queue.borrow();
            let Some(Ok(queue)) = state.as_ref() else { return };
            if queue.paused {
                return;
            }
            if let Some(entry) = queue.entries.front() {
                if entry.request.op == TaskOp::InstallOnline && window.get_catalog_busy() {
                    return;
                }
                let entry = entry.clone();
                *ctx.in_flight_queue_id.borrow_mut() = Some(entry.id.clone());
                ctx.queue_running.set(true);
                ui_bind::update_queue_view(&window, queue, ctx.queue_running.get());
                drop(state);
                start_management(entry.request, Some(entry.id));
            }
        }));
    }

    {
        let ctx = Rc::clone(ctx);
        ui.on_load_catalog(move || {
            let Some(window) = ctx.ui.upgrade() else { return };
            if window.get_catalog_busy() {
                return;
            }
            window.set_catalog_busy(true);
            ctx.set_notice(&window, NoticeSlot::Catalog, Notice::key("catalog.reading", &[]));
            std::thread::spawn(move || {
                let result = wsl_core::online_distributions();
                with_ui_context(move |ctx, window| {
                    window.set_catalog_busy(false);
                    match result {
                        Ok(items) => {
                            let count = items.len().to_string();
                            ctx.set_notice(
                                window,
                                NoticeSlot::Catalog,
                                Notice::key("catalog.count", &[("count", &count)]),
                            );
                            ui_bind::set_catalog(window, items);
                        }
                        Err(error) => {
                            ctx.set_notice(
                                window,
                                NoticeSlot::Catalog,
                                Notice::error("catalog.failed", &error),
                            );
                        }
                    }
                    ctx.wakeup_queue(window);
                });
            });
        });
    }

    {
        let ctx = Rc::clone(ctx);
        ui.on_install_at(move |name, location| {
            ctx.submit_task(ManagementRequest {
                op: TaskOp::InstallOnline,
                name,
                first: location,
                second: "".into(),
                third: "".into(),
            });
        });
    }
}
