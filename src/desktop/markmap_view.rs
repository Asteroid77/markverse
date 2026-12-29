//! Native GPUI Markmap preview cards (for inline ```` ```markmap ```` blocks) and
//! full-canvas interactive whole-document Mindmap View (`View → Mindmap`).

use super::{assets::icon, theme::Palette, writer::Writer};
use crate::markmap::{
    LayoutNode, MarkmapLayout, MarkmapLayoutMode, MarkmapPalette, MarkmapStyle, NodeSide,
    layout_markmap, parse_markmap_tree, render_markmap_markdown_svg, render_markmap_svg_with_style,
};
use crate::preferences::UiLanguage;
use gpui_kit::{
    component::{
        Sizable,
        button::{Button, ButtonVariants},
    },
    prelude::*,
    *,
};
use std::{
    cell::Cell,
    collections::{HashMap, HashSet},
    hash::{DefaultHasher, Hash, Hasher},
    rc::Rc,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

/// Convert a MarkVerse [`Palette`] into a [`MarkmapPalette`].
pub(super) fn markmap_palette_from(p: Palette) -> MarkmapPalette {
    MarkmapPalette::from_theme(p.paper, p.rail, p.ink, p.muted, p.edge, p.accent, p.dark)
}

#[derive(Clone)]
pub(super) struct RenderedMarkmap {
    pub image: Arc<gpui_kit::Image>,
    pub width: f32,
    pub height: f32,
}

static MARKMAP_CACHE: OnceLock<Mutex<HashMap<u64, Option<RenderedMarkmap>>>> = OnceLock::new();

fn markmap_cache() -> &'static Mutex<HashMap<u64, Option<RenderedMarkmap>>> {
    MARKMAP_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cache_key(source: &str, p: Palette) -> u64 {
    let mut h = DefaultHasher::new();
    source.hash(&mut h);
    p.id.hash(&mut h);
    p.dark.hash(&mut h);
    h.finish()
}

/// Rasterize a ```` ```markmap ```` snippet (or whole document) to 2× HiDPI PNG bytes.
pub(super) fn rasterize_markmap_png(
    source: &str,
    fallback_title: &str,
    mode: MarkmapLayoutMode,
    p: Palette,
) -> Option<Vec<u8>> {
    if source.trim().is_empty() {
        return None;
    }
    let svg = render_markmap_markdown_svg(source, fallback_title, mode, markmap_palette_from(p));
    let (png, _, _) = super::mermaid_preview::rasterize_svg_via_gpui_png(&svg, Some(p.paper))?;
    Some(png)
}

/// Cached 2× HiDPI rasterization of an inline ```` ```markmap ```` block for GPUI display.
pub(super) fn cached_render_markmap(source: &str, p: Palette) -> Option<RenderedMarkmap> {
    if source.trim().is_empty() {
        return None;
    }
    let key = cache_key(source, p);
    if let Ok(guard) = markmap_cache().lock()
        && let Some(hit) = guard.get(&key)
    {
        return hit.clone();
    }
    let svg = render_markmap_markdown_svg(
        source,
        "Markmap",
        MarkmapLayoutMode::Right,
        markmap_palette_from(p),
    );
    let rendered = super::mermaid_preview::rasterize_svg_via_gpui_png(&svg, Some(p.paper)).map(
        |(png, w, h)| RenderedMarkmap {
            image: Arc::new(gpui_kit::Image::from_bytes(gpui_kit::ImageFormat::Png, png)),
            width: w,
            height: h,
        },
    );
    if let Ok(mut guard) = markmap_cache().lock() {
        if guard.len() >= 64 {
            guard.clear();
        }
        guard.insert(key, rendered.clone());
    }
    rendered
}

/// Render an inline ```` ```markmap ```` diagram card inside the visual prose canvas.
pub(super) fn render_markmap_preview(
    writer: &Writer,
    source: &str,
    node_pos: usize,
    p: Palette,
    cx: &mut Context<Writer>,
) -> Option<AnyElement> {
    let rendered = cached_render_markmap(source, p)?;
    let is_card_selected = writer.selected_image == Some(node_pos);
    let is_card_select_all = is_card_selected && writer.block_select_all_armed;
    let selected = writer.prose.is_block_selected(node_pos) || is_card_select_all;
    let group_id = SharedString::from(format!("markmap-preview-{node_pos}"));

    let avail_col = super::writer::effective_prose_column(
        writer.column,
        f32::from(writer.scroll.bounds().size.width),
    );
    let inner_max_w = (avail_col - 36.0).max(200.0);
    let scale = (inner_max_w / rendered.width).clamp(0.25, 1.0);
    let disp_w = (rendered.width * scale).max(120.0);
    let disp_h = (rendered.height * scale).max(64.0);

    let diagram_img = img(ImageSource::Image(rendered.image))
        .w(px(disp_w))
        .h(px(disp_h))
        .object_fit(ObjectFit::Contain);

    let lb_source_card = source.to_owned();
    let lb_source_btn = source.to_owned();
    let read_only = writer.read_only;
    let edit_tip = match writer.language {
        UiLanguage::ZhCn => "编辑源码",
        UiLanguage::ZhTw => "編輯原始碼",
        UiLanguage::Ja => "ソースを編集",
        UiLanguage::Ko => "소스 편집",
        UiLanguage::En => "Edit Source",
    };
    let zoom_tip = match writer.language {
        UiLanguage::ZhCn => "放大查看",
        UiLanguage::ZhTw => "放大檢視",
        UiLanguage::Ja => "拡大表示",
        UiLanguage::Ko => "확대 보기",
        UiLanguage::En => "Zoom View",
    };

    Some(
        div()
            .id(("markmap-preview", node_pos))
            .group(group_id.clone())
            .relative()
            .w_full()
            .my(px(10.))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |s, ev: &MouseDownEvent, w, c| {
                    c.stop_propagation();
                    s.slash = None;
                    if s.read_only {
                        c.emit(super::writer::Changed::Lightbox(
                            super::writer::LightboxContent::Markmap {
                                source: lb_source_card.clone(),
                                node_pos,
                            },
                        ));
                    } else if ev.click_count >= 2 && s.prose.focus_block(node_pos) {
                        s.selected_image = None;
                        s.block_select_all_armed = false;
                        s.caret_placed = true;
                        s.changed(w, c);
                        s.focus(w, c);
                    } else {
                        s.selected_image = Some(node_pos);
                        s.block_select_all_armed = false;
                        s.prose_overlay_dirty = true;
                        s.focus(w, c);
                        c.notify();
                    }
                }),
            )
            .child(
                div()
                    .w_full()
                    .px(px(16.))
                    .py(px(14.))
                    .rounded(px(8.))
                    .bg(rgb(p.paper))
                    .border_1()
                    .border_color(if selected || is_card_selected {
                        rgb(p.accent).into()
                    } else {
                        Hsla {
                            a: 0.65,
                            ..rgb(p.edge).into()
                        }
                    })
                    .flex()
                    .justify_center()
                    .child(div().w(px(disp_w)).h(px(disp_h)).child(diagram_img)),
            )
            .child(
                div()
                    .absolute()
                    .top(px(8.))
                    .right(px(8.))
                    .px(px(4.))
                    .py(px(2.))
                    .rounded(px(7.))
                    .bg(rgb(p.paper))
                    .border_1()
                    .border_color(Hsla {
                        a: 0.65,
                        ..rgb(p.edge).into()
                    })
                    .shadow_sm()
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .opacity(if is_card_selected { 1. } else { 0. })
                    .group_hover(group_id, |s| s.opacity(1.))
                    .on_mouse_down(MouseButton::Left, |_, _, c| c.stop_propagation())
                    .when(!read_only, |d| {
                        d.child(
                            Button::new(("markmap-edit", node_pos))
                                .cursor_pointer()
                                .ghost()
                                .h(px(24.))
                                .px(px(6.))
                                .rounded(px(5.))
                                .text_color(rgb(p.muted))
                                .tooltip(edit_tip)
                                .child(icon("edit").with_size(px(13.)))
                                .on_click(cx.listener(move |s, _, w, c| {
                                    if s.prose.focus_block(node_pos) {
                                        s.selected_image = None;
                                        s.caret_placed = true;
                                        s.changed(w, c);
                                        s.focus(w, c);
                                    }
                                })),
                        )
                    })
                    .child(
                        Button::new(("markmap-zoom", node_pos))
                            .cursor_pointer()
                            .ghost()
                            .h(px(24.))
                            .px(px(6.))
                            .rounded(px(5.))
                            .text_color(rgb(p.muted))
                            .tooltip(zoom_tip)
                            .child(icon("eye").with_size(px(13.)))
                            .on_click(cx.listener(move |_, _, _, c| {
                                c.emit(super::writer::Changed::Lightbox(
                                    super::writer::LightboxContent::Markmap {
                                        source: lb_source_btn.clone(),
                                        node_pos,
                                    },
                                ));
                            })),
                    ),
            )
            .into_any_element(),
    )
}

