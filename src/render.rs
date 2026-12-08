//! Builds the per-frame render element list for an output, front-to-back:
//! cursor, switcher, workspace OSD, a window being dragged in the overview,
//! overlay/top layers, workspaces (windows with title bars, plus overview tiles and
//! slots), bottom/background layers.
//!
//! Workspaces are drawn through [`XrossState::workspace_views`], which covers the
//! normal view, sliding between workspaces, and the overview alike.

use std::collections::HashMap;

use smithay::{
    backend::renderer::{
        Texture,
        element::{
            AsRenderElements, Element, Kind,
            memory::MemoryRenderBufferRenderElement,
            solid::{SolidColorBuffer, SolidColorRenderElement},
            surface::{WaylandSurfaceRenderElement, WaylandSurfaceTexture, render_elements_from_surface_tree},
            utils::{CropRenderElement, RescaleRenderElement},
        },
        gles::{GlesRenderer, Uniform},
    },
    desktop::{Window, layer_map_for_output},
    output::Output,
    utils::{Logical, Physical, Point, Rectangle, Scale, Size, Transform},
    wayland::shell::wlr_layer::Layer,
};

use crate::{
    layout::grid::Coord,
    shaders::RoundedElement,
    shell::{
        PointerHit, has_ssd,
        snap::{OPEN_SCALE, is_minimized, open_progress, tick_window_animations},
        ssd::{self, DecorationElement, DecorationStyle},
        workspace::workspace_of,
    },
    state::XrossState,
};

smithay::backend::renderer::element::render_elements! {
    pub OutputRenderElement<=GlesRenderer>;
    Surface=WaylandSurfaceRenderElement<GlesRenderer>,
    /// Window surfaces: scaled for animations and the overview, cropped to their workspace.
    Window=CropRenderElement<RescaleRenderElement<WaylandSurfaceRenderElement<GlesRenderer>>>,
    Solid=SolidColorRenderElement,
    /// Window surfaces clipped to rounded corners.
    RoundedWindow=RoundedElement<CropRenderElement<RescaleRenderElement<WaylandSurfaceRenderElement<GlesRenderer>>>>,
    /// Title bars, scaled and cropped like their windows.
    Decoration=CropRenderElement<RescaleRenderElement<DecorationElement>>,
    /// Title bars as-is (close-animation snapshots).
    PlainDecoration=DecorationElement,
    /// Shadows behind decorated windows.
    Shadow=CropRenderElement<smithay::backend::renderer::gles::element::PixelShaderElement>,
    /// Rounded overview tiles and the selection ring.
    Shape=smithay::backend::renderer::gles::element::PixelShaderElement,
    Memory=MemoryRenderBufferRenderElement<GlesRenderer>,
    /// Snapshots of closing windows.
    Closing=CropRenderElement<smithay::backend::renderer::element::texture::TextureRenderElement<smithay::backend::renderer::gles::GlesTexture>>,
}

// Workspace minimap OSD.
const OSD_CELL: (i32, i32) = (36, 22);
const OSD_GAP: i32 = 6;
const OSD_PAD: i32 = 12;
const OSD_BG: [f32; 4] = [0.05, 0.05, 0.07, 0.88];
const OSD_EMPTY: [f32; 4] = [0.20, 0.20, 0.23, 1.0];
const OSD_ACTIVE: [f32; 4] = [0.50, 0.52, 0.57, 1.0];
const OSD_CURRENT: [f32; 4] = [0.36, 0.56, 0.96, 1.0];

// Overview.
const TILE_BG: [f32; 4] = [0.12, 0.12, 0.15, 1.0];
/// Workspaces with windows: their tile is this opaque.
const ACTIVE_TILE_ALPHA: f32 = 0.5;
/// Empty workspaces (the border around the ones with windows): fainter.
const EMPTY_TILE_ALPHA: f32 = 0.22;
/// The tile a dragged window would drop onto.
const DROP_TILE: [f32; 4] = [0.36, 0.56, 0.96, 1.0];
const DROP_TILE_ALPHA: f32 = 0.4;
const RING: [f32; 4] = [0.36, 0.56, 0.96, 1.0];
const RING_WIDTH: f64 = 3.0;
const DRAG_ALPHA: f32 = 0.85;

