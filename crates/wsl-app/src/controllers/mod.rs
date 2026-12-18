pub mod instances;
pub mod management;
pub mod network;
pub mod settings;
pub mod tasks;

use crate::{
    hermes_dashboard,
    i18n::Notice,
    journal,
    prefs::AppPrefs,
    queue,
    task_op::ManagementRequest,
    ui_bind::{self, NoticeSlot, NoticeStore},
    AppState, Dashboard, DistroRow,
};
use slint::{ComponentHandle, SharedString, VecModel};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::PathBuf,
    rc::Rc,
    sync::{Arc, Mutex},
};
use wsl_core::{Action, CancelToken, Distribution, DistroSystem, EditorInfo};

pub type SharedQueue = Result<queue::Queue, String>;
pub type RunActionFn = Rc<dyn Fn(Option<(String, Action)>, bool)>;
pub type SubmitTaskFn = Rc<dyn Fn(ManagementRequest)>;
pub type ScheduleQueueFn = Rc<dyn Fn()>;
pub type QueueDispatchedFn = Rc<dyn Fn(String, bool, bool, bool)>;

thread_local! {
    static UI_CONTEXT: RefCell<Option<Rc<AppContext>>> = const { RefCell::new(None) };
}

pub fn install_ui_context(ctx: &Rc<AppContext>) {
    UI_CONTEXT.with(|slot| *slot.borrow_mut() = Some(Rc::clone(ctx)));
}

pub fn clear_ui_context() {
    UI_CONTEXT.with(|slot| *slot.borrow_mut() = None);
}

pub fn with_ui_context(f: impl FnOnce(&Rc<AppContext>, &Dashboard) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        UI_CONTEXT.with(|slot| {
            let Some(ctx) = slot.borrow().as_ref().map(Rc::clone) else { return };
            let Some(window) = ctx.ui.upgrade() else { return };
            f(&ctx, &window);
        });
    });
}

pub struct AppContext {
    pub ui: slint::Weak<Dashboard>,
    pub data: PathBuf,
    pub preferences: PathBuf,
    pub prefs: Rc<RefCell<AppPrefs>>,
    pub detected_editors: Rc<RefCell<Vec<EditorInfo>>>,
    pub current_rows: Arc<Mutex<Vec<Distribution>>>,
    pub systems: Arc<Mutex<HashMap<String, DistroSystem>>>,
    pub distro_model: Rc<VecModel<DistroRow>>,
    pub rows_initialized: Rc<Cell<bool>>,
    pub dashboard_session: Arc<Mutex<Option<hermes_dashboard::Session>>>,
    pub pending_queue: Rc<RefCell<Option<SharedQueue>>>,
    pub in_flight_queue_id: Rc<RefCell<Option<String>>>,
    pub queue_running: Rc<Cell<bool>>,
    pub refresh_pending: Rc<Cell<bool>>,
    pub unregistering: Rc<RefCell<String>>,
    pub log_view_offset: Rc<Cell<u64>>,
    pub user_touched_proxy: Rc<Cell<bool>>,
    pub task_cancelled: Arc<CancelToken>,
    pub notices: Arc<Mutex<NoticeStore>>,
    run_action_cb: RefCell<Option<RunActionFn>>,
    submit_task_cb: RefCell<Option<SubmitTaskFn>>,
    schedule_queue_cb: RefCell<Option<ScheduleQueueFn>>,
    queue_dispatched_cb: RefCell<Option<QueueDispatchedFn>>,
}

impl AppContext {
    pub fn new(
        ui: &Dashboard,
        data: PathBuf,
        preferences: PathBuf,
        prefs: AppPrefs,
    ) -> Rc<Self> {
        Rc::new(Self {
            ui: ui.as_weak(),
            data,
            preferences,
            prefs: Rc::new(RefCell::new(prefs)),
            detected_editors: Rc::new(RefCell::new(Vec::new())),
            current_rows: Arc::new(Mutex::new(Vec::new())),
            systems: Arc::new(Mutex::new(HashMap::new())),
            distro_model: Rc::new(VecModel::default()),
            rows_initialized: Rc::new(Cell::new(false)),
            dashboard_session: Arc::new(Mutex::new(None)),
            pending_queue: Rc::new(RefCell::new(None)),
            in_flight_queue_id: Rc::new(RefCell::new(None)),
            queue_running: Rc::new(Cell::new(false)),
            refresh_pending: Rc::new(Cell::new(false)),
            unregistering: Rc::new(RefCell::new(String::new())),
            log_view_offset: Rc::new(Cell::new(0)),
            user_touched_proxy: Rc::new(Cell::new(false)),
            task_cancelled: Arc::new(CancelToken::new()),
            notices: Arc::new(Mutex::new(NoticeStore::default())),
            run_action_cb: RefCell::new(None),
            submit_task_cb: RefCell::new(None),
            schedule_queue_cb: RefCell::new(None),
            queue_dispatched_cb: RefCell::new(None),
        })
    }