// ── Whole-Document Interactive Markmap View ───────────────────────────────────

/// Events emitted by [`MarkmapView`] back to [`super::workbench::Workbench`].
pub(super) enum MarkmapEvent {
    Close,
    JumpToLine(usize),
    CopyPng(String),
    ExportSvg(String),
    ExportPng(String),
}

/// Smooth layout transition animation (nodes glide + newly expanded branches bloom from parent).
struct LayoutAnim {
    started_at: Instant,
    duration: Duration,
    from_nodes: HashMap<u64, (f32, f32)>,
    from_dots: HashMap<u64, (f32, f32)>,
    bloom_origin: Option<(f32, f32)>,
}

/// Smooth camera transition animation for zoom buttons, Fit, depth switches, and layout toggles.
struct CameraAnim {
    started_at: Instant,
    duration: Duration,
    from_zoom: f32,
    to_zoom: f32,
    from_pan: (f32, f32),
    to_pan: (f32, f32),
}

/// Native GPUI interactive whole-document Mindmap canvas.
pub(super) struct MarkmapView {
    pub palette: Palette,
    pub language: UiLanguage,
    source_hash: u64,
    doc_title: String,
    markdown: String,
    layout_mode: MarkmapLayoutMode,
    style: MarkmapStyle,
    max_depth: Option<u8>,
    collapsed: HashSet<u64>,
    layout: MarkmapLayout,
    zoom: f32,
    pan: Point<Pixels>,
    dragging: Option<(Point<Pixels>, Point<Pixels>)>,
    /// Per-node manual `(dx, dy)` drag offsets in layout coordinates.
    node_offsets: HashMap<u64, (f32, f32)>,
    /// Active node drag: `(node_id, mouse_start, initial_offset)`.
    dragging_node: Option<(u64, Point<Pixels>, (f32, f32))>,
    layout_anim: Option<LayoutAnim>,
    camera_anim: Option<CameraAnim>,
    needs_fit: bool,
    viewport_bounds: Rc<Cell<Bounds<Pixels>>>,
    selected_node: Option<u64>,
}

impl EventEmitter<MarkmapEvent> for MarkmapView {}

impl MarkmapView {
    pub fn new(palette: Palette, language: UiLanguage) -> Self {
        let empty = parse_markmap_tree("", "Mindmap");
        let layout = layout_markmap(&empty, &HashSet::new(), MarkmapLayoutMode::Right, None);
        Self {
            palette,
            language,
            source_hash: 0,
            doc_title: String::new(),
            markdown: String::new(),
            layout_mode: MarkmapLayoutMode::Right,
            style: MarkmapStyle::Cards,
            max_depth: None,
            collapsed: HashSet::new(),
            layout,
            zoom: 1.0,
            pan: point(px(0.), px(0.)),
            dragging: None,
            node_offsets: HashMap::new(),
            dragging_node: None,
            layout_anim: None,
            camera_anim: None,
            needs_fit: true,
            viewport_bounds: Rc::new(Cell::new(Bounds::default())),
            selected_node: None,
        }
    }

    pub fn sync_document(
        &mut self,
        title: &str,
        markdown: &str,
        palette: Palette,
        language: UiLanguage,
    ) {
        self.palette = palette;
        self.language = language;
        let mut h = DefaultHasher::new();
        title.hash(&mut h);
        markdown.hash(&mut h);
        let next_hash = h.finish();
        if next_hash != self.source_hash {
            self.source_hash = next_hash;
            self.doc_title = title.to_owned();
            self.markdown = markdown.to_owned();
            self.rebuild_layout();
        }
    }

    pub fn request_fit(&mut self) {
        self.needs_fit = true;
    }

    fn rebuild_layout(&mut self) {
        let tree = parse_markmap_tree(&self.markdown, &self.doc_title);
        self.layout = layout_markmap(&tree, &self.collapsed, self.layout_mode, self.max_depth);
    }

    fn snapshot_visual_positions(
        &self,
        pan_shift_layout: (f32, f32),
        bloom_origin: Option<(f32, f32)>,
    ) -> LayoutAnim {
        let (cur, _, _) = self.compute_animated_layout();
        let (sx, sy) = pan_shift_layout;
        let from_nodes = cur
            .nodes
            .iter()
            .map(|n| (n.id, (n.x + sx, n.y + sy)))
            .collect();
        let from_dots = cur
            .nodes
            .iter()
            .filter_map(|n| n.fold_dot.map(|(fx, fy)| (n.id, (fx + sx, fy + sy))))
            .collect();
        LayoutAnim {
            started_at: Instant::now(),
            duration: Duration::from_millis(240),
            from_nodes,
            from_dots,
            bloom_origin: bloom_origin.map(|(bx, by)| (bx + sx, by + sy)),
        }
    }

    /// Compute the currently interpolated layout, per-node opacities, and whether animation is active.
    fn compute_animated_layout(&self) -> (MarkmapLayout, HashMap<u64, f32>, bool) {
        let mut target = self.layout.with_node_offsets(&self.node_offsets);
        let Some(anim) = &self.layout_anim else {
            target.recompute_edges_for_style(self.style);
            return (target, HashMap::new(), false);
        };
        let elapsed = anim.started_at.elapsed().as_secs_f32();
        let dur = anim.duration.as_secs_f32().max(0.001);
        let raw_t = (elapsed / dur).clamp(0.0, 1.0);
        if raw_t >= 1.0 {
            target.recompute_edges_for_style(self.style);
            return (target, HashMap::new(), false);
        }
        // Quartic ease-out matching Writer's smooth navigation curve.
        let ease = 1.0 - (1.0 - raw_t).powi(4);
        let fade_in = (raw_t * 1.55).clamp(0.0, 1.0);

        let id_to_parent: HashMap<u64, Option<u64>> =
            target.nodes.iter().map(|n| (n.id, n.parent_id)).collect();
        let mut opacities = HashMap::new();

        for n in &mut target.nodes {
            if let Some(&(fx, fy)) = anim.from_nodes.get(&n.id) {
                n.x = fx + (n.x - fx) * ease;
                n.y = fy + (n.y - fy) * ease;
                if let Some((tx, ty)) = n.fold_dot {
                    let (dfx, dfy) = anim
                        .from_dots
                        .get(&n.id)
                        .copied()
                        .unwrap_or((tx - (n.x - fx), ty - (n.y - fy)));
                    n.fold_dot = Some((dfx + (tx - dfx) * ease, dfy + (ty - dfy) * ease));
                }
            } else {
                // Newly revealed node: bloom smoothly outward from nearest previously-visible ancestor.
                let mut origin = anim.bloom_origin;
                let mut cur = n.parent_id;
                let mut guard = 0usize;
                while let Some(pid) = cur {
                    if guard > 64 {
                        break;
                    }
                    guard += 1;
                    if let Some(&pos) = anim.from_nodes.get(&pid) {
                        origin = Some(pos);
                        break;
                    }
                    cur = id_to_parent.get(&pid).copied().flatten();
                }
                if let Some((ox, oy)) = origin {
                    let dx = (ox - n.x) * (1.0 - ease);
                    let dy = (oy - n.y) * (1.0 - ease);
                    n.x += dx;
                    n.y += dy;
                    if let Some((ref mut dfx, ref mut dfy)) = n.fold_dot {
                        *dfx += dx;
                        *dfy += dy;
                    }
                }
                opacities.insert(n.id, fade_in);
            }
        }
        target.recompute_edges_for_style(self.style);
        (target, opacities, true)
    }