/// Buffers for the workspace minimap, reused across frames so damage stays minimal.
#[derive(Default)]
pub struct OsdBuffers {
    bg: SolidColorBuffer,
    cells: Vec<SolidColorBuffer>,
}

/// Buffers for overview tiles, keyed so their ids stay stable.
#[derive(Default)]
pub struct OverviewBuffers {
    tiles: HashMap<Coord, SolidColorBuffer>,
    ring: [SolidColorBuffer; 4],
    // The same, rounded (when the shaders compiled).
    tile_shapes: HashMap<Coord, ssd::CachedShader>,
    ring_shape: ssd::CachedShader,
}

fn solid(
    buf: &mut SolidColorBuffer,
    rect: Rectangle<f64, Logical>,
    color: [f32; 4],
    alpha: f32,
    scale: Scale<f64>,
) -> SolidColorRenderElement {
    let r = rect.to_i32_round::<i32>();
    buf.update(r.size, color);
    SolidColorRenderElement::from_buffer(buf, r.loc.to_physical_precise_round(scale), scale, alpha, Kind::Unspecified)
}

impl XrossState {
    /// Draw `window` with its content filling `target` (output-local), title bar scaled
    /// by `deco_scale`, everything cropped to `crop`. With `crop_radius` (physical px),
    /// the content is also clipped to `crop` with rounded corners (an overview tile).
    #[allow(clippy::too_many_arguments)]
    fn push_window(
        &self,
        renderer: &mut GlesRenderer,
        elements: &mut Vec<OutputRenderElement>,
        window: &Window,
        target: Rectangle<f64, Logical>,
        deco_scale: f64,
        crop: Rectangle<i32, Physical>,
        crop_radius: f64,
        alpha: f32,
        style: Option<DecorationStyle>,
        scale: Scale<f64>,
    ) {
        let geo = window.geometry();
        let stretch =
            Scale { x: target.size.w / geo.size.w.max(1) as f64, y: target.size.h / geo.size.h.max(1) as f64 };
        let origin: Point<i32, Physical> = target.loc.to_physical_precise_round(scale);
        let surface_loc = origin - geo.loc.to_physical_precise_round(scale);

        let ssd = has_ssd(window);
        if style.is_some() {
            ssd::set_drawn(window, ssd);
        }
        // Rounded corners and a shadow for windows with our title bar (not maximized etc.).
        let shaders = self.shaders(renderer);
        let rounded = style.is_some() && self.window_rounded(window) && shaders.is_some();
        let px_scale = scale.x * deco_scale;
        let radius_px = crate::config::current().appearance.corner_radius * px_scale;
        let title_h = if ssd { ssd::TITLE_HEIGHT as f64 * deco_scale } else { 0.0 };
        let frame = Rectangle::new(
            target.loc - Point::from((0.0, title_h)),
            target.size + smithay::utils::Size::from((0.0, title_h)),
        );
        let clip = frame.to_physical(scale);
        let tile_clip = (crop_radius > 0.0).then(|| (crop.to_f64(), crop_radius));
        let window_radius = if rounded { radius_px } else { 0.0 };

        for e in
            window.render_elements::<WaylandSurfaceRenderElement<GlesRenderer>>(renderer, surface_loc, scale, alpha)
        {
            let tex_size = match e.texture() {
                WaylandSurfaceTexture::Texture(t)
                    if (rounded || tile_clip.is_some()) && e.transform() == Transform::Normal =>
                {
                    Some(t.size())
                }
                _ => None,
            };
            let e = RescaleRenderElement::from_element(e, origin, stretch);
            let Some(e) = CropRenderElement::from_element(e, scale, crop) else { continue };
            match (tex_size, &shaders) {
                (Some(size), Some(s)) => elements.push(OutputRenderElement::RoundedWindow(RoundedElement::new(
                    e,
                    s.rounded_tex.clone(),
                    size,
                    clip,
                    window_radius,
                    tile_clip,
                ))),
                _ => elements.push(OutputRenderElement::Window(e)),
            }
        }

        if let (Some(mut style), Some(shaders)) = (style.filter(|_| ssd), shaders.as_ref()) {
            style.rounded = rounded;
            if let Some((tile, r)) = tile_clip {
                // Where the bar lines up with a rounded tile corner, round it to match
                // (cropping alone would leave it square).
                let tile = tile.to_logical(scale);
                let near = |a: f64, b: f64| (a - b).abs() < 1.5;
                let top = near(frame.loc.y, tile.loc.y);
                let r = (r / scale.x / deco_scale) as f32;
                let left = top && near(frame.loc.x, tile.loc.x);
                let right = top && near(frame.loc.x + frame.size.w, tile.loc.x + tile.size.w);
                style.tile_corners = (if left { r } else { 0.0 }, if right { r } else { 0.0 });
            }
            // Lay the title bar out at full size anchored at the content origin, then
            // scale it around that origin like the content.
            let unscaled = Rectangle::new(target.loc, target.size.downscale(deco_scale)).to_i32_round::<i32>();
            elements.extend(
                ssd::render_elements(renderer, shaders, window, unscaled, Point::default(), scale, style, alpha)
                    .into_iter()
                    .filter_map(|e| {
                        let e = RescaleRenderElement::from_element(e, origin, deco_scale);
                        CropRenderElement::from_element(e, scale, crop)
                    })
                    .map(OutputRenderElement::Decoration),
            );
        }

        // The shadow goes behind everything else of this window.
        if rounded
            && crate::config::current().appearance.shadows
            && let Some(shaders) = shaders.as_ref()
        {
            let radius = crate::config::current().appearance.corner_radius * deco_scale;
            let shadow = ssd::shadow_element(shaders, window, frame, radius, alpha);
            if let Some(e) = CropRenderElement::from_element(shadow, scale, crop) {
                elements.push(OutputRenderElement::Shadow(e));
            }
        }
    }

