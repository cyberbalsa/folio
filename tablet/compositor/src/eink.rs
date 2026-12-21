//! Optional, surface-scoped e-paper hints. Access to the EPDC remains local.
use crate::App;
use std::time::Duration;
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
};

mod wire {
    use smithay::reexports::wayland_server;
    use wayland_server::protocol::*;
    pub mod __interfaces {
        use wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("../protocol/folio-eink-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("../protocol/folio-eink-v1.xml");
}
pub use wire::folio_eink_manager_v1::{FolioEinkManagerV1 as Manager, Intent, Request};
pub fn delay(intent: Intent) -> Duration {
    Duration::from_millis(match intent {
        Intent::Reading => 90,
        Intent::Typing => 330,
        _ => 135,
    })
}
impl GlobalDispatch<Manager, ()> for App {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<Manager>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(resource, ()).capabilities(16);
    }
}
impl Dispatch<Manager, ()> for App {
    fn request(
        state: &mut Self,
        client: &Client,
        _: &Manager,
        request: Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let surface = match &request {
            Request::SetIntent { surface, .. }
            | Request::SetProfile { surface, .. }
            | Request::RequestClean { surface } => surface,
            _ => return,
        };
        if surface
            .client()
            .is_none_or(|owner| owner.id() != client.id())
        {
            return;
        }
        let visible = state.active().is_some_and(|w| w.surface() == surface);
        let Some(window) = state.windows.iter_mut().find(|w| w.surface() == surface) else {
            return;
        };
        match request {
            Request::SetIntent {
                intent: WEnum::Value(intent),
                ..
            } => window.intent = intent,
            Request::SetProfile { name, .. } => {
                window.profile = folio_refresh::Name::parse(&name).ok()
            }
            Request::RequestClean { .. } if visible => window.clean = true,
            _ => {}
        }
    }
}