    fn fit_to_viewport(&mut self, animated: bool) {
        let had_offsets = !self.node_offsets.is_empty();
        let prev_anim =
            (animated && had_offsets).then(|| self.snapshot_visual_positions((0.0, 0.0), None));
        self.node_offsets.clear();
        let vp = self.viewport_bounds.get();
        let vw = f32::from(vp.size.width);
        let vh = f32::from(vp.size.height);
        if vw < 80.0 || vh < 80.0 {
            return;
        }
        let fit_z = ((vw - 72.0) / self.layout.width)
            .min((vh - 110.0) / self.layout.height)
            .clamp(0.30, 1.15);
        let scaled_w = self.layout.width * fit_z;
        let scaled_h = self.layout.height * fit_z;
        let target_pan = ((vw - scaled_w) * 0.5, (vh - scaled_h) * 0.5);
        if animated {
            self.camera_anim = Some(CameraAnim {
                started_at: Instant::now(),
                duration: Duration::from_millis(220),
                from_zoom: self.zoom,
                to_zoom: fit_z,
                from_pan: (f32::from(self.pan.x), f32::from(self.pan.y)),
                to_pan: target_pan,
            });
            if let Some(anim) = prev_anim {
                self.layout_anim = Some(anim);
            }
        } else {
            self.camera_anim = None;
            self.zoom = fit_z;
            self.pan = point(px(target_pan.0), px(target_pan.1));
        }
        self.needs_fit = false;
    }

    fn set_zoom_centered(&mut self, next_zoom: f32) {
        let base_zoom = self
            .camera_anim
            .as_ref()
            .map(|c| c.to_zoom)
            .unwrap_or(self.zoom);
        let base_pan = self
            .camera_anim
            .as_ref()
            .map(|c| c.to_pan)
            .unwrap_or((f32::from(self.pan.x), f32::from(self.pan.y)));
        let clamped = next_zoom.clamp(0.25, 2.50);
        let vp = self.viewport_bounds.get();
        let cx = f32::from(vp.size.width) * 0.5;
        let cy = f32::from(vp.size.height) * 0.5;
        let target_pan = if cx > 10.0 && cy > 10.0 {
            let ratio = clamped / base_zoom;
            (
                cx - (cx - base_pan.0) * ratio,
                cy - (cy - base_pan.1) * ratio,
            )
        } else {
            base_pan
        };
        self.camera_anim = Some(CameraAnim {
            started_at: Instant::now(),
            duration: Duration::from_millis(160),
            from_zoom: self.zoom,
            to_zoom: clamped,
            from_pan: (f32::from(self.pan.x), f32::from(self.pan.y)),
            to_pan: target_pan,
        });
    }

    fn toggle_fold(&mut self, node_id: u64) {
        self.camera_anim = None;
        // Snapshot the current visual state so siblings glide and expanded children bloom
        // from their exact on-screen positions with zero jump.
        let (old_visual, _, _) = self.compute_animated_layout();
        let old_pos = old_visual
            .nodes
            .iter()
            .find(|n| n.id == node_id)
            .map(|n| (n.x, n.y + n.h * 0.5));
        let old_box_origin = old_visual
            .nodes
            .iter()
            .find(|n| n.id == node_id)
            .map(|n| (n.x, n.y));

        // Clear global depth cap when user manually toggles an individual branch.
        if self.max_depth.is_some() {
            let currently_collapsed: Vec<u64> = self
                .layout
                .nodes
                .iter()
                .filter(|n| n.collapsed)
                .map(|n| n.id)
                .collect();
            self.collapsed = currently_collapsed.into_iter().collect();
            self.max_depth = None;
        }
        let expanding = self.collapsed.remove(&node_id);
        if !expanding {
            self.collapsed.insert(node_id);
        }
        self.rebuild_layout();

        let new_effective = self.layout.with_node_offsets(&self.node_offsets);
        let old_pan = self.pan;
        let mut pinned_pan = old_pan;
        let mut pan_shift_layout = (0.0_f32, 0.0_f32);
        if let Some((old_x, old_y)) = old_pos
            && let Some(new_node) = new_effective.nodes.iter().find(|n| n.id == node_id)
        {
            let new_x = new_node.x;
            let new_y = new_node.y + new_node.h * 0.5;
            let dx_layout = old_x - new_x;
            let dy_layout = old_y - new_y;
            pinned_pan = point(
                old_pan.x + px(dx_layout * self.zoom),
                old_pan.y + px(dy_layout * self.zoom),
            );
            // Express previous node positions in the new pan's coordinate space so frame 0
            // matches the exact previous screen pixels.
            pan_shift_layout = (-dx_layout, -dy_layout);
        }

        // If expanding causes the mindmap to spill outside the viewport safe area,
        // smoothly pan (and gently zoom out if needed) back to center instead of clipping.
        let mut auto_recentered = false;
        if expanding && !new_effective.nodes.is_empty() {
            let vp = self.viewport_bounds.get();
            let vw = f32::from(vp.size.width);
            let vh = f32::from(vp.size.height);
            if vw > 120.0 && vh > 120.0 {
                let mut min_x = f32::INFINITY;
                let mut max_x = f32::NEG_INFINITY;
                let mut min_y = f32::INFINITY;
                let mut max_y = f32::NEG_INFINITY;
                for n in &new_effective.nodes {
                    min_x = min_x.min(n.x);
                    max_x = max_x.max(n.x + n.w);
                    min_y = min_y.min(n.y);
                    max_y = max_y.max(n.y + n.h);
                }
                let ppx = f32::from(pinned_pan.x);
                let ppy = f32::from(pinned_pan.y);
                let sx0 = ppx + min_x * self.zoom;
                let sx1 = ppx + max_x * self.zoom;
                let sy0 = ppy + min_y * self.zoom;
                let sy1 = ppy + max_y * self.zoom;
                let pad_x = 40.0;
                let pad_top = 56.0;
                let pad_bottom = 68.0;
                if sx0 < pad_x || sx1 > vw - pad_x || sy0 < pad_top || sy1 > vh - pad_bottom {
                    let tree_w = (max_x - min_x).max(1.0);
                    let tree_h = (max_y - min_y).max(1.0);
                    let fit_z = ((vw - 72.0) / tree_w)
                        .min((vh - 110.0) / tree_h)
                        .clamp(0.30, self.zoom);
                    let target_pan = (
                        (vw - tree_w * fit_z) * 0.5 - min_x * fit_z,
                        (vh - tree_h * fit_z) * 0.5 - min_y * fit_z,
                    );
                    self.camera_anim = Some(CameraAnim {
                        started_at: Instant::now(),
                        duration: Duration::from_millis(260),
                        from_zoom: self.zoom,
                        to_zoom: fit_z,
                        from_pan: (f32::from(old_pan.x), f32::from(old_pan.y)),
                        to_pan: target_pan,
                    });
                    // Keep self.pan at old_pan as CameraAnim's start frame so frame 0 has zero jump.
                    pan_shift_layout = (0.0, 0.0);
                    auto_recentered = true;
                }
            }
        }
        if !auto_recentered {
            self.pan = pinned_pan;
        }

        let (sx, sy) = pan_shift_layout;
        self.layout_anim = Some(LayoutAnim {
            started_at: Instant::now(),
            duration: Duration::from_millis(240),
            from_nodes: old_visual
                .nodes
                .iter()
                .map(|n| (n.id, (n.x + sx, n.y + sy)))
                .collect(),
            from_dots: old_visual
                .nodes
                .iter()
                .filter_map(|n| n.fold_dot.map(|(fx, fy)| (n.id, (fx + sx, fy + sy))))
                .collect(),
            bloom_origin: old_box_origin.map(|(bx, by)| (bx + sx, by + sy)),
        });
    }