    pub fn set_notice(&self, window: &Dashboard, slot: NoticeSlot, notice: Notice) {
        self.notices.lock().unwrap().set(window, slot, notice);
    }

    pub fn clear_notice(&self, window: &Dashboard, slot: NoticeSlot) {
        self.notices.lock().unwrap().clear(window, slot);
    }

    pub fn set_run_action(&self, cb: RunActionFn) {
        *self.run_action_cb.borrow_mut() = Some(cb);
    }

    pub fn run_action(&self, action: Option<(String, Action)>, automatic: bool) {
        let cb = self.run_action_cb.borrow().clone();
        if let Some(cb) = cb {
            cb(action, automatic);
        }
    }

    pub fn set_submit_task(&self, cb: SubmitTaskFn) {
        *self.submit_task_cb.borrow_mut() = Some(cb);
    }

    pub fn submit_task(&self, request: ManagementRequest) {
        let cb = self.submit_task_cb.borrow().clone();
        if let Some(cb) = cb {
            cb(request);
        }
    }

    pub fn set_schedule_queue(&self, cb: ScheduleQueueFn) {
        *self.schedule_queue_cb.borrow_mut() = Some(cb);
    }

    pub fn schedule_queue(&self) {
        let cb = self.schedule_queue_cb.borrow().clone();
        if let Some(cb) = cb {
            cb();
        }
    }

    pub fn set_queue_dispatched(&self, cb: QueueDispatchedFn) {
        *self.queue_dispatched_cb.borrow_mut() = Some(cb);
    }

    pub fn notify_queue_dispatched(
        &self,
        id: String,
        recorded: bool,
        succeeded: bool,
        cancelled: bool,
    ) {
        let cb = self.queue_dispatched_cb.borrow().clone();
        if let Some(cb) = cb {
            cb(id, recorded, succeeded, cancelled);
        }
    }

    pub fn ensure_queue(&self) {
        let mut slot = self.pending_queue.borrow_mut();
        if slot.is_none() {
            *slot = Some(queue::Queue::open(&self.data).and_then(|mut queue| {
                queue.discard_dispatched(&journal::recorded(&self.data)?)?;
                Ok(queue)
            }));
        }
    }

    pub fn wakeup_queue(&self, window: &Dashboard) {
        if !window.global::<AppState>().get_busy() && self.refresh_pending.get() {
            self.refresh_pending.set(false);
            self.run_action(None, true);
        } else {
            self.schedule_queue();
        }
    }

    pub fn finish_light(&self, window: &Dashboard, refresh: bool) {
        finish_light_state(window, &self.refresh_pending, refresh);
        self.wakeup_queue(window);
    }

    pub fn run_advanced<F, G>(
        self: &Rc<Self>,
        window: &Dashboard,
        target: &SharedString,
        refresh_on_ok: bool,
        work: F,
        on_ok: G,
    ) where
        F: FnOnce() -> Result<Notice, String> + Send + 'static,
        G: FnOnce(&Dashboard) + Send + 'static,
    {
        if !ui_bind::can_run_light(window, target.as_str()) {
            return;
        }
        let app = window.global::<AppState>();
        app.set_light_busy(true);
        app.set_busy(true);
        window.set_confirmation_mismatch(false);
        window.set_unregister_armed(false);
        self.set_notice(window, NoticeSlot::Advanced, Notice::key("manage.working", &[]));
        std::thread::spawn(move || {
            let result = work();
            with_ui_context(move |ctx, window| {
                ctx.unregistering.borrow_mut().clear();
                let ok = result.is_ok();
                let notice = result.unwrap_or_else(|error| Notice::raw(&error));
                ctx.set_notice(window, NoticeSlot::Advanced, notice);
                if ok {
                    window.set_unregister_confirm("".into());
                    on_ok(window);
                }
                ctx.finish_light(window, ok && refresh_on_ok);
            });
        });
    }
}

pub fn finish_light_state(window: &Dashboard, refresh_pending: &Cell<bool>, refresh: bool) {
    let app = window.global::<AppState>();
    app.set_light_busy(false);
    app.set_busy(app.get_management_active());
    if refresh {
        refresh_pending.set(true);
    }
}
