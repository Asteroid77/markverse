//! Local/remote image resolution, dimension caching, inline badges, image cards, and frontmatter parsing.

use super::bubble_menu::floating_palette;
use crate::desktop::assets::icon;
use crate::desktop::controls::IconButton;
use crate::desktop::theme::Palette;
use crate::desktop::ui::{ButtonScale, ButtonTone, UiButton};
use crate::desktop::writer::{Changed, Writer};
use crate::media::RemoteImageState;
use crate::rich_editor::model::Node;
use gpui_kit::{component::Sizable, prelude::*, *};
use serde_json::Value;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::{Instant, UNIX_EPOCH},
};

/// A single decoded frame of an animated GIF ready for zero-copy GPUI GPU upload.
struct AnimatedGifFrame {
    image: Arc<RenderImage>,
    /// Cumulative end timestamp in milliseconds within one loop cycle.
    end_ms: u64,
}

/// Decoded multi-frame animated GIF cached across renders.
pub(crate) struct AnimatedGifData {
    frames: Vec<AnimatedGifFrame>,
    total_ms: u64,
}

type AnimatedGifCache = Mutex<HashMap<(PathBuf, u64), Option<Arc<AnimatedGifData>>>>;

static ANIMATED_GIF_CACHE: OnceLock<AnimatedGifCache> = OnceLock::new();

fn animated_gif_cache() -> &'static AnimatedGifCache {
    ANIMATED_GIF_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn looks_like_gif(path: &Path) -> bool {
    if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("gif"))
    {
        return true;
    }
    use std::io::Read;
    let Ok(mut f) = std::fs::File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 6];
    f.read_exact(&mut magic).is_ok() && (&magic == b"GIF89a" || &magic == b"GIF87a")
}

/// Decode and cache a multi-frame animated GIF (`>= 2` frames). Returns `None` for
/// static images or single-frame GIFs so callers fall back to GPUI's standard `img()`.
pub(crate) fn load_animated_gif(path: &Path) -> Option<Arc<AnimatedGifData>> {
    if !looks_like_gif(path) {
        return None;
    }
    let mtime = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    let key = (path.to_path_buf(), mtime);
    if let Ok(guard) = animated_gif_cache().lock()
        && let Some(hit) = guard.get(&key)
    {
        return hit.clone();
    }

    let decoded = decode_animated_gif_frames(path);
    if let Ok(mut guard) = animated_gif_cache().lock() {
        if guard.len() >= 16 {
            guard.clear();
        }
        guard.insert(key, decoded.clone());
    }
    decoded
}

fn decode_animated_gif_frames(path: &Path) -> Option<Arc<AnimatedGifData>> {
    use image::{AnimationDecoder, codecs::gif::GifDecoder};
    const MAX_FRAMES: usize = 240;
    const MAX_PIXEL_BYTES: usize = 64 * 1024 * 1024;

    let file = std::fs::File::open(path).ok()?;
    let decoder = GifDecoder::new(std::io::BufReader::new(file)).ok()?;
    let mut frames = Vec::new();
    let mut total_ms: u64 = 0;
    let mut total_bytes: usize = 0;

    for frame_res in decoder.into_frames() {
        let frame = match frame_res {
            Ok(f) => f,
            Err(_) => break,
        };
        let (num, den) = frame.delay().numer_denom_ms();
        let raw_ms = u64::from(num.checked_div(den).unwrap_or(100));
        let delay_ms = if raw_ms < 20 { 100 } else { raw_ms };
        let mut rgba = frame.into_buffer();
        total_bytes = total_bytes.saturating_add(rgba.as_raw().len());
        if frames.len() >= MAX_FRAMES || total_bytes > MAX_PIXEL_BYTES {
            break;
        }
        // GPUI's RenderImage expects BGRA pixel order.
        for px in rgba.pixels_mut() {
            px.0.swap(0, 2);
        }
        let render_img = Arc::new(RenderImage::new(vec![image::Frame::new(rgba)]));
        total_ms = total_ms.saturating_add(delay_ms);
        frames.push(AnimatedGifFrame {
            image: render_img,
            end_ms: total_ms,
        });
    }

    if frames.len() < 2 || total_ms == 0 {
        return None;
    }
    Some(Arc::new(AnimatedGifData { frames, total_ms }))
}