    fn set_depth_limit(&mut self, depth: Option<u8>) {
        let anim = self.snapshot_visual_positions((0.0, 0.0), None);
        self.max_depth = depth;
        self.collapsed.clear();
        self.rebuild_layout();
        self.fit_to_viewport(true);
        self.layout_anim = Some(anim);
    }

    fn toggle_layout_mode(&mut self) {
        let anim = self.snapshot_visual_positions((0.0, 0.0), None);
        self.layout_mode = match self.layout_mode {
            MarkmapLayoutMode::Right => MarkmapLayoutMode::Balanced,
            MarkmapLayoutMode::Balanced => MarkmapLayoutMode::Right,
        };
        self.rebuild_layout();
        self.fit_to_viewport(true);
        self.layout_anim = Some(anim);
    }

    fn cycle_style(&mut self) {
        self.style = self.style.next();
    }

    fn current_svg(&self) -> String {
        let effective = self.layout.with_node_offsets(&self.node_offsets);
        render_markmap_svg_with_style(&effective, markmap_palette_from(self.palette), self.style)
    }
}

struct MarkmapStrings {
    back_to_edit: &'static str,
    fit: &'static str,
    all: &'static str,
    layout_right: &'static str,
    layout_balanced: &'static str,
    copy_img: &'static str,
    empty_title: &'static str,
    empty_hint: &'static str,
    dblclick_hint: &'static str,
}

fn strings(lang: UiLanguage) -> MarkmapStrings {
    match lang {
        UiLanguage::ZhCn => MarkmapStrings {
            back_to_edit: "返回编辑",
            fit: "适应画布",
            all: "全部",
            layout_right: "向右",
            layout_balanced: "均衡",
            copy_img: "复制图片",
            empty_title: "当前文档还没有标题或列表结构",
            empty_hint: "使用 # 标题或 - 列表组织内容，思维导图会自动实时生成",
            dblclick_hint: "拖拽平移 · 滚轮缩放 · 双击节点跳转正文",
        },
        UiLanguage::ZhTw => MarkmapStrings {
            back_to_edit: "返回編輯",
            fit: "適應畫布",
            all: "全部",
            layout_right: "向右",
            layout_balanced: "均衡",
            copy_img: "複製圖片",
            empty_title: "目前文件尚未包含標題或清單結構",
            empty_hint: "使用 # 標題或 - 清單組織內容，心智圖會自動即時產生",
            dblclick_hint: "拖曳平移 · 滾輪縮放 · 雙擊節點跳轉正文",
        },
        UiLanguage::Ja => MarkmapStrings {
            back_to_edit: "編集に戻る",
            fit: "全体表示",
            all: "すべて",
            layout_right: "右展開",
            layout_balanced: "左右均等",
            copy_img: "画像コピー",
            empty_title: "見出しまたはリストがまだありません",
            empty_hint: "# 見出しや - リストで構造を書くとマインドマップが自動生成されます",
            dblclick_hint: "ドラッグで移動 · スクロールで拡大縮小 · ダブルクリックで本文へ移動",
        },
        UiLanguage::Ko => MarkmapStrings {
            back_to_edit: "편집으로 돌아가기",
            fit: "화면 맞춤",
            all: "전체",
            layout_right: "오른쪽",
            layout_balanced: "양쪽 균형",
            copy_img: "이미지 복사",
            empty_title: "제목이나 목록 구조가 아직 없습니다",
            empty_hint: "# 제목이나 - 목록으로 구조를 작성하면 마인드맵이 자동으로 생성됩니다",
            dblclick_hint: "드래그 이동 · 스크롤 확대/축소 · 노드 더블클릭으로 본문 이동",
        },
        UiLanguage::En => MarkmapStrings {
            back_to_edit: "Back to Editor",
            fit: "Fit to Canvas",
            all: "All",
            layout_right: "Right",
            layout_balanced: "Balanced",
            copy_img: "Copy PNG",
            empty_title: "No headings or lists yet",
            empty_hint: "Structure your note with # headings or - lists to build a live mindmap",
            dblclick_hint: "Drag to pan · Scroll to zoom · Double-click a node to jump",
        },
    }
}