    pub fn output_elements(&self, renderer: &mut GlesRenderer, output: &Output) -> Vec<OutputRenderElement> {
        self.output_elements_for(renderer, output, self.draw_cursor)
    }

    /// Like [`Self::output_elements`], choosing whether to draw the cursor (screen
    /// captures ask for it either way).
    pub fn output_elements_for(
        &self,
        renderer: &mut GlesRenderer,
        output: &Output,
        draw_cursor: bool,
    ) -> Vec<OutputRenderElement> {
        let Some(output_geo) = self.space.output_geometry(output) else {
            return Vec::new();
        };
        let scale = Scale::from(output.current_scale().fractional_scale());
        let now = self.start_time.elapsed();
        let p = self.overview_progress(now);
        let in_overview = p > 0.0 || self.overview_active();
        let mut elements = Vec::new();

        let pointer_pos = self.seat.get_pointer().unwrap().current_location();
        if draw_cursor && output_geo.to_f64().contains(pointer_pos) {
            elements.extend(self.cursor.borrow_mut().render_elements(
                renderer,
                &self.cursor_status,
                pointer_pos - output_geo.loc.to_f64(),
                scale,
                now,
            ));
        }

        // Locked (or locking): the lock surface on black, and nothing else.
        if self.is_locked() {
            if let Some(surface) = self.lock_surface() {
                elements.extend(
                    render_elements_from_surface_tree::<_, WaylandSurfaceRenderElement<GlesRenderer>>(
                        renderer,
                        surface,
                        Point::<i32, Physical>::default(),
                        scale,
                        1.0,
                        Kind::Unspecified,
                    )
                    .into_iter()
                    .map(OutputRenderElement::Surface),
                );
            }
            return elements;
        }

        elements.extend(self.switcher_elements(renderer, scale));

        if self.workspace_osd_visible() && !in_overview && crate::config::current().appearance.workspace_osd {
            elements.extend(self.workspace_osd_elements(output_geo, scale).into_iter().map(OutputRenderElement::Solid));
        }

        let output_crop = Rectangle::from_size(output_geo.size.to_physical_precise_round(scale));
        if let Some((window, target, s)) = self.dragged_window(now) {
            self.push_window(renderer, &mut elements, &window, target, s, output_crop, 0.0, DRAG_ALPHA, None, scale);
        }

        // Must run before locking the layer map below (pointer_hit locks it too).
        let focused = self.focused_window();
        let hovered_close = self.pointer_hit(pointer_pos).and_then(|h| match h {
            PointerHit::CloseButton(w) => Some(w),
            _ => None,
        });

        let hidden_launcher = self.hidden_launcher().cloned();
        let layers = layer_map_for_output(output);
        let push_layers =
            |renderer: &mut GlesRenderer, elements: &mut Vec<OutputRenderElement>, kind: Layer, alpha: f32| {
                if alpha <= 0.0 {
                    return;
                }
                // layers_on() is bottom-to-top within a layer; we need front-to-back.
                for layer in layers.layers_on(kind).rev() {
                    if hidden_launcher.as_ref() == Some(layer) {
                        continue;
                    }
                    let Some(geo) = layers.layer_geometry(layer) else {
                        continue;
                    };
                    let loc = (geo.loc - layer.geometry().loc).to_physical_precise_round(scale);
                    elements.extend(
                        layer
                            .render_elements::<WaylandSurfaceRenderElement<GlesRenderer>>(renderer, loc, scale, alpha)
                            .into_iter()
                            .map(OutputRenderElement::Surface),
                    );
                }
            };

        // Panels fade out as the overview opens. A fullscreen window on top covers them
        // too (but not overlays like notifications).
        let panel_alpha = (1.0 - p.clamp(0.0, 1.0)) as f32;
        let fullscreen_on_top = !in_overview && self.fullscreen_on_top();
        push_layers(renderer, &mut elements, Layer::Overlay, 1.0);
        if !fullscreen_on_top {
            push_layers(renderer, &mut elements, Layer::Top, panel_alpha);
        }

        let views = self.workspace_views(now);
        // Overview tiles round their corners as they shrink (square at full size).
        let tile_radius = self.overview_tile_radius(now);
        self.push_closing_windows(renderer, &mut elements, &views, output_geo, in_overview, scale);
        let full = Rectangle::from_size(output_geo.size.to_f64());
        for window in self.space.elements().rev() {
            if self.is_dragged(window) {
                continue;
            }
            // Minimized windows only show in the overview, fading in as it opens.
            let minimized = is_minimized(window);
            if minimized && !in_overview {
                continue;
            }
            // Windows on workspaces out of view are skipped; untagged ones (X11 menus)
            // stick to the screen, but not in the overview.
            let (tile, s) = match workspace_of(window) {
                None if in_overview => continue,
                None => (full, 1.0),
                Some(ws) => match views.iter().find(|v| v.id == Some(ws)) {
                    Some(v) => (v.rect, v.scale),
                    None => continue,
                },
            };
            let Some(real) = self.rendered_rect(window, now) else {
                continue;
            };
            // In the overview, windows splay apart (shrinking, so title bars scale by `k`).
            let (mut rect, k) = if in_overview { self.overview_window_rect(window, real, now) } else { (real, 1.0) };
            let s_win = s * k;
            let mut alpha = if minimized { p.clamp(0.0, 1.0) as f32 } else { 1.0 };
            if let Some(op) = open_progress(window, now) {
                alpha *= op.clamp(0.0, 1.0) as f32;
                let k = OPEN_SCALE + (1.0 - OPEN_SCALE) * op;
                let center = rect.loc + rect.size.to_point().downscale(2.0);
                rect.size = rect.size.upscale(k);
                rect.loc = center - rect.size.to_point().downscale(2.0);
            }
            // Into the tile: output-local, scaled.
            let target =
                Rectangle::new(tile.loc + (rect.loc - output_geo.loc.to_f64()).upscale(s), rect.size.upscale(s));
            let title = ssd::TITLE_HEIGHT as f64 * s_win;
            let with_title =
                Rectangle::new(target.loc - Point::from((0.0, title)), target.size + Size::from((0.0, title)));
            if !full.overlaps(with_title) {
                continue;
            }
            // Crop to the window's own workspace so nothing spills into a neighbour.
            let crop = tile.to_physical_precise_round(scale);
            let tile_radius = if workspace_of(window).is_some() { tile_radius * scale.x } else { 0.0 };
            let style = DecorationStyle {
                focused: focused.as_ref() == Some(window),
                close_hovered: hovered_close.as_ref() == Some(window),
                rounded: false,           // decided in push_window
                tile_corners: (0.0, 0.0), // likewise
            };
            self.push_window(
                renderer,
                &mut elements,
                window,
                target,
                s_win,
                crop,
                tile_radius,
                alpha,
                Some(style),
                scale,
            );
        }

        if in_overview {
            let shaders = self.shaders(renderer);
            elements.extend(self.overview_backdrop(&views, shaders.as_ref(), p.clamp(0.0, 1.0) as f32, scale));
        }

        if fullscreen_on_top {
            push_layers(renderer, &mut elements, Layer::Top, panel_alpha);
        }
        push_layers(renderer, &mut elements, Layer::Bottom, panel_alpha);
        push_layers(renderer, &mut elements, Layer::Background, 1.0);
        elements
    }