/// Native GPUI element that plays a multi-frame [`AnimatedGifData`] at its embedded
/// frame delays via `window.request_animation_frame()`, pausing automatically when
/// unmounted or scrolled out of view.
#[derive(IntoElement)]
pub(crate) struct AnimatedGifElement {
    pub id: ElementId,
    pub data: Arc<AnimatedGifData>,
    pub width: Option<Pixels>,
    pub height: Option<Pixels>,
    pub max_w: Option<Pixels>,
    pub max_h: Option<Pixels>,
    pub max_w_full: bool,
    pub rounded: Pixels,
    pub object_fit: ObjectFit,
}

impl RenderOnce for AnimatedGifElement {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let started_at = *window
            .use_keyed_state(self.id, cx, |_, _| Instant::now())
            .read(cx);
        let elapsed_ms = (started_at.elapsed().as_millis() as u64) % self.data.total_ms.max(1);
        let idx = self
            .data
            .frames
            .partition_point(|f| f.end_ms <= elapsed_ms)
            .min(self.data.frames.len().saturating_sub(1));
        let frame_img = Arc::clone(&self.data.frames[idx].image);
        window.request_animation_frame();

        img(ImageSource::Render(frame_img))
            .when_some(self.width, |el, w| el.w(w))
            .when_some(self.height, |el, h| el.h(h))
            .when_some(self.max_w, |el, mw| el.max_w(mw))
            .when_some(self.max_h, |el, mh| el.max_h(mh))
            .when(self.max_w_full, |el| el.max_w_full())
            .rounded(self.rounded)
            .object_fit(self.object_fit)
    }
}

fn cached_image_dimensions(writer: &Writer, path: &std::path::Path) -> Option<(u32, u32)> {
    const MAX_IMAGE_DIMS: usize = 256;
    let mut cache = writer.image_dims.borrow_mut();
    if let Some(&dims) = cache.get(path) {
        return dims;
    }
    let probed = image::image_dimensions(path)
        .ok()
        .filter(|&(w, h)| w > 0 && h > 0);
    if cache.len() >= MAX_IMAGE_DIMS {
        cache.clear();
    }
    cache.insert(path.to_path_buf(), probed);
    probed
}

fn fit_image_size(nat: (u32, u32), max_w: f32, max_h: f32, custom_w: Option<f32>) -> (f32, f32) {
    let (nw, nh) = (nat.0 as f32, nat.1 as f32);
    if let Some(cw) = custom_w {
        let w = cw.min(max_w).max(64.);
        let h = w * (nh / nw);
        if h > max_h {
            let s = max_h / h;
            return ((w * s).round(), max_h.round());
        }
        return (w.round(), h.round());
    }
    let scale = (max_w / nw).min(max_h / nh).min(1.0);
    ((nw * scale).round().max(1.), (nh * scale).round().max(1.))
}

fn percent_decode_utf8(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push(((hi << 4) | lo) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.replace("%20", " "))
}

/// Convert a `file://` URI (e.g. `file:///C:/Users/...` or `file:///Users/...`)
/// into a local filesystem path string.
fn strip_file_uri(src: &str) -> Option<&str> {
    let rest = src
        .strip_prefix("file://")
        .or_else(|| src.strip_prefix("FILE://"))?;
    let path_part = rest
        .strip_prefix("localhost/")
        .map(|_| &rest["localhost".len()..])
        .unwrap_or(rest);
    // On Windows `file:///C:/...` has a leading `/` before the drive letter `C:`.
    let bytes = path_part.as_bytes();
    if bytes.len() >= 3 && bytes[0] == b'/' && bytes[1].is_ascii_alphabetic() && bytes[2] == b':' {
        Some(&path_part[1..])
    } else {
        Some(path_part)
    }
}