impl Render for MarkmapView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.needs_fit && f32::from(self.viewport_bounds.get().size.width) > 80.0 {
            self.fit_to_viewport(false);
        }

        // Advance smooth camera animation if active.
        let mut animating = false;
        if let Some(cam) = &self.camera_anim {
            let elapsed = cam.started_at.elapsed().as_secs_f32();
            let dur = cam.duration.as_secs_f32().max(0.001);
            let raw_t = (elapsed / dur).clamp(0.0, 1.0);
            let ease = 1.0 - (1.0 - raw_t).powi(4);
            self.zoom = cam.from_zoom + (cam.to_zoom - cam.from_zoom) * ease;
            let px_x = cam.from_pan.0 + (cam.to_pan.0 - cam.from_pan.0) * ease;
            let px_y = cam.from_pan.1 + (cam.to_pan.1 - cam.from_pan.1) * ease;
            self.pan = point(px(px_x), px(px_y));
            if raw_t < 1.0 {
                animating = true;
            } else {
                self.camera_anim = None;
            }
        }

        let p = self.palette;
        let fp = p.floating();
        let mp = markmap_palette_from(p);
        let s = strings(self.language);
        let is_empty = self.layout.total_nodes <= 1;

        let bounds_probe_cell = self.viewport_bounds.clone();
        let (effective_layout, node_opacities, layout_animating) = self.compute_animated_layout();
        if !layout_animating && self.layout_anim.is_some() {
            self.layout_anim = None;
        }
        if animating || layout_animating {
            window.request_animation_frame();
        }
        let edges = effective_layout.edges.clone();
        let style = self.style;
        let zoom = self.zoom;
        let pan = self.pan;
        let edge_opacities = node_opacities.clone();
        let child_colors: HashMap<u64, u32> = effective_layout
            .nodes
            .iter()
            .map(|n| (n.id, mp.underline_color(n.id, n.branch_idx, n.depth)))
            .collect();
        let node_boxes: HashMap<u64, (f32, f32, f32, f32)> = effective_layout
            .nodes
            .iter()
            .map(|n| (n.id, (n.x, n.y, n.w, n.h)))
            .collect();
        // For `Underline` style, paint each node's horizontal underline on the exact same GPU
        // path canvas as the Bézier connectors so lines meet with zero pixel step at any zoom.
        let underline_segments: Vec<(u64, f32, f32, f32, f32, u32)> =
            if style == MarkmapStyle::Underline {
                effective_layout
                    .nodes
                    .iter()
                    .map(|n| {
                        let uy = n.y + n.h - 1.0;
                        let sw = if n.depth == 0 {
                            2.1
                        } else if n.depth == 1 {
                            1.7
                        } else {
                            1.45
                        };
                        let col = mp.underline_color(n.id, n.branch_idx, n.depth);
                        (n.id, n.x, n.x + n.w, uy, sw, col)
                    })
                    .collect()
            } else {
                Vec::new()
            };

        // Layer 1: Smooth cubic Bézier (or orthogonal elbow) connectors painted natively on GPU.
        let edge_canvas = canvas(
            move |bounds, _, _| {
                bounds_probe_cell.set(bounds);
                bounds
            },
            move |bounds, _, window, _| {
                let ox = f32::from(bounds.origin.x + pan.x);
                let oy = f32::from(bounds.origin.y + pan.y);
                for &(nid, x0, x1, uy, sw, raw_rgb) in &underline_segments {
                    let mut builder = PathBuilder::stroke(px((sw * zoom).max(1.2)));
                    builder.move_to(point(px(ox + x0 * zoom), px(oy + uy * zoom)));
                    builder.line_to(point(px(ox + x1 * zoom), px(oy + uy * zoom)));
                    if let Ok(path) = builder.build() {
                        let fade = edge_opacities.get(&nid).copied().unwrap_or(1.0);
                        let col = Hsla {
                            a: 0.90 * fade,
                            ..rgb(raw_rgb).into()
                        };
                        window.paint_path(path, col);
                    }
                }
                for e in &edges {
                    let sw = match style {
                        MarkmapStyle::Underline => (e.stroke_width * 0.90).clamp(1.45, 2.0),
                        MarkmapStyle::Elbow => 1.5,
                        _ => e.stroke_width,
                    };
                    let mut builder = PathBuilder::stroke(px((sw * zoom).max(1.2)));
                    let p0 = point(px(ox + e.x0 * zoom), px(oy + e.y0 * zoom));
                    let p1 = point(px(ox + e.x1 * zoom), px(oy + e.y1 * zoom));
                    if style == MarkmapStyle::Elbow {
                        if let (Some(&(px0, py0, pw, ph)), Some(&(cx0, cy0, cw, ch))) =
                            (node_boxes.get(&e.parent_id), node_boxes.get(&e.child_id))
                        {
                            let h_overlap = px0 < cx0 + cw + 10.0 && cx0 < px0 + pw + 10.0;
                            if h_overlap {
                                // Child was dragged above/below parent: route cleanly top/bottom.
                                let pmx = ox + (px0 + pw * 0.5) * zoom;
                                let cmx = ox + (cx0 + cw * 0.5) * zoom;
                                let (sy, ey) = if cy0 + ch * 0.5 < py0 + ph * 0.5 {
                                    (oy + py0 * zoom, oy + (cy0 + ch) * zoom)
                                } else {
                                    (oy + (py0 + ph) * zoom, oy + cy0 * zoom)
                                };
                                let my = (sy + ey) * 0.5;
                                builder.move_to(point(px(pmx), px(sy)));
                                builder.line_to(point(px(pmx), px(my)));
                                builder.line_to(point(px(cmx), px(my)));
                                builder.line_to(point(px(cmx), px(ey)));
                            } else {
                                // Shared crisp vertical trunk 22px outside parent edge.
                                let dir = if e.x1 >= e.x0 { 1.0 } else { -1.0 };
                                let trunk_offset = 22.0_f32.min((e.x1 - e.x0).abs() * 0.5);
                                let mx = ox + (e.x0 + trunk_offset * dir) * zoom;
                                builder.move_to(p0);
                                builder.line_to(point(px(mx), p0.y));
                                builder.line_to(point(px(mx), p1.y));
                                builder.line_to(p1);
                            }
                        } else {
                            let mx = ox + (e.x0 + e.x1) * 0.5 * zoom;
                            builder.move_to(p0);
                            builder.line_to(point(px(mx), p0.y));
                            builder.line_to(point(px(mx), p1.y));
                            builder.line_to(p1);
                        }
                    } else {
                        builder.move_to(p0);
                        builder.cubic_bezier_to(
                            p1,
                            point(px(ox + e.cx0 * zoom), px(oy + e.cy0 * zoom)),
                            point(px(ox + e.cx1 * zoom), px(oy + e.cy1 * zoom)),
                        );
                    }
                    if let Ok(path) = builder.build() {
                        let fade = edge_opacities.get(&e.child_id).copied().unwrap_or(1.0);
                        let raw_rgb = match style {
                            MarkmapStyle::Underline => child_colors
                                .get(&e.child_id)
                                .copied()
                                .unwrap_or_else(|| mp.branch_color(e.branch_idx)),
                            MarkmapStyle::Elbow => p.muted,
                            MarkmapStyle::Cards | MarkmapStyle::Pills => {
                                mp.branch_color(e.branch_idx)
                            }
                        };
                        let alpha = if style == MarkmapStyle::Elbow {
                            0.65
                        } else {
                            0.85
                        };
                        let col = Hsla {
                            a: alpha * fade,
                            ..rgb(raw_rgb).into()
                        };
                        window.paint_path(path, col);
                    }
                }
            },
        )
        .absolute()
        .inset_0();

        // Layer 2: Crisp GPUI node cards + interactive fold dots.
        let dragging_node_id = self.dragging_node.map(|(id, _, _)| id);
        let mut nodes_layer = div().absolute().inset_0();
        for (idx, n) in effective_layout.nodes.iter().enumerate() {
            let node_opacity = node_opacities.get(&n.id).copied().unwrap_or(1.0);
            nodes_layer = nodes_layer.child(render_node_element(
                idx,
                n,
                style,
                zoom,
                pan,
                p,
                mp,
                self.selected_node == Some(n.id),
                dragging_node_id == Some(n.id),
                node_opacity,
                cx,
            ));
        }

        let depth_btn = |id: &'static str,
                         label: &'static str,
                         target: Option<u8>,
                         active: bool,
                         cx: &mut Context<Self>| {
            Button::new(id)
                .cursor_pointer()
                .ghost()
                .h(px(26.))
                .px(px(8.))
                .rounded(px(6.))
                .text_size(px(11.5))
                .when(active, |b| {
                    b.bg(fp.accent_soft(if fp.dark { 0.24 } else { 0.14 }))
                        .text_color(rgb(fp.accent))
                })
                .when(!active, |b| b.text_color(rgb(fp.muted)))
                .label(label)
                .on_click(cx.listener(move |this, _, _, c| {
                    this.set_depth_limit(target);
                    c.notify();
                }))
        };

        let zoom_pct = format!("{}%", (self.zoom * 100.0).round() as u32);
        let layout_label = match self.layout_mode {
            MarkmapLayoutMode::Right => s.layout_right,
            MarkmapLayoutMode::Balanced => s.layout_balanced,
        };
        let (style_label, style_tip) = match (self.language, self.style) {
            (UiLanguage::ZhCn, MarkmapStyle::Cards) => {
                ("卡片", "切换样式：卡片 / 线条 / 彩块 / 折线")
            }
            (UiLanguage::ZhCn, MarkmapStyle::Underline) => {
                ("线条", "切换样式：卡片 / 线条 / 彩块 / 折线")
            }
            (UiLanguage::ZhCn, MarkmapStyle::Pills) => {
                ("彩块", "切换样式：卡片 / 线条 / 彩块 / 折线")
            }
            (UiLanguage::ZhCn, MarkmapStyle::Elbow) => {
                ("折线", "切换样式：卡片 / 线条 / 彩块 / 折线")
            }
            (UiLanguage::ZhTw, MarkmapStyle::Cards) => {
                ("卡片", "切換樣式：卡片 / 線條 / 彩塊 / 折線")
            }
            (UiLanguage::ZhTw, MarkmapStyle::Underline) => {
                ("線條", "切換樣式：卡片 / 線條 / 彩塊 / 折線")
            }
            (UiLanguage::ZhTw, MarkmapStyle::Pills) => {
                ("彩塊", "切換樣式：卡片 / 線條 / 彩塊 / 折線")
            }
            (UiLanguage::ZhTw, MarkmapStyle::Elbow) => {
                ("折線", "切換樣式：卡片 / 線條 / 彩塊 / 折線")
            }
            (UiLanguage::Ja, MarkmapStyle::Cards) => ("カード", "スタイル切替"),
            (UiLanguage::Ja, MarkmapStyle::Underline) => ("ライン", "スタイル切替"),
            (UiLanguage::Ja, MarkmapStyle::Pills) => ("ピル", "スタイル切替"),
            (UiLanguage::Ja, MarkmapStyle::Elbow) => ("折れ線", "スタイル切替"),
            (UiLanguage::Ko, MarkmapStyle::Cards) => ("카드", "스타일 전환"),
            (UiLanguage::Ko, MarkmapStyle::Underline) => ("라인", "스타일 전환"),
            (UiLanguage::Ko, MarkmapStyle::Pills) => ("필", "스타일 전환"),
            (UiLanguage::Ko, MarkmapStyle::Elbow) => ("직각선", "스타일 전환"),
            (UiLanguage::En, MarkmapStyle::Cards) => {
                ("Cards", "Switch Style: Cards / Line / Pills / Elbow")
            }
            (UiLanguage::En, MarkmapStyle::Underline) => {
                ("Line", "Switch Style: Cards / Line / Pills / Elbow")
            }
            (UiLanguage::En, MarkmapStyle::Pills) => {
                ("Pills", "Switch Style: Cards / Line / Pills / Elbow")
            }
            (UiLanguage::En, MarkmapStyle::Elbow) => {
                ("Elbow", "Switch Style: Cards / Line / Pills / Elbow")
            }
        };

        div()
            .id("markmap-canvas-root")
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .bg(rgb(p.paper))
            .cursor_grab()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, _, c| {
                    if ev.click_count >= 2 {
                        this.fit_to_viewport(true);
                        c.notify();
                    } else {
                        this.camera_anim = None;
                        this.dragging = Some((ev.position, this.pan));
                        this.selected_node = None;
                        c.notify();
                    }
                }),
            )
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, c| {
                if let Some((node_id, start_pos, (base_dx, base_dy))) = this.dragging_node {
                    this.layout_anim = None;
                    let dx = base_dx + f32::from(ev.position.x - start_pos.x) / this.zoom;
                    let dy = base_dy + f32::from(ev.position.y - start_pos.y) / this.zoom;
                    this.node_offsets.insert(node_id, (dx, dy));
                    c.notify();
                } else if let Some((start_pos, start_pan)) = this.dragging {
                    this.camera_anim = None;
                    this.pan = point(
                        start_pan.x + (ev.position.x - start_pos.x),
                        start_pan.y + (ev.position.y - start_pos.y),
                    );
                    c.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, c| {
                    let was_dragging = this.dragging.is_some() || this.dragging_node.is_some();
                    this.dragging = None;
                    this.dragging_node = None;
                    if was_dragging {
                        c.notify();
                    }
                }),
            )
            .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, c| {
                this.camera_anim = None;
                let delta = ev.delta.pixel_delta(px(28.));
                let dy = f32::from(delta.y);
                if dy.abs() < 0.01 {
                    return;
                }
                // Zoom smoothly around the exact cursor position (supports both plain wheel and Ctrl/Cmd+wheel).
                let step = (dy / 84.0).clamp(-1.0, 1.0);
                let factor = 1.16_f32.powf(step);
                let old_zoom = this.zoom;
                let new_zoom = (old_zoom * factor).clamp(0.25, 2.50);
                if (new_zoom - old_zoom).abs() > 0.0001 {
                    let vp = this.viewport_bounds.get();
                    let mx = f32::from(ev.position.x - vp.origin.x);
                    let my = f32::from(ev.position.y - vp.origin.y);
                    let ratio = new_zoom / old_zoom;
                    let new_px = mx - (mx - f32::from(this.pan.x)) * ratio;
                    let new_py = my - (my - f32::from(this.pan.y)) * ratio;
                    this.pan = point(px(new_px), px(new_py));
                    this.zoom = new_zoom;
                    c.notify();
                }
                c.stop_propagation();
            }))
            .when(!is_empty, |d| d.child(edge_canvas).child(nodes_layer))
            .when(is_empty, |d| {
                d.child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(px(10.))
                        .child(
                            div()
                                .text_color(rgb(p.muted))
                                .child(icon("diagram").with_size(px(32.))),
                        )
                        .child(
                            div()
                                .text_size(px(14.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(p.ink))
                                .child(s.empty_title),
                        )
                        .child(
                            div()
                                .text_size(px(12.5))
                                .text_color(rgb(p.muted))
                                .child(s.empty_hint),
                        )
                        .child(
                            Button::new("markmap-empty-back")
                                .cursor_pointer()
                                .outline()
                                .mt(px(6.))
                                .h(px(32.))
                                .px(px(14.))
                                .rounded(px(8.))
                                .label(s.back_to_edit)
                                .on_click(cx.listener(|_, _, _, c| {
                                    c.emit(MarkmapEvent::Close);
                                })),
                        ),
                )
            })
            // Top-left subtle interaction hint
            .when(!is_empty, |d| {
                d.child(
                    div()
                        .absolute()
                        .top(px(14.))
                        .left(px(16.))
                        .px(px(10.))
                        .py(px(5.))
                        .rounded(px(8.))
                        .bg(Hsla {
                            a: 0.88,
                            ..rgb(fp.paper).into()
                        })
                        .border_1()
                        .border_color(Hsla {
                            a: 0.55,
                            ..rgb(fp.edge).into()
                        })
                        .text_size(px(11.))
                        .text_color(rgb(fp.muted))
                        .child(s.dblclick_hint),
                )
            })
            // Top-right "Back to Editor" pill
            .child(
                div()
                    .absolute()
                    .top(px(14.))
                    .right(px(16.))
                    .on_mouse_down(MouseButton::Left, |_, _, c| c.stop_propagation())
                    .child(
                        Button::new("markmap-back-btn")
                            .cursor_pointer()
                            .outline()
                            .h(px(32.))
                            .px(px(12.))
                            .rounded(px(8.))
                            .bg(rgb(fp.paper))
                            .shadow_sm()
                            .on_click(cx.listener(|_, _, _, c| {
                                c.emit(MarkmapEvent::Close);
                            }))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .text_size(px(12.5))
                                    .text_color(rgb(fp.ink))
                                    .child(icon("edit").with_size(px(13.)))
                                    .child(s.back_to_edit),
                            ),
                    ),
            )
            // Bottom-center floating Excalidraw-style control bar
            .when(!is_empty, |d| {
                d.child(
                    div()
                        .absolute()
                        .bottom(px(16.))
                        .left_0()
                        .right_0()
                        .flex()
                        .justify_center()
                        .child(
                            div()
                                .id("markmap-toolbar")
                                .px(px(8.))
                                .py(px(5.))
                                .rounded(px(11.))
                                .bg(rgb(fp.paper))
                                .border_1()
                                .border_color(rgb(fp.edge))
                                .shadow_md()
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .on_mouse_down(MouseButton::Left, |_, _, c| c.stop_propagation())
                                .on_scroll(|_, _, c| c.stop_propagation())
                                // Zoom controls
                                .child(
                                    Button::new("mm-zoom-out")
                                        .cursor_pointer()
                                        .ghost()
                                        .size(px(26.))
                                        .rounded(px(6.))
                                        .text_color(rgb(fp.muted))
                                        .child(icon("minus").with_size(px(12.)))
                                        .on_click(cx.listener(|this, _, _, c| {
                                            let base = this
                                                .camera_anim
                                                .as_ref()
                                                .map(|a| a.to_zoom)
                                                .unwrap_or(this.zoom);
                                            this.set_zoom_centered(base - 0.15);
                                            c.notify();
                                        })),
                                )
                                .child(
                                    Button::new("mm-zoom-fit")
                                        .cursor_pointer()
                                        .ghost()
                                        .h(px(26.))
                                        .px(px(7.))
                                        .rounded(px(6.))
                                        .text_size(px(11.5))
                                        .text_color(rgb(fp.ink))
                                        .tooltip(s.fit)
                                        .label(zoom_pct)
                                        .on_click(cx.listener(|this, _, _, c| {
                                            this.fit_to_viewport(true);
                                            c.notify();
                                        })),
                                )
                                .child(
                                    Button::new("mm-zoom-in")
                                        .cursor_pointer()
                                        .ghost()
                                        .size(px(26.))
                                        .rounded(px(6.))
                                        .text_color(rgb(fp.muted))
                                        .child(icon("plus").with_size(px(12.)))
                                        .on_click(cx.listener(|this, _, _, c| {
                                            let base = this
                                                .camera_anim
                                                .as_ref()
                                                .map(|a| a.to_zoom)
                                                .unwrap_or(this.zoom);
                                            this.set_zoom_centered(base + 0.15);
                                            c.notify();
                                        })),
                                )
                                .child(
                                    Button::new("mm-fit-canvas")
                                        .cursor_pointer()
                                        .ghost()
                                        .size(px(26.))
                                        .rounded(px(6.))
                                        .text_color(rgb(fp.muted))
                                        .tooltip(s.fit)
                                        .child(icon("focus").with_size(px(13.)))
                                        .on_click(cx.listener(|this, _, _, c| {
                                            this.fit_to_viewport(true);
                                            c.notify();
                                        })),
                                )
                                // Divider
                                .child(div().w(px(1.)).h(px(16.)).mx(px(2.)).bg(rgb(fp.edge)))
                                // Depth quick levels
                                .child(depth_btn(
                                    "mm-d1",
                                    "L1",
                                    Some(1),
                                    self.max_depth == Some(1),
                                    cx,
                                ))
                                .child(depth_btn(
                                    "mm-d2",
                                    "L2",
                                    Some(2),
                                    self.max_depth == Some(2),
                                    cx,
                                ))
                                .child(depth_btn(
                                    "mm-d3",
                                    "L3",
                                    Some(3),
                                    self.max_depth == Some(3),
                                    cx,
                                ))
                                .child(depth_btn(
                                    "mm-dall",
                                    s.all,
                                    None,
                                    self.max_depth.is_none() && self.collapsed.is_empty(),
                                    cx,
                                ))
                                // Divider
                                .child(div().w(px(1.)).h(px(16.)).mx(px(2.)).bg(rgb(fp.edge)))
                                // Layout mode & style toggles
                                .child(
                                    Button::new("mm-layout-mode")
                                        .cursor_pointer()
                                        .ghost()
                                        .h(px(26.))
                                        .px(px(8.))
                                        .rounded(px(6.))
                                        .text_size(px(11.5))
                                        .text_color(rgb(fp.ink))
                                        .label(layout_label)
                                        .on_click(cx.listener(|this, _, _, c| {
                                            this.toggle_layout_mode();
                                            c.notify();
                                        })),
                                )
                                .child(
                                    Button::new("mm-style-mode")
                                        .cursor_pointer()
                                        .ghost()
                                        .h(px(26.))
                                        .px(px(8.))
                                        .rounded(px(6.))
                                        .text_size(px(11.5))
                                        .text_color(rgb(fp.ink))
                                        .tooltip(style_tip)
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap(px(4.))
                                                .child(icon("appearance").with_size(px(12.)))
                                                .child(style_label),
                                        )
                                        .on_click(cx.listener(|this, _, _, c| {
                                            this.cycle_style();
                                            c.notify();
                                        })),
                                )
                                // Divider
                                .child(div().w(px(1.)).h(px(16.)).mx(px(2.)).bg(rgb(fp.edge)))
                                // Export actions
                                .child(
                                    Button::new("mm-copy-png")
                                        .cursor_pointer()
                                        .ghost()
                                        .h(px(26.))
                                        .px(px(8.))
                                        .rounded(px(6.))
                                        .text_size(px(11.5))
                                        .text_color(rgb(fp.muted))
                                        .label(s.copy_img)
                                        .on_click(cx.listener(|this, _, _, c| {
                                            let svg = this.current_svg();
                                            c.emit(MarkmapEvent::CopyPng(svg));
                                        })),
                                )
                                .child(
                                    Button::new("mm-export-svg")
                                        .cursor_pointer()
                                        .ghost()
                                        .h(px(26.))
                                        .px(px(7.))
                                        .rounded(px(6.))
                                        .text_size(px(11.5))
                                        .text_color(rgb(fp.muted))
                                        .label("SVG")
                                        .on_click(cx.listener(|this, _, _, c| {
                                            let svg = this.current_svg();
                                            c.emit(MarkmapEvent::ExportSvg(svg));
                                        })),
                                )
                                .child(
                                    Button::new("mm-export-png")
                                        .cursor_pointer()
                                        .ghost()
                                        .h(px(26.))
                                        .px(px(7.))
                                        .rounded(px(6.))
                                        .text_size(px(11.5))
                                        .text_color(rgb(fp.muted))
                                        .label("PNG")
                                        .on_click(cx.listener(|this, _, _, c| {
                                            let svg = this.current_svg();
                                            c.emit(MarkmapEvent::ExportPng(svg));
                                        })),
                                ),
                        ),
                )
            })
    }
}