    /// Closing windows, fading and shrinking in place (in front of the live windows).
    fn push_closing_windows(
        &self,
        renderer: &mut GlesRenderer,
        elements: &mut Vec<OutputRenderElement>,
        views: &[crate::shell::overview::WsView],
        output_geo: Rectangle<i32, Logical>,
        in_overview: bool,
        scale: Scale<f64>,
    ) {
        use crate::shell::closing::CLOSE_SCALE;
        let now = self.start_time.elapsed();
        let full = Rectangle::from_size(output_geo.size.to_f64());
        for closing in self.closing.iter().rev() {
            let (tile, s) = match closing.workspace {
                None if in_overview => continue,
                None => (full, 1.0),
                Some(ws) => match views.iter().find(|v| v.id == Some(ws)) {
                    Some(v) => (v.rect, v.scale),
                    None => continue,
                },
            };
            let p = closing.progress(now);
            let k = 1.0 - (1.0 - CLOSE_SCALE) * p;
            let mut rect = closing.rect;
            let center = rect.loc + rect.size.to_point().downscale(2.0);
            rect.size = rect.size.upscale(k);
            rect.loc = center - rect.size.to_point().downscale(2.0);
            let target =
                Rectangle::new(tile.loc + (rect.loc - output_geo.loc.to_f64()).upscale(s), rect.size.upscale(s));
            let element = closing.element(renderer, target, (1.0 - p) as f32, scale);
            if let Some(e) = CropRenderElement::from_element(element, scale, tile.to_physical_precise_round(scale)) {
                elements.push(OutputRenderElement::Closing(e));
            }
        }
    }

