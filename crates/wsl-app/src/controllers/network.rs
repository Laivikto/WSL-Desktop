use super::{with_ui_context, AppContext};
use crate::{i18n::Notice, proxy, ui_bind::NoticeSlot};
use std::rc::Rc;
use wsl_core::{CancelToken, Management, TaskReporter};

pub fn wire(ctx: &Rc<AppContext>) {
    let Some(ui) = ctx.ui.upgrade() else { return };

    let ctx = Rc::clone(ctx);
    ui.on_proxy_action(move |kind| {
        let Some(window) = ctx.ui.upgrade() else { return };
        if window.get_proxy_busy() {
            return;
        }
        ctx.user_touched_proxy.set(true);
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
                ctx.set_notice(&window, NoticeSlot::Proxy, Notice::raw(&error));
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
        ctx.set_notice(
            &window,
            NoticeSlot::Proxy,
            if kind == 1 {
                Notice::key("proxy.checking", &[])
            } else {
                Notice::key("proxy.reading", &[])
            },
        );
        let folder = ctx.data.clone();
        std::thread::spawn(move || {
            let result = if let Some(profile) = profile {
                if kind == 1 {
                    profile.probe().map(|text| Notice::raw(&text))
                } else {
                    profile.save(&folder).map(|()| Notice::key("proxy.saved", &[]))
                }
            } else {
                let value = match kind {
                    3 => Some(true),
                    4 => Some(false),
                    _ => None,
                };
                let cancelled = CancelToken::new();
                let report =
                    TaskReporter { cancelled: &cancelled, report: &|_| {}, scratch: &|_, _| Ok(()) };
                wsl_core::manage(Management::WslAutoProxy(value), &report)
                    .map(|text| Notice::raw(&text))
            };
            with_ui_context(move |ctx, window| {
                window.set_proxy_busy(false);
                ctx.set_notice(
                    window,
                    NoticeSlot::Proxy,
                    result.unwrap_or_else(|error| Notice::raw(&error)),
                );
            });
        });
    });
}