#[allow(clippy::too_many_arguments)]
fn render_node_element(
    idx: usize,
    n: &LayoutNode,
    style: MarkmapStyle,
    zoom: f32,
    pan: Point<Pixels>,
    p: Palette,
    mp: MarkmapPalette,
    selected: bool,
    is_dragging: bool,
    node_opacity: f32,
    cx: &mut Context<MarkmapView>,
) -> AnyElement {
    let branch_col = match style {
        MarkmapStyle::Underline => mp.underline_color(n.id, n.branch_idx, n.depth),
        _ => mp.branch_color(n.branch_idx),
    };
    let node_id = n.id;
    let node_depth = n.depth;
    let source_line = n.source_line;
    let left = pan.x + px(n.x * zoom);
    let top = pan.y + px(n.y * zoom);
    let w = px(n.w * zoom);
    let h = px(n.h * zoom);
    let fs = (n.font_size * zoom).clamp(7.0, 32.0);
    let lh = (n.line_height * zoom).clamp(9.0, 44.0);

    let is_underline = style == MarkmapStyle::Underline;
    let (bg_col, border_col, text_col, radius): (Hsla, Hsla, Hsla, Pixels) = match style {
        MarkmapStyle::Underline => (
            transparent_black(),
            rgb(branch_col).into(),
            rgb(p.ink).into(),
            px(0.),
        ),
        MarkmapStyle::Pills => {
            let r = if n.lines.len() == 1 {
                px(((n.h * 0.5) * zoom).clamp(6.0, 22.0))
            } else {
                px((12.0 * zoom).clamp(5.0, 16.0))
            };
            if n.depth == 0 {
                (
                    rgb(p.accent).into(),
                    rgb(p.accent).into(),
                    rgb(0xFFFFFF).into(),
                    r,
                )
            } else {
                let tint = Hsla {
                    a: if p.dark { 0.22 } else { 0.13 },
                    ..rgb(branch_col).into()
                };
                (tint, rgb(branch_col).into(), rgb(p.ink).into(), r)
            }
        }
        MarkmapStyle::Elbow => {
            let r = px((5.0 * zoom).clamp(3.0, 8.0));
            if n.depth == 0 {
                (
                    rgb(p.accent).into(),
                    rgb(p.accent).into(),
                    rgb(0xFFFFFF).into(),
                    r,
                )
            } else {
                (
                    rgb(p.rail).into(),
                    rgb(if selected { p.accent } else { p.edge }).into(),
                    rgb(p.ink).into(),
                    r,
                )
            }
        }
        MarkmapStyle::Cards => match n.depth {
            0 => (
                rgb(p.accent).into(),
                rgb(p.accent).into(),
                rgb(0xFFFFFF).into(),
                px((10.0 * zoom).clamp(4.0, 14.0)),
            ),
            1 => (
                rgb(p.rail).into(),
                rgb(branch_col).into(),
                rgb(p.ink).into(),
                px((8.0 * zoom).clamp(3.0, 12.0)),
            ),
            _ => (
                rgb(p.rail).into(),
                rgb(if selected { branch_col } else { p.edge }).into(),
                rgb(p.ink).into(),
                px((6.0 * zoom).clamp(3.0, 10.0)),
            ),
        },
    };

    let mut text_col_div = div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .justify_center()
        .text_size(px(fs))
        .line_height(px(lh))
        .font_weight(if n.depth <= 1 && !is_underline {
            FontWeight::SEMIBOLD
        } else if n.depth == 0 {
            FontWeight::MEDIUM
        } else {
            FontWeight::NORMAL
        })
        .text_color(text_col);
    for line in &n.lines {
        text_col_div = text_col_div.child(div().whitespace_nowrap().child(line.clone()));
    }

    let pad_x = match n.depth {
        0 => 20.0 * zoom,
        1 => 15.0 * zoom,
        _ => 13.0 * zoom,
    };

    let card = div()
        .id(("mm-node", idx))
        .absolute()
        .left(left)
        .top(top)
        .w(w)
        .h(h)
        .px(px(pad_x))
        .rounded(radius)
        .bg(bg_col)
        .when(is_underline, |d| {
            d.when(selected || is_dragging, |s| {
                s.bg(Hsla {
                    a: if p.dark { 0.18 } else { 0.10 },
                    ..rgb(branch_col).into()
                })
                .rounded_t(px(4.))
            })
        })
        .when(!is_underline, |d| {
            d.border_1().border_color(if selected || is_dragging {
                rgb(branch_col).into()
            } else {
                border_col
            })
        })
        .opacity(node_opacity)
        .when(is_dragging, |d| {
            d.when(!is_underline, |s| s.shadow_md()).cursor_grabbing()
        })
        .when(!is_dragging, |d| {
            d.cursor_pointer()
                .when(n.depth == 0 && !is_underline, |r| r.shadow_sm())
                .when(!is_underline, |r| {
                    r.hover(move |s| s.border_color(rgb(branch_col)).shadow_sm())
                })
                .when(is_underline, |r| {
                    r.hover(move |s| {
                        s.bg(Hsla {
                            a: if p.dark { 0.14 } else { 0.08 },
                            ..rgb(branch_col).into()
                        })
                        .rounded_t(px(4.))
                    })
                })
        })
        .flex()
        .items_center()
        .gap(px(5.0 * zoom))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, ev: &MouseDownEvent, _, c| {
                c.stop_propagation();
                this.camera_anim = None;
                this.selected_node = Some(node_id);
                if ev.click_count >= 2 {
                    this.dragging = None;
                    this.dragging_node = None;
                    c.emit(MarkmapEvent::JumpToLine(source_line));
                } else if node_depth == 0 {
                    // Dragging the root node smoothly pans the entire mindmap as one unit.
                    this.dragging = Some((ev.position, this.pan));
                    this.dragging_node = None;
                    c.notify();
                } else {
                    let cur = this
                        .node_offsets
                        .get(&node_id)
                        .copied()
                        .unwrap_or((0.0, 0.0));
                    this.dragging = None;
                    this.dragging_node = Some((node_id, ev.position, cur));
                    c.notify();
                }
            }),
        )
        .when(style == MarkmapStyle::Cards && n.depth >= 2, |d| {
            let bar = div()
                .absolute()
                .top(px(4.0 * zoom))
                .bottom(px(4.0 * zoom))
                .w(px((3.0 * zoom).max(1.5)))
                .rounded_full()
                .bg(rgb(branch_col));
            let bar = if n.side == NodeSide::Left {
                bar.right(px(0.))
            } else {
                bar.left(px(0.))
            };
            d.child(bar)
        })
        .when_some(n.checked, |d, done| {
            let sz = (11.0 * zoom).clamp(6.0, 16.0);
            d.child(
                div()
                    .flex_shrink_0()
                    .size(px(sz))
                    .rounded_full()
                    .border_1()
                    .border_color(rgb(branch_col))
                    .when(done, |c| {
                        c.bg(rgb(branch_col))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_color(rgb(0xFFFFFF))
                            .child(icon("check").with_size(px(sz * 0.72)))
                    }),
            )
        })
        .child(text_col_div);

    if let Some((fx, fy)) = n.fold_dot {
        let dot_r = if n.collapsed { 8.0 * zoom } else { 5.5 * zoom }.clamp(4.0, 12.0);
        let dot = div()
            .id(("mm-fold", idx))
            .absolute()
            .left(pan.x + px(fx * zoom - dot_r))
            .top(pan.y + px(fy * zoom - dot_r))
            .size(px(dot_r * 2.0))
            .rounded_full()
            .cursor_pointer()
            .opacity(node_opacity)
            .border_1()
            .border_color(rgb(branch_col))
            .bg(rgb(if n.collapsed { branch_col } else { p.paper }))
            .hover(move |s| s.shadow_sm().bg(rgb(branch_col)))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, c| {
                    c.stop_propagation();
                    this.toggle_fold(node_id);
                    c.notify();
                }),
            )
            .when(n.collapsed, |d| {
                d.text_size(px((9.5 * zoom).clamp(6.0, 13.0)))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(0xFFFFFF))
                    .child(format!("{}", n.hidden_count.min(99)))
            });
        div().child(card).child(dot).into_any_element()
    } else {
        card.into_any_element()
    }
}