    /// Overview tile backgrounds and the selection ring (front to back). Workspaces with
    /// windows get a half-transparent tile, empty ones (the border around them) a
    /// fainter one, and the tile under a dragged window is tinted. Tiles and the ring
    /// round their corners by `overview.corner_radius` (square if the shaders failed).
    fn overview_backdrop(
        &self,
        views: &[crate::shell::overview::WsView],
        shaders: Option<&crate::shaders::Shaders>,
        alpha: f32,
        scale: Scale<f64>,
    ) -> Vec<OutputRenderElement> {
        let now = self.start_time.elapsed();
        let radius = self.overview_tile_radius(now);
        let drop_target = self.drop_target();
        let style = |v: &crate::shell::overview::WsView| match () {
            _ if drop_target == Some(v.coord) => (DROP_TILE, alpha * DROP_TILE_ALPHA),
            _ if v.occupied => (TILE_BG, alpha * ACTIVE_TILE_ALPHA),
            _ => (TILE_BG, alpha * EMPTY_TILE_ALPHA),
        };
        let mut ui = self.overview_ui.borrow_mut();
        let ui = &mut *ui;
        let mut out = Vec::new();

        let Some(shaders) = shaders else {
            // Square fallback.
            if let Some(r) = self.selection_rect(now) {
                out.extend(outline(&mut ui.ring, grow(r, RING_WIDTH), RING_WIDTH, RING, alpha, scale));
            }
            for v in views {
                let (color, a) = style(v);
                let buf = ui.tiles.entry(v.coord).or_default();
                out.push(OutputRenderElement::Solid(solid(buf, v.rect, color, a, scale)));
            }
            ui.tiles.retain(|c, _| views.iter().any(|v| v.coord == *c));
            return out;
        };

        let shape = |cache: &mut ssd::CachedShader,
                     rect: Rectangle<f64, Logical>,
                     r: f64,
                     stroke: f64,
                     color: [f32; 4],
                     a: f32| {
            let r = r as f32;
            OutputRenderElement::Shape(cache.get(
                &shaders.rounded_rect,
                rect.to_i32_round(),
                vec![
                    Uniform::new("color", (color[0], color[1], color[2], color[3])),
                    Uniform::new("radii", (r, r, r, r)),
                    Uniform::new("extend", 0.0f32),
                    Uniform::new("stroke", stroke as f32),
                ],
                a,
            ))
        };
        // Selection ring (an outline, so it doesn't show through transparent tiles),
        // hugging the tile's rounded corners.
        if let Some(r) = self.selection_rect(now) {
            out.push(shape(&mut ui.ring_shape, grow(r, RING_WIDTH), radius + RING_WIDTH, RING_WIDTH, RING, alpha));
        }
        for v in views {
            let (color, a) = style(v);
            let cache = ui.tile_shapes.entry(v.coord).or_default();
            out.push(shape(cache, v.rect, radius, 0.0, color, a));
        }
        ui.tile_shapes.retain(|c, _| views.iter().any(|v| v.coord == *c));
        out
    }
}

