use crate::{App, WlSurface};
use anyhow::Result;
use folio_panel::Panel;
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            Bind, Color32F, Frame, Offscreen, Renderer,
            element::{
                Kind,
                surface::{WaylandSurfaceRenderElement, render_elements_from_surface_tree},
            },
            pixman::PixmanRenderer,
            utils::draw_render_elements,
        },
    },
    reexports::pixman::Image,
    utils::{Rectangle, Transform},
    wayland::compositor::{SurfaceAttributes, TraversalAction, with_surface_tree_downward},
};
use std::time::{Duration, Instant};

const RECIPE_CACHE_TTL: Duration = Duration::from_secs(5);

struct CachedRecipe {
    app: Option<folio_refresh::Name>,
    profile: Option<folio_refresh::Name>,
    resolved_at: Instant,
    recipe: folio_refresh::Recipe,
}

pub struct Canvas {
    renderer: PixmanRenderer,
    image: Image<'static, 'static>,
    last_clean: Option<Instant>,
    recipe_cache: Option<CachedRecipe>,
}
impl Canvas {
    pub fn new() -> Result<Self> {
        let mut renderer = PixmanRenderer::new()?;
        let image = renderer.create_buffer(Fourcc::Rgb565, (758, 1024).into())?;
        Ok(Self {
            renderer,
            image,
            last_clean: None,
            recipe_cache: None,
        })
    }

    fn resolve_recipe(
        &mut self,
        app: Option<folio_refresh::Name>,
        profile: Option<folio_refresh::Name>,
    ) -> folio_refresh::Recipe {
        if let Some(cached) = &self.recipe_cache
            && cached.app == app
            && cached.profile == profile
            && cached.resolved_at.elapsed() < RECIPE_CACHE_TTL
        {
            return cached.recipe.clone();
        }
        let recipe = folio_refresh::resolve(app.as_ref(), profile.as_ref());
        self.recipe_cache = Some(CachedRecipe {
            app,
            profile,
            resolved_at: Instant::now(),
            recipe: recipe.clone(),
        });
        recipe
    }

    pub fn draw(&mut self, app: &mut App, panel: &mut Panel) -> Result<bool> {
        let mut presented = false;
        let layers = app.layers();
        if !layers.is_empty() {
            let size = (758, 1024).into();
            let damage = Rectangle::from_size(size);
            let mut elements: Vec<WaylandSurfaceRenderElement<PixmanRenderer>> = Vec::new();
            for w in &layers {
                let (y, _) = w.bounds(app.keys);
                elements.extend(render_elements_from_surface_tree::<
                    _,
                    WaylandSurfaceRenderElement<PixmanRenderer>,
                >(
                    &mut self.renderer,
                    w.surface(),
                    (0, y),
                    1.,
                    1.,
                    Kind::Unspecified,
                ));
            }
            {
                let mut target = self.renderer.bind(&mut self.image)?;
                let mut frame = self.renderer.render(&mut target, size, Transform::Normal)?;
                frame.clear(Color32F::new(1., 1., 1., 1.), &[damage])?;
                draw_render_elements(&mut frame, 1., &elements, &[damage])?;
                let _ = frame.finish()?;
            }
            anyhow::ensure!(self.image.stride() == 758 * 2);
            // SAFETY: Canvas owns this packed RGB565 target. The renderer has
            // finished and dropped its exclusive binding for this frame.
            let rgb = unsafe {
                std::slice::from_raw_parts(self.image.data().cast::<u8>(), 758 * 1024 * 2)
            };
            let editing = app.intent() == crate::eink::Intent::Typing;
            let hint = !editing
                && layers.iter().any(|w| w.clean)
                && self
                    .last_clean
                    .is_none_or(|t| t.elapsed() >= Duration::from_secs(15));
            // Count changed frames per visible toplevel. Extra scripted passes,
            // manual cleans and the screensaver never advance the app's cadence.
            let window = layers
                .last()
                .filter(|w| w.role.content() && !app.clean && !editing);
            let turn = window.map_or(0, |w| w.updates.get().wrapping_add(1));
            let recipe_key = window.map(|w| (w.app_id(), w.profile.clone()));
            let recipe = recipe_key
                .map(|(app_id, profile)| self.resolve_recipe(app_id, profile))
                .filter(|r| r.applies(turn));
            if let Some(clean) = panel.present(
                rgb,
                if app.clean {
                    folio_panel::Refresh::Clean
                } else if editing {
                    folio_panel::Refresh::Edit
                } else if hint {
                    folio_panel::Refresh::Hint
                } else {
                    folio_panel::Refresh::Standard
                },
                recipe.as_ref(),
            )? {
                presented = true;
                if let Some(w) = window {
                    w.updates.set(turn);
                }
                if clean {
                    self.last_clean = Some(Instant::now());
                }
            }
            app.clean = false;
            for w in &mut app.windows {
                w.clean = false;
            }
        }
        for w in &app.windows {
            frames(w.surface(), app.started.elapsed().as_millis() as u32);
        }
        Ok(presented)
    }
}
fn frames(surface: &WlSurface, t: u32) {
    with_surface_tree_downward(
        surface,
        (),
        |_, _, _| TraversalAction::DoChildren(()),
        |_, state, _| {
            for callback in state
                .cached_state
                .get::<SurfaceAttributes>()
                .current()
                .frame_callbacks
                .drain(..)
            {
                callback.done(t);
            }
        },
        |_, _, _| true,
    );
}