fn resolve_local_image_path(
    src: &str,
    base_dir: Option<&std::path::Path>,
) -> Option<std::path::PathBuf> {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::time::{Duration, Instant};
    const MAX_ENTRIES: usize = 256;
    const TTL: Duration = Duration::from_secs(2);

    let trimmed = src.trim();
    if trimmed.is_empty() {
        return None;
    }

    type CacheKey = (Option<std::path::PathBuf>, String);
    type CacheVal = (Instant, Option<std::path::PathBuf>);

    thread_local! {
        static CACHE: RefCell<HashMap<CacheKey, CacheVal>> = RefCell::new(HashMap::new());
    }

    let key = (
        base_dir.map(std::path::Path::to_path_buf),
        trimmed.to_owned(),
    );
    let now = Instant::now();
    if let Some(hit) = CACHE.with(|cell| {
        cell.borrow()
            .get(&key)
            .filter(|(ts, _)| now.duration_since(*ts) < TTL)
            .map(|(_, path)| path.clone())
    }) {
        return hit;
    }

    let raw_target = strip_file_uri(trimmed).unwrap_or(trimmed);
    let decoded = percent_decode_utf8(raw_target);
    let mut resolved = None;
    for candidate_str in [raw_target, decoded.as_str()] {
        let path = std::path::Path::new(candidate_str);
        let candidate = if path.is_absolute() {
            Some(path.to_path_buf())
        } else {
            base_dir.map(|b| crate::storage::join_relative_path(b, path))
        };
        if let Some(found) = candidate.filter(|f| f.is_file()) {
            resolved = Some(found);
            break;
        }
    }

    CACHE.with(|cell| {
        let mut map = cell.borrow_mut();
        if !map.contains_key(&key) && map.len() >= MAX_ENTRIES {
            map.clear();
        }
        map.insert(key, (now, resolved.clone()));
    });
    resolved
}

/// Parse simple top-level YAML/TOML front matter `key: value` / list entries
/// for the collapsed Document Properties card (leaving the original bytes intact).
pub(super) fn parse_frontmatter_entries(raw: &str) -> Vec<(String, Vec<String>)> {
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed == "---" || trimmed == "+++" || trimmed.starts_with('#') {
            continue;
        }
        if let Some(item) = trimmed.strip_prefix("- ") {
            let clean = item.trim().trim_matches('"').trim_matches('\'').to_owned();
            if !clean.is_empty()
                && let Some((_, vals)) = out.last_mut()
            {
                vals.push(clean);
            }
            continue;
        }
        let Some((k, v)) = trimmed.split_once(':') else {
            continue;
        };
        let key = k.trim();
        if key.is_empty() || key.contains(char::is_whitespace) {
            continue;
        }
        let val = v.trim();
        let values = if val.is_empty() {
            Vec::new()
        } else if val.starts_with('[') && val.ends_with(']') {
            val[1..val.len() - 1]
                .split(',')
                .map(|s| s.trim().trim_matches('"').trim_matches('\'').to_owned())
                .filter(|s| !s.is_empty())
                .collect()
        } else {
            vec![val.trim_matches('"').trim_matches('\'').to_owned()]
        };
        out.push((key.to_owned(), values));
    }
    out.retain(|(_, vals)| !vals.is_empty());
    out
}

/// Compact horizontal inline image/badge renderer (e.g., GitHub shields.io
/// badge rows inside `<p><a><img ...></a> ...</p>`), without full-width block
/// wrappers or vertical captions underneath.
pub(in crate::desktop) fn render_inline_badge_image(
    writer: &Writer,
    node: &Node,
    id_seed: usize,
    p: Palette,
    cx: &mut Context<Writer>,
) -> AnyElement {
    let src = node
        .attrs()
        .get("src")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let alt = node
        .attrs()
        .get("alt")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    if let Some(chart_id) = markverse_ext_knowledge::chart_store::parse_chart_href(&src) {
        return crate::desktop::ext::chart_card::render_chart_card(
            writer, &chart_id, &alt, id_seed, None, p, cx,
        );
    }
    let is_http = crate::media::cache::is_allowed_remote_url(&src);
    let mut ready_path: Option<std::path::PathBuf> = None;
    let mut remote_state: Option<RemoteImageState> = None;

    if is_http {
        if writer.load_remote_images {
            let state = writer.image_cache.state(&src);
            if let RemoteImageState::Ready(ref path) = state {
                ready_path = Some(path.clone());
            } else if matches!(state, RemoteImageState::Idle)
                && writer.image_cache.begin_fetch(&src, false)
            {
                let cache = writer.image_cache.clone();
                let url_for_task = src.clone();
                cx.spawn(async move |this, cx| {
                    let _ = cx
                        .background_executor()
                        .spawn(async move { cache.fetch_blocking(&url_for_task) })
                        .await;
                    let _ = this.update(cx, |_, cx| cx.notify());
                })
                .detach();
            }
            remote_state = Some(state);
        }
    } else {
        ready_path = resolve_local_image_path(&src, writer.base_dir.as_deref());
    }

    if let Some(path) = ready_path {
        let natural = cached_image_dimensions(writer, &path);
        let (w, h) = match natural {
            Some((nw, nh)) if nh > 0 => {
                let (nw, nh) = (nw as f32, nh as f32);
                let target_h = nh.clamp(16.0, 28.0);
                let target_w = (nw * (target_h / nh)).round().max(16.0);
                (Some(target_w), target_h)
            }
            _ => (None, 20.0),
        };
        let mut el = img(path)
            .h(px(h))
            .object_fit(ObjectFit::Contain)
            .rounded(px(3.));
        if let Some(w) = w {
            el = el.w(px(w));
        }
        return div()
            .id(("inline-badge", id_seed))
            .flex_shrink_0()
            .flex()
            .items_center()
            .child(el)
            .into_any_element();
    }

    // Compact inline fallback pill (never a 720px-wide error box!)
    let label = if !alt.is_empty() {
        alt
    } else {
        "image".to_owned()
    };
    let is_failed = matches!(remote_state, Some(RemoteImageState::Failed(_)));
    div()
        .id(("inline-badge-fallback", id_seed))
        .flex_shrink_0()
        .h(px(22.))
        .px(px(8.))
        .rounded(px(4.))
        .bg(rgb(p.rail))
        .border_1()
        .border_color(Hsla {
            a: 0.55,
            ..rgb(if is_failed { p.danger() } else { p.edge }).into()
        })
        .flex()
        .items_center()
        .gap(px(4.))
        .text_size(px(11.))
        .text_color(rgb(if is_failed { p.danger() } else { p.muted }))
        .child(label)
        .into_any_element()
}