/// `rect` grown by `by` on every side.
fn grow(rect: Rectangle<f64, Logical>, by: f64) -> Rectangle<f64, Logical> {
    Rectangle::new(rect.loc - Point::from((by, by)), rect.size + Size::from((2.0 * by, 2.0 * by)))
}

/// A rectangle's outline, `width` thick, drawn inside `rect`.
fn outline(
    bufs: &mut [SolidColorBuffer; 4],
    rect: Rectangle<f64, Logical>,
    width: f64,
    color: [f32; 4],
    alpha: f32,
    scale: Scale<f64>,
) -> Vec<OutputRenderElement> {
    let (x, y, w, h) = (rect.loc.x, rect.loc.y, rect.size.w, rect.size.h);
    let sides = [
        Rectangle::new((x, y).into(), (w, width).into()),
        Rectangle::new((x, y + h - width).into(), (w, width).into()),
        Rectangle::new((x, y + width).into(), (width, h - 2.0 * width).into()),
        Rectangle::new((x + w - width, y + width).into(), (width, h - 2.0 * width).into()),
    ];
    bufs.iter_mut().zip(sides).map(|(b, r)| OutputRenderElement::Solid(solid(b, r, color, alpha, scale))).collect()
}

impl XrossState {
    /// The workspace grid as a small map in the middle of the output, laid out like the
    /// overview: empty workspaces dim, occupied ones grey, the current one blue.
    fn workspace_osd_elements(
        &self,
        output_geo: Rectangle<i32, Logical>,
        scale: Scale<f64>,
    ) -> Vec<SolidColorRenderElement> {
        let (cells, (x0, y0, x1, y1)) = self.osd_cells();
        let (cols, rows) = (x1 - x0 + 1, y1 - y0 + 1);
        let size = Size::<i32, Logical>::from((
            cols * OSD_CELL.0 + (cols - 1) * OSD_GAP + 2 * OSD_PAD,
            rows * OSD_CELL.1 + (rows - 1) * OSD_GAP + 2 * OSD_PAD,
        ));
        // Relative to the output.
        let origin = Point::<i32, Logical>::from(((output_geo.size.w - size.w) / 2, (output_geo.size.h - size.h) / 2));
        let phys = |p: Point<i32, Logical>| -> Point<i32, Physical> { p.to_physical_precise_round(scale) };

        let mut bufs = self.ws_osd.borrow_mut();
        let bufs = &mut *bufs;
        bufs.cells.resize_with((cols * rows) as usize, SolidColorBuffer::default);
        let mut out = Vec::with_capacity(bufs.cells.len() + 1);
        for y in y0..=y1 {
            for x in x0..=x1 {
                let color = match cells.iter().find(|(c, ..)| *c == (x, y)) {
                    Some((_, _, true)) => OSD_CURRENT,
                    Some((_, true, _)) => OSD_ACTIVE,
                    Some(_) => OSD_EMPTY,
                    None => continue,
                };
                let (cx, cy) = (x - x0, y - y0);
                let buf = &mut bufs.cells[(cy * cols + cx) as usize];
                buf.update(OSD_CELL, color);
                let loc = origin
                    + Point::from((OSD_PAD + cx * (OSD_CELL.0 + OSD_GAP), OSD_PAD + cy * (OSD_CELL.1 + OSD_GAP)));
                out.push(SolidColorRenderElement::from_buffer(buf, phys(loc), scale, 1.0, Kind::Unspecified));
            }
        }
        bufs.bg.update(size, OSD_BG);
        out.push(SolidColorRenderElement::from_buffer(&bufs.bg, phys(origin), scale, 1.0, Kind::Unspecified));
        out
    }

