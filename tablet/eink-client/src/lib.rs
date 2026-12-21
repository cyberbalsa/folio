//! Send an optional hint from a toolkit-owned Wayland surface.
use anyhow::{Result, anyhow};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use wayland_backend::client::{Backend, ObjectId};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_registry, wl_surface::WlSurface},
};
mod wire {
    #[allow(clippy::single_component_path_imports)]
    // Required by generated super::wayland_client paths.
    use wayland_client;
    use wayland_client::protocol::*;
    pub mod __interfaces {
        use wayland_client::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("../protocol/folio-eink-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("../protocol/folio-eink-v1.xml");
}
use wire::folio_eink_manager_v1::FolioEinkManagerV1 as Manager;
pub use wire::folio_eink_manager_v1::Intent;
struct Registry;
impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Registry {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
wayland_client::delegate_noop!(Registry: ignore Manager);
/// Call on the toolkit thread after showing the window. Other backends are unaffected.
pub fn hint<W: HasWindowHandle + HasDisplayHandle>(
    w: &W,
    intent: Intent,
    profile: Option<&folio_refresh::Name>,
    clean: bool,
) -> Result<()> {
    let display = w.display_handle().map_err(|e| anyhow!("{e}"))?;
    let window = w.window_handle().map_err(|e| anyhow!("{e}"))?;
    let (RawDisplayHandle::Wayland(display), RawWindowHandle::Wayland(window)) =
        (display.as_raw(), window.as_raw())
    else {
        return Ok(());
    };
    // SAFETY: both borrowed handles come from the same live window. The foreign
    // backend is local to this call and never takes ownership of the display.
    let backend = unsafe { Backend::from_foreign_display(display.display.as_ptr().cast()) };
    let connection = Connection::from_backend(backend);
    // SAFETY: raw-window-handle guarantees the Wayland surface is a wl_surface.
    let id = unsafe { ObjectId::from_ptr(WlSurface::interface(), window.surface.as_ptr().cast()) }?;
    let surface = WlSurface::from_id(&connection, id)?;
    let (globals, queue) = registry_queue_init::<Registry>(&connection)?;
    let Ok(manager) = globals.bind::<Manager, _, _>(&queue.handle(), 1..=1, ()) else {
        return Ok(());
    };
    manager.set_intent(&surface, intent);
    if let Some(name) = profile {
        manager.set_profile(&surface, name.as_str().into());
    }
    if clean {
        manager.request_clean(&surface);
    }
    manager.destroy();
    connection.flush()?;
    Ok(())
}