pub(in crate::desktop) fn render_image_card(
    writer: &Writer,
    node: &Node,
    node_pos: usize,
    delete_pos: Option<usize>,
    p: Palette,
    cx: &mut Context<Writer>,
) -> AnyElement {
    let src = node
        .attrs()
        .get("src")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let alt = node
        .attrs()
        .get("alt")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    if let Some(chart_id) = markverse_ext_knowledge::chart_store::parse_chart_href(&src) {
        return crate::desktop::ext::chart_card::render_chart_card(
            writer, &chart_id, &alt, node_pos, delete_pos, p, cx,
        );
    }
    let align = node
        .attrs()
        .get("align")
        .and_then(Value::as_str)
        .unwrap_or("left")
        .to_owned();
    let custom_width = node.attrs().get("width").and_then(|v| {
        v.as_u64()
            .or_else(|| {
                v.as_str()
                    .and_then(|s| s.trim().trim_end_matches("px").parse().ok())
            })
            .map(|w| w.clamp(80, 1200) as f32)
    });
    let is_http = crate::media::cache::is_allowed_remote_url(&src);
    let is_file_uri = strip_file_uri(&src).is_some();
    let is_other_remote = !is_http
        && !is_file_uri
        && (src.contains("://") || src.starts_with("data:") || src.starts_with("//"));
    let fp = floating_palette(p);

    // Resolve either a local file or a cached remote HTTPS image.
    let mut ready_path: Option<std::path::PathBuf> = None;
    let mut remote_loading = false;
    let mut remote_disabled = false;
    let mut remote_error: Option<String> = None;

    if is_http {
        match writer.image_cache.state(&src) {
            RemoteImageState::Ready(path) => ready_path = Some(path),
            RemoteImageState::Loading => remote_loading = true,
            RemoteImageState::Idle => {
                if writer.load_remote_images {
                    remote_loading = true;
                    let fetch_url = src.clone();
                    let weak = cx.entity().downgrade();
                    cx.defer(move |cx| {
                        let _ =
                            weak.update(cx, |w, cx| w.request_remote_image(fetch_url, false, cx));
                    });
                } else {
                    remote_disabled = true;
                }
            }
            RemoteImageState::Failed(err) => remote_error = Some(err),
        }
    } else if !is_other_remote {
        ready_path = resolve_local_image_path(&src, writer.base_dir.as_deref());
    }

    if let Some(path) = ready_path {
        let lb_path = path.clone();
        let lb_alt = alt.clone();
        let lb_url = src.clone();
        let lb_path_btn = path.clone();
        let lb_alt_btn = alt.clone();
        let lb_url_btn = src.clone();
        let copy_url = src.clone();
        let select_key = delete_pos.unwrap_or(node_pos);
        let is_selected = !writer.read_only && writer.selected_image == Some(select_key);
        let sel = writer.prose.selection();
        let in_range_selection = !sel.empty() && sel.from() <= node_pos && node_pos < sel.to();
        let highlighted = is_selected || in_range_selection;
        let show_caption = !matches!(
            alt.trim(),
            "" | "图片" | "圖片" | "Image" | "画像" | "이미지"
        );

        let cur_align = align.as_str();
        let make_align_btn = |id_tag: &'static str,
                              ic: &'static str,
                              tip: &'static str,
                              target: Option<&'static str>,
                              active: bool| {
            IconButton::new((id_tag, node_pos), ic, tip, fp)
                .compact()
                .quiet()
                .active(active)
                .on_click(cx.listener(move |s, _, w, c| {
                    if !s.read_only && s.prose.set_image_align(node_pos, target) {
                        s.selected_image = Some(select_key);
                        s.after_prose_edit(w, c);
                    }
                    s.focus(w, c);
                }))
        };
        let make_width_btn =
            |id_tag: &'static str, label: &'static str, tip: &'static str, target: Option<u32>| {
                let active = match (custom_width, target) {
                    (None, None) => true,
                    (Some(cur), Some(t)) => (cur - t as f32).abs() < 24.,
                    _ => false,
                };
                UiButton::new((id_tag, node_pos), label, fp)
                    .tone(if active {
                        ButtonTone::Secondary
                    } else {
                        ButtonTone::Ghost
                    })
                    .scale(ButtonScale::Sm)
                    .tooltip(tip)
                    .on_click(cx.listener(move |s, _, w, c| {
                        if !s.read_only && s.prose.set_image_width(node_pos, target) {
                            s.selected_image = Some(select_key);
                            s.after_prose_edit(w, c);
                        }
                        s.focus(w, c);
                    }))
            };

        let actions_bar = div()
            .id(("pm-img-actions", node_pos))
            .role(Role::Toolbar)
            .aria_label(crate::i18n::current().img_toolbar_aria)
            .on_mouse_down(MouseButton::Left, |_, _, c| c.stop_propagation())
            .mb(px(6.))
            .h(px(34.))
            .px(px(6.))
            .rounded(px(9.))
            .bg(rgb(fp.paper))
            .border_1()
            .border_color(rgb(fp.edge))
            .shadow_md()
            .flex()
            .items_center()
            .gap(px(2.))
            .child(make_align_btn(
                "img-align-l",
                "align-left",
                crate::i18n::current().img_align_left,
                None,
                cur_align != "center" && cur_align != "right",
            ))
            .child(make_align_btn(
                "img-align-c",
                "align-center",
                crate::i18n::current().img_align_center,
                Some("center"),
                cur_align == "center",
            ))
            .child(make_align_btn(
                "img-align-r",
                "align-right",
                crate::i18n::current().img_align_right,
                Some("right"),
                cur_align == "right",
            ))
            .child(div().w(px(1.)).h(px(16.)).mx(px(3.)).bg(rgb(fp.edge)))
            .child(make_width_btn(
                "img-w-sm",
                crate::i18n::current().img_size_sm,
                crate::i18n::current().img_size_sm_tip,
                Some(280),
            ))
            .child(make_width_btn(
                "img-w-md",
                crate::i18n::current().img_size_md,
                crate::i18n::current().img_size_md_tip,
                Some(480),
            ))
            .child(make_width_btn(
                "img-w-auto",
                crate::i18n::current().img_size_orig,
                crate::i18n::current().img_size_orig_tip,
                None,
            ))
            .child(div().w(px(1.)).h(px(16.)).mx(px(3.)).bg(rgb(fp.edge)))
            .child(
                IconButton::new(
                    ("img-zoom", node_pos),
                    "focus",
                    crate::i18n::current().img_zoom_tip,
                    fp,
                )
                .compact()
                .quiet()
                .on_click(cx.listener(move |_, _, _, c| {
                    c.emit(Changed::Lightbox(
                        crate::desktop::writer::LightboxContent::Image {
                            path: lb_path_btn.clone(),
                            caption: lb_alt_btn.clone(),
                            url: lb_url_btn.clone(),
                        },
                    ));
                })),
            )
            .child({
                let key = format!("img-copy-{node_pos}");
                let copied = writer.is_copied(&key);
                let t = crate::i18n::current();
                IconButton::new(
                    ("img-copy", node_pos),
                    if copied { "check" } else { "copy" },
                    if copied {
                        t.copied
                    } else {
                        t.dlg_copy_image_url
                    },
                    fp,
                )
                .compact()
                .quiet()
                .accent(copied)
                .on_click(cx.listener(move |s, _, _, c| {
                    c.write_to_clipboard(ClipboardItem::new_string(copy_url.clone()));
                    s.mark_copied(key.clone(), c);
                }))
            })
            .when_some(
                (!writer.read_only).then_some(delete_pos).flatten(),
                |d, dpos| {
                    d.child(div().w(px(1.)).h(px(16.)).mx(px(3.)).bg(rgb(fp.edge)))
                        .child(
                            IconButton::new(
                                ("img-del", node_pos),
                                "trash",
                                crate::i18n::current().img_delete_tip,
                                fp,
                            )
                            .compact()
                            .quiet()
                            .danger()
                            .on_click(cx.listener(
                                move |s, _, w, c| {
                                    s.selected_image = None;
                                    if !s.read_only && s.prose.delete_block_at(dpos) {
                                        s.after_prose_edit(w, c);
                                    }
                                    s.focus(w, c);
                                },
                            )),
                        )
                },
            );

        let avail_col = crate::desktop::writer::effective_prose_column(
            writer.column,
            f32::from(writer.scroll.bounds().size.width),
        );
        let max_w = (avail_col - 4.).max(180.);
        let max_h = 480.0_f32;
        let fitted = cached_image_dimensions(writer, &path)
            .map(|nat| fit_image_size(nat, max_w, max_h, custom_width));

        let img_el: AnyElement = if let Some(gif_data) = load_animated_gif(&path) {
            match fitted {
                Some((w, h)) => AnimatedGifElement {
                    id: ElementId::from(("pm-gif", node_pos)),
                    data: gif_data,
                    width: Some(px(w)),
                    height: Some(px(h)),
                    max_w: None,
                    max_h: None,
                    max_w_full: false,
                    rounded: px(6.),
                    object_fit: ObjectFit::Fill,
                }
                .into_any_element(),
                None => AnimatedGifElement {
                    id: ElementId::from(("pm-gif", node_pos)),
                    data: gif_data,
                    width: custom_width.map(px),
                    height: None,
                    max_w: None,
                    max_h: Some(px(max_h)),
                    max_w_full: true,
                    rounded: px(6.),
                    object_fit: ObjectFit::Contain,
                }
                .into_any_element(),
            }
        } else {
            match fitted {
                Some((w, h)) => img(ImageSource::from(path))
                    .w(px(w))
                    .h(px(h))
                    .rounded(px(6.))
                    .object_fit(ObjectFit::Fill)
                    .into_any_element(),
                None => img(ImageSource::from(path))
                    .max_h(px(max_h))
                    .max_w_full()
                    .when_some(custom_width, |el, w| el.w(px(w)))
                    .rounded(px(6.))
                    .object_fit(ObjectFit::Contain)
                    .into_any_element(),
            }
        };

        let mut container = div()
            .id(("pm-img", node_pos))
            .w_full()
            .my(px(8.))
            .flex()
            .flex_col()
            .gap(px(4.));
        container = match cur_align {
            "center" => container.items_center(),
            "right" => container.items_end(),
            _ => container.items_start(),
        };

        return container
            .when(is_selected, |d| d.child(actions_bar))
            .child(
                div()
                    .id(("pm-img-frame", node_pos))
                    .relative()
                    .max_w_full()
                    .rounded(px(8.))
                    .border_2()
                    .border_color(if highlighted {
                        rgb(p.accent).into()
                    } else {
                        transparent_black()
                    })
                    .child(
                        div()
                            .id(("pm-img-hit", node_pos))
                            .cursor_pointer()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |s, ev: &MouseDownEvent, w, c| {
                                    c.stop_propagation();
                                    s.slash = None;
                                    if s.read_only || ev.click_count >= 2 {
                                        c.emit(Changed::Lightbox(
                                            crate::desktop::writer::LightboxContent::Image {
                                                path: lb_path.clone(),
                                                caption: lb_alt.clone(),
                                                url: lb_url.clone(),
                                            },
                                        ));
                                    } else {
                                        s.selected_image = Some(select_key);
                                        let h = s.prose.selection().head();
                                        s.prose.set_text_selection(h, h);
                                        s.focus(w, c);
                                        c.notify();
                                    }
                                }),
                            )
                            .child(img_el),
                    )
                    .when(in_range_selection, |d| {
                        d.child(
                            div()
                                .absolute()
                                .inset_0()
                                .rounded(px(5.5))
                                .bg(p.selection_bg()),
                        )
                    }),
            )
            .when(show_caption, |d| {
                d.child(div().text_size(px(12.)).text_color(rgb(p.muted)).child(alt))
            })
            .into_any_element();
    }

    let card = div()
        .id(("pm-img", node_pos))
        .relative()
        .w_full()
        .my(px(12.))
        .p(px(12.))
        .bg(Hsla {
            a: if p.dark { 0.55 } else { 0.65 },
            ..rgb(p.rail).into()
        })
        .border_1()
        .border_color(Hsla {
            a: 0.60,
            ..rgb(p.edge).into()
        })
        .rounded(px(10.))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(8.));

    if remote_loading {
        let caption = if alt.is_empty() { src.clone() } else { alt };
        card.py(px(28.))
            .child(
                div()
                    .text_color(Hsla {
                        a: 0.65,
                        ..rgb(p.muted).into()
                    })
                    .child(icon("image").with_size(px(22.))),
            )
            .child(
                div()
                    .max_w(px(480.))
                    .text_ellipsis()
                    .text_size(px(12.5))
                    .text_color(rgb(p.ink))
                    .child(caption),
            )
            .child(crate::desktop::ui::UiLoading::inline(
                crate::i18n::current().img_loading_remote,
                p,
            ))
            .into_any_element()
    } else if remote_disabled {
        let fetch_url = src.clone();
        let caption = if alt.is_empty() { src.clone() } else { alt };
        card.py(px(24.))
            .on_mouse_down(MouseButton::Left, |_, _, c| c.stop_propagation())
            .child(
                div()
                    .text_color(rgb(p.muted))
                    .child(icon("image").with_size(px(20.))),
            )
            .child(
                div()
                    .max_w(px(480.))
                    .text_ellipsis()
                    .text_size(px(12.5))
                    .text_color(rgb(p.ink))
                    .child(caption),
            )
            .child(
                div()
                    .text_size(px(11.5))
                    .text_color(rgb(p.muted))
                    .child(crate::i18n::current().img_remote_disabled),
            )
            .child(
                UiButton::new(
                    ("img-load-once", node_pos),
                    crate::i18n::current().img_load_this,
                    p,
                )
                .tone(ButtonTone::Secondary)
                .scale(ButtonScale::Sm)
                .on_click(cx.listener(move |s, _, _, c| {
                    s.request_remote_image(fetch_url.clone(), true, c);
                    c.notify();
                })),
            )
            .into_any_element()
    } else if let Some(err) = remote_error {
        let retry_url = src.clone();
        let copy_url = src.clone();
        let caption = if alt.is_empty() { src.clone() } else { alt };
        card.py(px(24.))
            .on_mouse_down(MouseButton::Left, |_, _, c| c.stop_propagation())
            .child(
                div()
                    .max_w(px(480.))
                    .text_ellipsis()
                    .text_size(px(12.5))
                    .text_color(rgb(p.ink))
                    .child(caption),
            )
            .child(
                div()
                    .max_w(px(520.))
                    .text_size(px(11.5))
                    .text_color(rgb(p.danger()))
                    .child(err),
            )
            .child(
                div()
                    .pt(px(2.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        UiButton::new(
                            ("img-retry", node_pos),
                            crate::i18n::current().img_retry_load,
                            p,
                        )
                        .tone(ButtonTone::Secondary)
                        .scale(ButtonScale::Sm)
                        .icon("refresh")
                        .on_click(cx.listener(move |s, _, _, c| {
                            s.request_remote_image(retry_url.clone(), true, c);
                            c.notify();
                        })),
                    )
                    .child({
                        let key = format!("img-copy-err-{node_pos}");
                        let copied = writer.is_copied(&key);
                        let t = crate::i18n::current();
                        UiButton::new(
                            ("img-copy-err", node_pos),
                            if copied { t.copied } else { t.img_copy_link },
                            p,
                        )
                        .tone(ButtonTone::Ghost)
                        .scale(ButtonScale::Sm)
                        .icon(if copied { "check" } else { "copy" })
                        .accent(copied)
                        .on_click(cx.listener(move |s, _, _, c| {
                            c.write_to_clipboard(ClipboardItem::new_string(copy_url.clone()));
                            s.mark_copied(key.clone(), c);
                        }))
                    }),
            )
            .into_any_element()
    } else {
        let caption = if alt.is_empty() { src.clone() } else { alt };
        let is_selected =
            !writer.read_only && delete_pos.is_some() && writer.selected_image == delete_pos;
        div()
            .w_full()
            .my(px(6.))
            .px(px(12.))
            .py(px(8.))
            .rounded(px(7.))
            .bg(rgb(p.rail))
            .border_1()
            .border_color(if is_selected {
                rgb(p.accent).into()
            } else {
                Hsla {
                    a: 0.50,
                    ..rgb(p.edge).into()
                }
            })
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_color(rgb(p.muted))
                            .child(icon("image").with_size(px(15.))),
                    )
                    .child(
                        div()
                            .text_size(px(12.5))
                            .text_color(rgb(p.ink))
                            .truncate()
                            .child(caption),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(rgb(p.muted))
                            .truncate()
                            .child(if is_other_remote {
                                crate::i18n::current().img_unsupported_protocol
                            } else {
                                crate::i18n::current().img_local_not_found
                            }),
                    ),
            )
            .when_some(
                (!writer.read_only).then_some(delete_pos).flatten(),
                |d, dpos| {
                    d.child(
                        div()
                            .on_mouse_down(MouseButton::Left, |_, _, c| c.stop_propagation())
                            .child(
                                UiButton::new(
                                    ("img-missing-del", node_pos),
                                    crate::i18n::current().remove,
                                    p,
                                )
                                .tone(ButtonTone::Ghost)
                                .scale(ButtonScale::Sm)
                                .icon("trash")
                                .on_click(cx.listener(
                                    move |s, _, w, c| {
                                        if !s.read_only && s.prose.delete_block_at(dpos) {
                                            s.after_prose_edit(w, c);
                                        }
                                        s.focus(w, c);
                                    },
                                )),
                            ),
                    )
                },
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::{percent_decode_utf8, resolve_local_image_path, strip_file_uri};

    #[test]
    fn strip_file_uri_handles_windows_unix_and_percent_encoding() {
        assert_eq!(
            strip_file_uri("file:///C:/Users/insentek/AppData/Roaming/marktext/images/a.png"),
            Some("C:/Users/insentek/AppData/Roaming/marktext/images/a.png")
        );
        assert_eq!(
            strip_file_uri("file://localhost/D:/notes/pic.png"),
            Some("D:/notes/pic.png")
        );
        assert_eq!(
            strip_file_uri("file:///Users/alice/notes/pic.png"),
            Some("/Users/alice/notes/pic.png")
        );
        assert_eq!(strip_file_uri("./assets/a.png"), None);
        assert_eq!(
            percent_decode_utf8("C:/Users/my%20notes/%E6%B5%8B%E8%AF%95.png"),
            "C:/Users/my notes/测试.png"
        );
    }

    #[test]
    fn resolve_local_image_path_handles_canonicalized_base_dir_and_dot_slash() {
        let root = std::env::temp_dir().join(format!("mv-img-resolve-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let assets = root.join("assets");
        let sub = root.join("sub");
        std::fs::create_dir_all(&assets).unwrap();
        std::fs::create_dir_all(&sub).unwrap();
        let img = assets.join("20261224-04906375.png");
        std::fs::write(&img, b"\x89PNG\r\n\x1a\n").unwrap();

        // On Windows, fs::canonicalize returns a `\\?\` verbatim path where raw
        // `base.join("./assets/...")` fails Win32 lookup.
        let canon_root = std::fs::canonicalize(&root).unwrap();
        let canon_sub = std::fs::canonicalize(&sub).unwrap();

        let found = resolve_local_image_path("./assets/20261224-04906375.png", Some(&canon_root));
        assert!(
            found.as_ref().is_some_and(|p| p.is_file()),
            "expected ./assets/... to resolve against canonicalized base_dir: {}",
            canon_root.display()
        );

        let found_parent =
            resolve_local_image_path("../assets/20261224-04906375.png", Some(&canon_sub));
        assert!(
            found_parent.as_ref().is_some_and(|p| p.is_file()),
            "expected ../assets/... to resolve against canonicalized sub base_dir: {}",
            canon_sub.display()
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