    /// Per-frame housekeeping after rendering an output: frame callbacks and cleanup.
    pub fn post_render(&mut self, output: &Output) {
        let area = self.usable_area();
        if area != self.last_usable_area {
            self.last_usable_area = area;
            self.relayout();
        }

        let now = self.start_time.elapsed();
        self.tick_camera();
        self.tick_overview();
        self.tick_closing();
        tick_window_animations(self.space.elements(), now);

        // A frame without any windows is on screen now, so a pending lock is safe.
        if self.is_locked() {
            self.confirm_session_lock();
            if let Some(surface) = self.lock_surface() {
                smithay::desktop::utils::send_frames_surface_tree(
                    surface,
                    output,
                    now,
                    Some(std::time::Duration::ZERO),
                    |_, _| Some(output.clone()),
                );
            }
        }

        // Frames for every window on screen, including neighbours sliding in (minimized
        // ones only while the overview shows them).
        let throttle = Some(std::time::Duration::ZERO);
        let in_view: Vec<_> = self.workspace_views(now).into_iter().filter_map(|v| v.id).collect();
        for window in self.space.elements() {
            let shown = !is_minimized(window) || self.overview_active();
            if shown && workspace_of(window).is_none_or(|ws| in_view.contains(&ws)) {
                window.send_frame(output, now, throttle, |_, _| Some(output.clone()));
            }
        }
        for layer in layer_map_for_output(output).layers() {
            smithay::desktop::utils::send_frames_surface_tree(layer.wl_surface(), output, now, throttle, |_, _| {
                Some(output.clone())
            });
        }
        if let smithay::input::pointer::CursorImageStatus::Surface(surface) = &self.cursor_status {
            smithay::desktop::utils::send_frames_surface_tree(surface, output, now, throttle, |_, _| {
                Some(output.clone())
            });
        }

        self.space.refresh();
        self.popups.cleanup();
        layer_map_for_output(output).cleanup();
        let _ = self.display_handle.flush_clients();
    }
}

impl XrossState {
    /// Presentation-time feedback for everything drawn on `output` this frame; the
    /// backend marks it presented at vblank (or discards it if nothing was shown).
    pub fn presentation_feedback(&self, output: &Output) -> smithay::desktop::utils::OutputPresentationFeedback {
        use smithay::{
            desktop::utils::{OutputPresentationFeedback, take_presentation_feedback_surface_tree},
            reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind,
        };
        let mut feedback = OutputPresentationFeedback::new(output);
        let on_output = |_: &_, _: &_| Some(output.clone());
        let no_flags = |_: &_, _: &_| Kind::empty();

        if let Some(surface) = self.lock_surface() {
            take_presentation_feedback_surface_tree(surface, &mut feedback, on_output, no_flags);
            return feedback;
        }
        let now = self.start_time.elapsed();
        let in_view: Vec<_> = self.workspace_views(now).into_iter().filter_map(|v| v.id).collect();
        for window in self.space.elements() {
            if workspace_of(window).is_none_or(|ws| in_view.contains(&ws)) {
                window.take_presentation_feedback(&mut feedback, on_output, no_flags);
            }
        }
        for layer in layer_map_for_output(output).layers() {
            layer.take_presentation_feedback(&mut feedback, on_output, no_flags);
        }
        feedback
    }
}
