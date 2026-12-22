//! Send an optional hint from a toolkit-owned Wayland surface.
use anyhow::{Result, anyhow};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use std::cell::RefCell;
use wayland_backend::client::{Backend, ObjectId};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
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

struct CachedManager {
    display_ptr: usize,
    connection: Connection,
    _queue: EventQueue<Registry>,
    manager: Option<Manager>,
}

impl CachedManager {
    fn connect(display_ptr: *mut std::ffi::c_void) -> Result<Self> {
        // SAFETY: the caller holds a live Wayland display handle on the toolkit
        // thread. The foreign backend never takes ownership of wl_display.
        let backend = unsafe { Backend::from_foreign_display(display_ptr.cast()) };
        let connection = Connection::from_backend(backend);
        let (globals, queue) = registry_queue_init::<Registry>(&connection)?;
        let manager = globals
            .bind::<Manager, _, _>(&queue.handle(), 1..=1, ())
            .ok();
        Ok(Self {
            display_ptr: display_ptr as usize,
            connection,
            _queue: queue,
            manager,
        })
    }

    fn matches(&self, display_ptr: usize) -> bool {
        self.display_ptr == display_ptr && self.manager.as_ref().is_none_or(Proxy::is_alive)
    }
}

thread_local! {
    static CACHE: RefCell<Option<CachedManager>> = const { RefCell::new(None) };
}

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
    let display_raw = display.display.as_ptr();
    let display_key = display_raw as usize;

    CACHE.with(|cell| {
        let needs_init = cell
            .borrow()
            .as_ref()
            .is_none_or(|cached| !cached.matches(display_key));
        if needs_init {
            cell.borrow_mut().take();
            let connected = CachedManager::connect(display_raw)?;
            *cell.borrow_mut() = Some(connected);
        }
        let send_result = {
            let borrow = cell.borrow();
            let cached = borrow.as_ref().expect("cached Wayland manager");
            let Some(manager) = cached.manager.as_ref() else {
                return Ok(());
            };
            // SAFETY: raw-window-handle guarantees the Wayland surface is a wl_surface.
            let id = unsafe {
                ObjectId::from_ptr(WlSurface::interface(), window.surface.as_ptr().cast())
            }?;
            let surface = WlSurface::from_id(&cached.connection, id)?;
            manager.set_intent(&surface, intent);
            if let Some(name) = profile {
                manager.set_profile(&surface, name.as_str().into());
            }
            if clean {
                manager.request_clean(&surface);
            }
            cached.connection.flush()
        };
        if let Err(err) = send_result {
            cell.borrow_mut().take();
            return Err(err.into());
        }
        Ok(())
    })
}
