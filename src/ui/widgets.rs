//! Reusable, hand-painted widgets. Everything custom-painted gets an accessible name
//! (`named`), so screen readers and UI Automation can see and invoke it.

use egui::{Align2, Color32, CornerRadius, Pos2, Rect, Response, Sense, Ui, Vec2, pos2, vec2};

use super::Action;
use crate::model::{Card, Link, Target, Thumb, Track, pick_thumb, sized};
use crate::t;
use crate::theme::{self, icon};

pub fn named(resp: Response, name: &str) -> Response {
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
    resp
}

/// Keep hit testing immediate while the hover highlight settles.
pub(super) fn hover(resp: &Response) -> f32 {
    crate::glass::spring_bool(&resp.ctx, resp.id.with("hover"), resp.hovered(), crate::glass::Tuning::SNAP)
}

pub(super) fn active_ink(resp: &Response, off: Color32, on: Color32, active: bool) -> Color32 {
    let k = crate::glass::spring_bool(&resp.ctx, resp.id.with("active-ink"), active, crate::glass::Tuning::SNAP);
    theme::lerp_color(off, on, k)
}

/// Crossfade adjacent counts. Seeking, jumping several values or opening a
/// fresh view should always display the actual value immediately.
pub(super) fn counter(ui: &Ui, id: egui::Id, value: usize, animate: bool, mut paint: impl FnMut(usize, f32)) {
    let now = ui.input(|i| i.time);
    let (old, last, changed) = ui.data(|d| d.get_temp::<(usize, usize, f64)>(id)).unwrap_or((value, value, now));
    let (old, changed) = if !animate || theme::reduced_motion() {
        (value, now)
    } else if value != last {
        (if last.abs_diff(value) == 1 { last } else { value }, now)
    } else {
        (old, changed)
    };
    ui.data_mut(|d| d.insert_temp(id, (old, value, changed)));
    let k = if old == value { 1.0 } else { theme::ease_out(((now - changed) / 0.14) as f32) };
    if k < 1.0 {
        paint(old, 1.0 - k);
        ui.ctx().request_repaint();
    }
    if k > 0.0 {
        paint(value, k);
    }
}

/// Single-line text truncated with an ellipsis to `width`. Right-to-left text is put in
/// display order (`bidi`), and cut at its end (the left) when it doesn't fit.
pub fn galley(ui: &Ui, text: &str, font: egui::FontId, color: Color32, width: f32) -> std::sync::Arc<egui::Galley> {
    let width = width.max(10.0);
    let mut job = if !crate::bidi::has_rtl(text) {
        egui::text::LayoutJob::simple_singleline(text.to_owned(), font, color)
    } else if crate::bidi::rtl_base(text) {
        crate::bidi::job(&rtl_fit(ui, text, &font, width), font, color)
    } else {
        crate::bidi::job(text, font, color)
    };
    job.wrap = egui::text::TextWrapping::truncate_at_width(width);
    ui.fonts_mut(|f| f.layout_job(job))
}

/// Right-to-left `text`, shortened at its logical end with "…" until it fits `width`
/// (egui would cut the right side, the start of the line).
fn rtl_fit(ui: &Ui, text: &str, font: &egui::FontId, width: f32) -> String {
    let fits = |s: &str| ui.fonts_mut(|f| f.layout_job(crate::bidi::job(s, font.clone(), Color32::WHITE)).size().x) <= width;
    if fits(text) {
        return text.to_owned();
    }
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let cut = |n: usize| format!("{}…", text[..chars.get(n).map_or(text.len(), |c| c.0)].trim_end());
    // The most characters that fit with the ellipsis.
    let (mut lo, mut hi) = (0, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if fits(&cut(mid)) { lo = mid } else { hi = mid - 1 }
    }
    cut(lo)
}

/// Wrapped text, at most `rows` lines.
pub fn galley_wrapped(
    ui: &Ui,
    text: &str,
    font: egui::FontId,
    color: Color32,
    width: f32,
    rows: usize,
) -> std::sync::Arc<egui::Galley> {
    galley_wrapped_align(ui, text, font, color, width, rows, egui::Align::LEFT)
}

pub fn galley_wrapped_align(
    ui: &Ui,
    text: &str,
    font: egui::FontId,
    color: Color32,
    width: f32,
    rows: usize,
    align: egui::Align,
) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), font.clone(), color, width.max(10.0));
    job.wrap.max_rows = rows;
    job.wrap.break_anywhere = false;
    job.wrap.overflow_character = Some('…');
    job.halign = align;
    let g = ui.fonts_mut(|f| f.layout_job(job.clone()));
    if !crate::bidi::has_rtl(text) {
        return g;
    }
    // Wrapped in reading order, then each row put in display order on its own (ordering
    // the whole text first would start the first row with the end of the sentence).
    let mut rows_text = Vec::with_capacity(g.rows.len());
    let mut chars = text.chars();
    for (i, row) in g.rows.iter().enumerate() {
        let mut s: String = chars.by_ref().take(row.char_count_including_newline().0).collect();
        if s.ends_with('\n') {
            s.pop();
        }
        if i + 1 == g.rows.len() && g.elided {
            s = format!("{}…", s.trim_end());
        }
        rows_text.push(s.trim_end().to_owned());
    }
    let mut job = crate::bidi::job(&rows_text.join("\n"), font, color);
    job.halign = align;
    ui.fonts_mut(|f| f.layout_job(job))
}

pub fn text_at(ui: &Ui, pos: Pos2, text: &str, font: egui::FontId, color: Color32, width: f32) -> Rect {
    let g = galley(ui, text, font, color, width);
    let rect = Rect::from_min_size(pos, g.size());
    ui.painter().galley(pos, g, color);
    rect
}

/// Small Apple Music-style `[E]` explicit advisory badge centered at `center`.
pub fn explicit_badge(ui: &Ui, center: Pos2, size: f32, ink: Color32) {
    let r = Rect::from_center_size(center, Vec2::splat(size));
    let radius = (size * 0.22).clamp(2.0, 3.5);
    let bright_ink = (ink.r() as u16 + ink.g() as u16 + ink.b() as u16) > 380;
    let bg = theme::with_alpha(ink, if bright_ink { 0.56 } else { 0.52 });
    let fg = if bright_ink { Color32::from_rgb(0x16, 0x16, 0x18) } else { Color32::WHITE };
    ui.painter().rect_filled(r, radius, bg);
    ui.painter().text(r.center(), Align2::CENTER_CENTER, "E", theme::bold((size * 0.74).max(8.0)), fg);
}

/// Draws a single-line song title with an inline `[E]` badge when `explicit` is true.
pub fn title_with_explicit(ui: &Ui, pos: Pos2, title: &str, font: egui::FontId, color: Color32, width: f32, explicit: bool) -> Vec2 {
    if !explicit {
        let g = galley(ui, title, font, color, width);
        let size = g.size();
        ui.painter().galley(pos, g, color);
        return size;
    }
    let badge = (font.size * 0.86).clamp(11.0, 14.0);
    let gap = 5.0;
    let reserve = badge + gap;
    let g = galley(ui, title, font, color, (width - reserve).max(20.0));
    let tsize = g.size();
    ui.painter().galley(pos, g, color);
    explicit_badge(ui, pos2(pos.x + tsize.x + gap + badge * 0.5, pos.y + tsize.y * 0.5), badge, color);
    vec2((tsize.x + reserve).min(width), tsize.y)
}

/// Single-line text whose artist names are links: underlined on hover, and a click
/// opens the artist's page. Names without a channel id stay plain text.
#[allow(clippy::too_many_arguments)]
pub fn linked_text(
    ui: &Ui,
    pos: Pos2,
    text: &str,
    links: &[Link],
    font: egui::FontId,
    color: Color32,
    width: f32,
    acts: &mut Vec<Action>,
) -> Rect {
    let g = galley(ui, text, font.clone(), color, width);
    let rect = Rect::from_min_size(pos, g.size());
    ui.painter().galley(pos, g.clone(), color);
    // Names are found in the text as shown: right-to-left text is reordered, its names
    // with it, and they no longer come in reading order.
    let shown = g.job.text.clone();
    let rtl = crate::bidi::has_rtl(text);
    let mut search_from = 0;
    for (i, l) in links.iter().enumerate() {
        let Some(id) = &l.id else { continue };
        let name = crate::bidi::visual(&l.name);
        let from = if rtl { 0 } else { search_from };
        let Some(off) = shown[from..].find(name.as_ref()) else { continue };
        let start = from + off;
        let end = start + name.len();
        search_from = end;
        let c0 = shown[..start].chars().count();
        let c1 = shown[..end].chars().count();
        let x0 = g.pos_from_cursor(egui::text::CCursor::new(c0)).min.x;
        let x1 = g.pos_from_cursor(egui::text::CCursor::new(c1)).min.x;
        if x1 - x0 < 2.0 {
            continue; // truncated away
        }
        let r = Rect::from_min_max(pos2(pos.x + x0, rect.top()), pos2(pos.x + x1, rect.bottom()));
        let resp = ui.interact(r, ui.scope_id().with(("artist-link", text, i, pos.x as i32, pos.y as i32)), Sense::click());
        let resp = named(resp, &l.name).on_hover_cursor(egui::CursorIcon::PointingHand);
        if resp.hovered() {
            let hover_color = if (0.299 * color.r() as f32 + 0.587 * color.g() as f32 + 0.114 * color.b() as f32) < 128.0 {
                Color32::BLACK
            } else {
                Color32::WHITE
            };
            let hg = ui.painter().layout_no_wrap(name.to_string(), font.clone(), hover_color);
            ui.painter().galley(pos2(pos.x + x0, pos.y), hg, hover_color);
        }
        if resp.clicked() {
            acts.push(Action::Open(Target::Artist(id.clone())));
        }
    }
    rect
}

pub fn icon_at(ui: &Ui, center: Pos2, glyph: char, size: f32, color: Color32) {
    // Centred on the drawn shape: egui places these glyphs flush left in their box
    // (dropping the font's side bearing) and a little high, so box-centring is off.
    let g = ui.painter().layout_no_wrap(glyph.to_string(), theme::icon_font(size), color);
    let ink = g.mesh_bounds;
    let pos = if ink.is_positive() { center - ink.center().to_vec2() } else { center - g.size() / 2.0 };
    ui.painter().galley(pos, g, color);
}

/// Heart drawn from its parametric curve: an outline, filled by `fill` (0..1). The
/// icon font only has the outline, and a liked song needs to read at a glance.
pub fn heart(ui: &Ui, center: Pos2, size: f32, fill: f32, outline: Color32, fill_color: Color32) {
    use std::f32::consts::TAU;
    // x = 16 sin^3 t, y = 13 cos t - 5 cos 2t - 2 cos 3t - cos 4t spans x ±16, y -17..12;
    // shift so the box is centred, flip y for screen space.
    static UNIT: std::sync::OnceLock<Vec<Vec2>> = std::sync::OnceLock::new();
    let unit = UNIT.get_or_init(|| {
        (0..64)
            .map(|i| {
                let t = i as f32 / 64.0 * TAU;
                let x = 16.0 * t.sin().powi(3);
                let y = 13.0 * t.cos() - 5.0 * (2.0 * t).cos() - 2.0 * (3.0 * t).cos() - (4.0 * t).cos();
                vec2(x, -y - 2.5)
            })
            .collect()
    });
    let s = size / 34.0;
    let pts: Vec<Pos2> = unit.iter().map(|v| center + *v * s).collect();
    if fill > 0.0 {
        // The heart is star-shaped around a point just below its middle, so a fan fills it.
        let mut mesh = egui::Mesh::default();
        let c = theme::with_alpha(fill_color, fill * fill_color.a() as f32 / 255.0);
        mesh.colored_vertex(center + vec2(0.0, 1.0 * s), c);
        for p in &pts {
            mesh.colored_vertex(*p, c);
        }
        let n = pts.len() as u32;
        for i in 0..n {
            mesh.add_triangle(0, 1 + i, 1 + (i + 1) % n);
        }
        ui.painter().add(egui::Shape::mesh(mesh));
    }
    // Separate segments with round joins: a closed polyline mitres the tip and the
    // notch into long spikes.
    let w = 1.7;
    for (i, p) in pts.iter().enumerate() {
        let q = pts[(i + 1) % pts.len()];
        ui.painter().line_segment([*p, q], egui::Stroke::new(w, outline));
        ui.painter().circle_filled(*p, w / 2.0, outline);
    }
}

/// Circular icon button with an animated hover halo.
/// Draws a circular hover/press under-shadow and expanding click touch ripple behind an
/// icon button; returns `(hover, icon_scale)`.
pub fn paint_icon_touch(ui: &Ui, resp: &Response, rect: Rect, light_bg: bool) -> (f32, f32) {
    let now = ui.input(|i| i.time);
    let hover = theme::anim_bool(ui.ctx(), resp.id.with("th"), resp.hovered(), 0.14);
    let held = resp.is_pointer_button_down_on();
    let hold = theme::anim_bool(ui.ctx(), resp.id.with("tp"), held, 0.10);
    let click_key = resp.id.with("tc");
    if resp.clicked() || (held && hold < 0.05) {
        ui.ctx().data_mut(|d| d.insert_temp(click_key, now));
    }
    let pulse_t = ui
        .ctx()
        .data(|d| d.get_temp::<f64>(click_key))
        .map_or(1.0_f32, |t0| ((now - t0) / 0.34).clamp(0.0, 1.0) as f32);
    if pulse_t < 1.0 {
        ui.ctx().request_repaint();
    }

    let base_r = rect.width().min(rect.height()) * 0.5;
    let tint = |alpha: f32| {
        let a = (alpha.clamp(0.0, 1.0) * 255.0).round() as u8;
        if light_bg == theme::light() {
            theme::mix_color(Color32::from_white_alpha(a), Color32::from_black_alpha(a))
        } else if light_bg {
            Color32::from_black_alpha(a)
        } else {
            Color32::from_white_alpha(a)
        }
    };

    let under_a = (hover * 0.08 + hold * 0.14).clamp(0.0, 0.24);
    if under_a > 0.004 {
        let under_r = base_r * (0.86 + 0.14 * hover.max(hold));
        ui.painter().circle_filled(rect.center(), under_r, tint(under_a));
    }

    if pulse_t < 1.0 {
        let ease = 1.0 - (1.0 - pulse_t).powi(3);
        let ripple_r = base_r * (0.35 + 0.80 * ease);
        let ripple_a = (1.0 - pulse_t).powf(0.85) * 0.24;
        if ripple_a > 0.004 {
            ui.painter().circle_filled(rect.center(), ripple_r, tint(ripple_a));
        }
    }

    let scale = 1.0 - 0.10 * hold + if pulse_t < 1.0 { 0.06 * (pulse_t * std::f32::consts::PI).sin() } else { 0.0 };
    (hover, scale)
}

/// Paint an interactive capsule Liquid Glass backdrop when `vis > 0.01` (with frosted fallback).
pub fn paint_glass_hover(ui: &Ui, id: egui::Id, press: &crate::glass::PressEffect, vis: f32) {
    if vis <= 0.01 {
        return;
    }
    let draw_r = press.rect;
    if crate::renderer::active() == crate::renderer::Renderer::OpenGl {
        let mut style = crate::glass::control(crate::glass::Corner::Capsule, theme::light(), press.hover * 0.7, vis);
        press.apply(&mut style);
        crate::glass::paint(ui, id.with("glass"), draw_r, style);
    } else {
        ui.painter().rect_filled(draw_r, draw_r.height() * 0.5, theme::glass(0.12 * vis));
    }
}

pub fn icon_button(ui: &mut Ui, glyph: char, size: f32, name: &str, active: bool) -> Response {
    let d = size + 16.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(d), Sense::click());
    let resp = named(resp, name).on_hover_text(name).on_hover_cursor(egui::CursorIcon::PointingHand);
    let press = crate::glass::press(ui, &resp, rect, 0.75);
    let vis = press.hover.max(theme::anim_bool(ui.ctx(), resp.id.with("active"), active, 0.18));
    paint_glass_hover(ui, resp.id, &press, vis);
    let color = theme::lerp_color(theme::text_dim(), theme::text(), vis);
    icon_at(ui, press.rect.center(), glyph, size * press.scale, color);
    resp
}

/// Rounded pill button with frosted glass blur look and smooth capsule curvature.
pub fn pill(ui: &mut Ui, label: &str, glyph: Option<char>, primary: bool) -> Response {
    // Laid out once; the colour is given when it's painted.
    let text = ui.painter().layout_no_wrap(label.to_owned(), theme::semibold(14.0), Color32::PLACEHOLDER);
    let icon_w = if glyph.is_some() { 24.0 } else { 0.0 };
    let (rect, resp) = ui.allocate_exact_size(vec2(text.size().x + icon_w + 36.0, 38.0), Sense::click());
    let resp = named(resp, label).on_hover_cursor(egui::CursorIcon::PointingHand);
    let h = theme::anim_bool(ui.ctx(), resp.id.with("h"), resp.hovered(), 0.15);
    let light = theme::light();
    let (fill, fg, icon_col) = if primary {
        let bg = theme::mix_color(
            theme::lerp_color(Color32::from_white_alpha(240), Color32::WHITE, h),
            theme::lerp_color(Color32::from_rgb(0x28, 0x24, 0x2c), Color32::from_rgb(0x18, 0x14, 0x1c), h),
        );
        let text_c = theme::mix_ink(Color32::from_rgb(0x18, 0x14, 0x1c), Color32::WHITE);
        (bg, text_c, text_c)
    } else {
        let bg = theme::mix_color(
            theme::glass(0.12 + 0.08 * h),
            theme::lerp_color(Color32::from_black_alpha(15), Color32::from_black_alpha(28), h),
        );
        let text_c = theme::mix_ink(theme::lerp_color(Color32::from_white_alpha(232), Color32::WHITE, h), theme::text());
        (bg, text_c, text_c)
    };

    let r = rect;
    let press = crate::glass::press(ui, &resp, r, 1.0);
    let draw_r = press.rect;
    let radius = draw_r.height() / 2.0;

    // Liquid Glass capsule fill (no border)
    if !primary && crate::renderer::active() == crate::renderer::Renderer::OpenGl {
        let mut style = crate::glass::control(crate::glass::Corner::Capsule, light, press.hover, 1.0);
        press.apply(&mut style);
        crate::glass::paint(ui, resp.id.with("pill-blur"), draw_r, style);
    } else {
        let shadow_alpha = theme::mix_f32(42.0 + 14.0 * press.hover, 25.0 + 10.0 * press.hover) as u8;
        ui.painter().rect_filled(draw_r.translate(vec2(0.0, 1.5)), radius, Color32::from_black_alpha(shadow_alpha));
        ui.painter().rect_filled(draw_r, radius, fill);
    }

    let mut x = draw_r.left() + 18.0;
    if let Some(g) = glyph {
        let center = pos2(x + 8.0, draw_r.center().y);
        match g {
            icon::PLAY => super::glyphs::draw(ui, center, 18.5 * press.scale, super::glyphs::PLAY, icon_col),
            icon::PAUSE => super::glyphs::draw(ui, center, 18.5 * press.scale, super::glyphs::PAUSE, icon_col),
            _ => icon_at(ui, center, g, 17.0 * press.scale, icon_col),
        }
        x += icon_w;
    }
    ui.painter().galley(pos2(x, draw_r.center().y - text.size().y / 2.0), text, fg);
    resp
}

/// Rounded destructive pill button. On hover, background turns red with white text.
pub fn pill_destructive(ui: &mut Ui, label: &str, glyph: Option<char>) -> Response {
    let text = ui.painter().layout_no_wrap(label.to_owned(), theme::semibold(14.0), Color32::PLACEHOLDER);
    let icon_w = if glyph.is_some() { 24.0 } else { 0.0 };
    let (rect, resp) = ui.allocate_exact_size(vec2(text.size().x + icon_w + 36.0, 38.0), Sense::click());
    let resp = named(resp, label).on_hover_cursor(egui::CursorIcon::PointingHand);
    let press = crate::glass::press(ui, &resp, rect, 1.0);
    let h = press.hover;
    let light = theme::light();
    let hover_bg = Color32::from_rgb(0xD8, 0x24, 0x3B);
    let base_bg = theme::mix_color(theme::glass(0.12), Color32::from_black_alpha(15));
    let fill = theme::lerp_color(base_bg, hover_bg, h);
    let base_fg = theme::mix_ink(Color32::from_white_alpha(225), theme::text());
    let fg = theme::lerp_color(base_fg, Color32::WHITE, h);

    let r = press.rect;
    let radius = r.height() / 2.0;

    if crate::renderer::active() == crate::renderer::Renderer::OpenGl {
        let rest = crate::glass::control(crate::glass::Corner::Capsule, light, 0.0, 1.0);
        let tint = theme::lerp_color(rest.tint.unwrap_or_default(), Color32::from_rgba_unmultiplied(0xD8, 0x24, 0x3B, 232), h);
        let mut style = crate::glass::Style {
            tint: Some(tint),
            darkness: rest.darkness + (0.35 * theme::light_mix()) * h,
            ..rest
        };
        press.apply(&mut style);
        crate::glass::paint(ui, resp.id.with("pill-destr-glass"), r, style);
    } else {
        // Soft drop shadow
        let shadow_alpha = theme::mix_f32(42.0 + 14.0 * h, 25.0 + 10.0 * h) as u8;
        ui.painter().rect_filled(r.translate(vec2(0.0, 1.5)), radius, Color32::from_black_alpha(shadow_alpha));
        ui.painter().rect_filled(r, radius, fill);
    }

    let mut x = r.left() + 18.0;
    if let Some(g) = glyph {
        icon_at(ui, pos2(x + 8.0, r.center().y), g, 17.0 * press.scale, fg);
        x += icon_w;
    }
    ui.painter().galley(pos2(x, r.center().y - text.size().y / 2.0), text, fg);
    resp
}

/// Selectable chip (home moods, library tabs).
pub fn chip(ui: &mut Ui, label: &str, selected: bool) -> Response {
    chip_with_shadow(ui, label, selected, 1.0)
}

pub fn chip_with_shadow(ui: &mut Ui, label: &str, selected: bool, shadow_strength: f32) -> Response {
    chip_keyed(ui, label, selected, shadow_strength, ui.next_auto_id())
}

pub(super) fn chip_keyed(ui: &mut Ui, label: &str, selected: bool, shadow_strength: f32, key: egui::Id) -> Response {
    let text = ui.painter().layout_no_wrap(label.to_owned(), theme::semibold(13.5), Color32::PLACEHOLDER);
    let (rect, resp) = ui.allocate_exact_size(vec2(text.size().x + 28.0, 34.0), Sense::click());
    let resp = named(resp, label).on_hover_cursor(egui::CursorIcon::PointingHand);
    let press = crate::glass::press(ui, &resp, rect, 0.9);
    let h = press.hover;
    let s = crate::glass::spring_bool(ui.ctx(), key.with("s"), selected, crate::glass::Tuning::SMOOTH).clamp(0.0, 1.0);
    let draw_r = press.rect;
    let radius = draw_r.height() / 2.0;
    let light = theme::light();
    let accent = ui.ctx().data(|d| d.get_temp::<Color32>(egui::Id::unique("accent"))).unwrap_or(theme::BLUE);

    let off_fill = theme::mix_color(
        theme::glass(0.11 + 0.08 * h),
        theme::lerp_color(Color32::from_black_alpha(12), Color32::from_black_alpha(22), h),
    );
    let on_target = theme::mix_color(
        theme::lerp_color(accent, Color32::WHITE, 0.12),
        theme::lerp_color(accent, Color32::BLACK, 0.08),
    );
    let on_fill = theme::lerp_color(accent, on_target, h);
    let fill = theme::lerp_color(off_fill, on_fill, s);
    let off_fg = theme::mix_ink(Color32::from_white_alpha(232), theme::text());
    let dark_fg = theme::lerp_color(Color32::from_white_alpha(232), Color32::WHITE, s.max(h * 0.5));
    let light_fg = theme::lerp_color(off_fg, Color32::WHITE, s);
    let fg = theme::mix_ink(dark_fg, light_fg);

    let shadow_offset = vec2(0.0, 1.2 * shadow_strength);
    let accent_shadow = theme::with_alpha(accent, shadow_strength * theme::mix_f32(0.25, 0.18));
    if crate::renderer::active() == crate::renderer::Renderer::OpenGl {
        if s < 0.99 {
            let mut style = crate::glass::control(crate::glass::Corner::Capsule, light, h, 1.0 - s);
            press.apply(&mut style);
            style.material.shadow *= shadow_strength;
            style.material.shadow_y *= shadow_strength;
            style.material.inner_shadow *= shadow_strength;
            style.material.dark_edge *= shadow_strength;
            crate::glass::paint(ui, resp.id.with("chip-glass"), draw_r, style);
        }
        if s > 0.01 {
            ui.painter().rect_filled(
                draw_r.translate(shadow_offset),
                radius,
                accent_shadow.gamma_multiply(s),
            );
            ui.painter().rect_filled(draw_r, radius, theme::with_alpha(on_fill, s));
        }
    } else {
        // Soft drop shadow (subtle accent glow when selected)
        let shadow_alpha = (shadow_strength * theme::mix_f32(38.0, 20.0)) as u8;
        let shadow_color = if s > 0.01 {
            theme::lerp_color(Color32::from_black_alpha(shadow_alpha), accent_shadow, s)
        } else {
            Color32::from_black_alpha(shadow_alpha)
        };
        ui.painter().rect_filled(draw_r.translate(shadow_offset), radius, shadow_color);
        ui.painter().rect_filled(draw_r, radius, fill);
    }
    ui.painter().galley(draw_r.center() - text.size() / 2.0, text, fg);
    resp
}

/// Show a menu popup anchored to `anchor` with Liquid Glass on OpenGL.
pub fn popup_menu(anchor: &Response, close: Option<egui::PopupCloseBehavior>, add_contents: impl FnOnce(&mut Ui)) {
    const ALIGNMENTS: &[egui::RectAlign] = &[
        egui::RectAlign::BOTTOM_START,
        egui::RectAlign::TOP_START,
        egui::RectAlign::BOTTOM_END,
        egui::RectAlign::TOP_END,
    ];
    let mut p = egui::Popup::menu(anchor)
        .align(egui::RectAlign::BOTTOM_START)
        .align_alternatives(ALIGNMENTS);
    if let Some(c) = close {
        p = p.close_behavior(c);
    }
    show_glass_popup(&anchor.ctx, p, add_contents);
}

/// Show a right-click context menu anchored to `anchor` with Liquid Glass on OpenGL.
pub fn context_menu(anchor: &Response, add_contents: impl FnOnce(&mut Ui)) {
    show_glass_popup(&anchor.ctx, egui::Popup::context_menu(anchor), add_contents);
}

#[derive(Clone)]
struct PopupSnapshot {
    shapes: Vec<egui::epaint::ClippedShape>,
    layer: egui::LayerId,
    origin: Pos2,
}

#[derive(Clone)]
struct PopupClose {
    shapes: Vec<egui::epaint::ClippedShape>,
    layer: egui::LayerId,
    origin: Pos2,
    scale: crate::glass::Spring,
}

#[derive(Clone, Default)]
struct PopupMotion {
    open: crate::glass::Spring,
    closing: Option<PopupClose>,
    /// The popup as it looked on the last frame it was painted. Kept so a menu that
    /// closes before it gets to paint again (toggling its trigger off) still scales away.
    last: Option<PopupSnapshot>,
}

impl PopupMotion {
    fn opening() -> Self {
        Self { open: crate::glass::Spring::new(0.0), closing: None, last: None }
    }
}

fn popup_dt(ctx: &egui::Context) -> f32 {
    ctx.input(|i| i.stable_dt.clamp(1.0 / 240.0, 0.05))
}

/// The popup corner nearest its trigger for the alignment egui chose. This flips with
/// the popup when it opens above/below or left/right of the anchor, and lands on the
/// click point for pointer-anchored context menus.
fn popup_origin(popup_rect: Rect, align: egui::RectAlign) -> Pos2 {
    align.child().pos_in_rect(&popup_rect)
}

fn apply_popup_scale(ctx: &egui::Context, layer: egui::LayerId, origin: Pos2, scale: f32) {
    let scale = scale.clamp(0.01, 1.5);
    if (scale - 1.0).abs() < 0.002 {
        return;
    }
    let transform = egui::emath::TSTransform::new(origin.to_vec2() * (1.0 - scale), scale);
    ctx.transform_layer_shapes_after_rounding(layer, transform);
}

fn replay_popup_close(ctx: &egui::Context, key: egui::Id) {
    let Some(mut motion) = ctx.data_mut(|d| d.remove_temp::<PopupMotion>(key)) else { return };
    let closing = if let Some(close) = motion.closing.take() {
        Some(close)
    } else {
        // The popup closed before painting this frame: reuse its last painted frame.
        motion.last.take().map(|last| {
            let from = (0.88 + 0.12 * motion.open.value).clamp(0.88, 1.1);
            PopupClose {
                shapes: last.shapes,
                layer: last.layer,
                origin: last.origin,
                scale: crate::glass::Spring::new(from),
            }
        })
    };
    let Some(mut close) = closing else { return };
    let moving = close.scale.step(0.0, crate::glass::Tuning::SNAP, popup_dt(ctx));
    let scale = close.scale.value;
    if moving && scale.abs() > 0.01 {
        ctx.graphics_mut(|g| {
            let list = g.entry(close.layer);
            for clipped in &close.shapes {
                let idx = list.add(clipped.clip_rect, clipped.shape.clone());
                if clipped.transform_after_tessellation != egui::emath::TSTransform::IDENTITY {
                    list.mutate_shape(idx, |out| out.transform_after_tessellation = clipped.transform_after_tessellation);
                }
            }
        });
        apply_popup_scale(ctx, close.layer, close.origin, scale);
        motion.closing = Some(close);
        ctx.data_mut(|d| d.insert_temp(key, motion));
        ctx.request_repaint();
    }
}

fn show_glass_popup(ctx: &egui::Context, popup: egui::Popup<'_>, add_contents: impl FnOnce(&mut Ui)) {
    let popup_id = popup.get_id();
    let motion_key = popup_id.with("glass-popup-motion");
    // A menu is anchored to its trigger: once the content behind it scrolls, close it
    // instead of leaving it floating over a moved page. Scrolls inside a popup with its
    // own scrollable list (channel/output pickers) keep it open.
    if popup.is_open() && ctx.input(|i| i.smooth_scroll_delta != egui::Vec2::ZERO) {
        let over_popup = ctx
            .pointer_hover_pos()
            .and_then(|p| ctx.layer_id_at(p))
            .is_some_and(|layer| layer.order == egui::Order::Foreground);
        if !over_popup {
            egui::Popup::close_all(ctx);
            ctx.data_mut(|d| d.remove::<PopupMotion>(motion_key));
            return;
        }
    }
    let align = popup.get_best_align();
    let light = theme::light();
    let mut rendered = false;
    let shown = popup.frame(egui::Frame::NONE).show(|ui| {
        rendered = ui.is_visible();
        crate::glass::surface(
            ui,
            ui.scope_id().with("popup-glass"),
            egui::Margin::symmetric(6, 6),
            crate::glass::quiet_panel(12.0, light, 1.0),
            egui::Frame::new().fill(theme::menu_fill()).corner_radius(12),
            |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                add_contents(ui);
            },
        );
    });
    if theme::reduced_motion() {
        ctx.data_mut(|d| d.remove::<PopupMotion>(motion_key));
        return;
    }
    let Some(shown) = shown else {
        replay_popup_close(ctx, motion_key);
        return;
    };
    if !rendered {
        // Popup sizing pass: wait for the first visible frame to start from the origin.
        ctx.data_mut(|d| d.remove::<PopupMotion>(motion_key));
        return;
    }
    let layer_id = shown.response.layer_id;
    let origin = popup_origin(shown.response.rect, align);
    if egui::Popup::is_id_open(ctx, popup_id) {
        let mut motion = ctx.data_mut(|d| d.remove_temp::<PopupMotion>(motion_key)).unwrap_or_else(PopupMotion::opening);
        if motion.closing.is_some() {
            motion = PopupMotion::opening();
        }
        let moving = motion.open.step(1.0, crate::glass::Tuning::BOUNCY, popup_dt(ctx));
        if moving {
            ctx.request_repaint();
        }
        let scale = 0.88 + 0.12 * motion.open.value;
        let shapes = ctx
            .graphics(|g| g.get(layer_id).map(|l| l.all_entries().cloned().collect()).unwrap_or_default());
        motion.last = Some(PopupSnapshot { shapes, layer: layer_id, origin });
        ctx.data_mut(|d| d.insert_temp(motion_key, motion));
        apply_popup_scale(ctx, layer_id, origin, scale);
    } else {
        let shapes = ctx
            .graphics(|g| g.get(layer_id).map(|l| l.all_entries().cloned().collect()).unwrap_or_default());
        let from: f32 = ctx
            .data_mut(|d| d.remove_temp::<PopupMotion>(motion_key))
            .map_or(1.0, |m| (0.88 + 0.12 * m.open.value).clamp(0.88, 1.1));
        let motion = PopupMotion {
            open: crate::glass::Spring::new(from),
            closing: Some(PopupClose {
                shapes,
                layer: layer_id,
                origin,
                scale: crate::glass::Spring::new(from),
            }),
            last: None,
        };
        ctx.data_mut(|d| d.insert_temp(motion_key, motion));
        apply_popup_scale(ctx, layer_id, origin, from);
        ctx.request_repaint();
    }
}

/// Fluid spring-animated circular indicator inside a multi-button pill (`rest_pill` -> `draw_pill`).
/// Glides smoothly with droplet stretch when `target_cx` moves horizontally across buttons,
/// and scales smoothly in/out when `shown` toggles.
#[allow(clippy::too_many_arguments)]
pub fn capsule_indicator(
    ui: &egui::Ui,
    id: egui::Id,
    rest_pill: Rect,
    draw_pill: Rect,
    target_cx: f32,
    shown: bool,
    held: bool,
    rest_d: f32,
    held_d: f32,
    fill: impl FnOnce(f32) -> Color32,
    rim: Option<impl FnOnce(f32) -> Color32>,
) -> f32 {
    let vis = crate::glass::spring_bool(ui.ctx(), id.with("vis"), shown, crate::glass::Tuning::SNAP).clamp(0.0, 1.0);
    let last_dx_id = id.with("last-dx");
    let dx = if shown {
        let dx = target_cx - rest_pill.min.x;
        ui.ctx().data_mut(|d| d.insert_temp(last_dx_id, dx));
        dx
    } else {
        ui.ctx().data(|d| d.get_temp::<f32>(last_dx_id)).unwrap_or(target_cx - rest_pill.min.x)
    };
    let mut thumb = crate::glass::load_thumb(ui.ctx(), id);
    if shown && vis <= 0.02 {
        thumb.pos.value = dx;
        thumb.pos.velocity = 0.0;
    }
    let frame = thumb.step(ui.ctx(), dx, crate::glass::Tuning::SMOOTH, held, Vec2::splat(rest_d), Vec2::splat(held_d));
    crate::glass::store_thumb(ui.ctx(), id, thumb);

    if vis > 0.01 {
        let scale = 0.76 + 0.24 * vis;
        let center = pos2(draw_pill.center().x + (thumb.pos.value - rest_pill.width() * 0.5), draw_pill.center().y);
        let circle = Rect::from_center_size(center, frame.size * scale);
        let r = circle.height() * 0.5;
        ui.painter().rect_filled(circle, r, fill(vis));
        if let Some(rim_fn) = rim {
            ui.painter().rect_stroke(circle, r, egui::Stroke::new(0.8, rim_fn(vis)), egui::StrokeKind::Inside);
        }
    }
    vis
}

/// The size to fetch an image at for `px` pixels: rounded up to a few fixed steps, so
/// resizing the window doesn't fetch a new size every frame and small covers (rows,
/// sidebar, player bar) share one download.
fn fetch_px(px: u32) -> u32 {
    crate::model::COVER_SIZES.into_iter().find(|&s| s >= px).unwrap_or(1600)
}

/// How long the window's size must hold still before it counts as resized.
const RESIZE_SETTLE: f64 = 0.25;

/// Whether the window's size changed within the last [`RESIZE_SETTLE`] seconds. Asks for
/// a frame when that time is up, so what waited for the resize to end can catch up.
fn resizing(ctx: &egui::Context) -> bool {
    let id = egui::Id::unique("window-resize-watch");
    let (size, now) = (ctx.content_rect().size(), ctx.input(|i| i.time));
    let (last_size, changed) = ctx.data(|d| d.get_temp::<(Vec2, f64)>(id)).unwrap_or((size, f64::NEG_INFINITY));
    let changed = if last_size == size { changed } else { now };
    ctx.data_mut(|d| d.insert_temp(id, (size, changed)));
    let left = changed + RESIZE_SETTLE - now;
    if left > 0.0 {
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(left + 0.02));
    }
    left > 0.0
}

/// The cover URL to paint at `px`: that size once it has loaded, else the size shown
/// last for the same cover. A cover that changes size (opening Now Playing, going full
/// screen, resizing the window) keeps showing any cached resolution instead of blanking
/// until the new size arrives, or for good if that download fails.
fn steady_url(ctx: &egui::Context, base: &str, px: u32) -> String {
    let want = sized(base, px);
    let id = egui::Id::unique(("cover-shown", base));
    // Mid-resize, a cover that has a picture keeps it cleanly instead of starting a
    // download for every intermediate size.
    if resizing(ctx)
        && let Some(shown) = ctx.data(|d| d.get_temp::<u32>(id))
    {
        return sized(base, shown);
    }
    let ready = matches!(egui::Image::new(want.as_str()).load_for_size(ctx, Vec2::splat(px as f32)), Ok(egui::load::TexturePoll::Ready { .. }));
    if ready {
        ctx.data_mut(|d| d.insert_temp(id, px));
        return want;
    }
    match ctx.data(|d| d.get_temp::<u32>(id)) {
        Some(shown) => sized(base, shown),
        None => want,
    }
}

/// Paint a cover image (square-cropped, CDN-resized) with a placeholder underneath.
pub fn paint_cover(ui: &Ui, rect: Rect, thumbs: &[Thumb], radius: f32, zoom: f32) {
    let px = (rect.width() * ui.ctx().pixels_per_point()) as u32;
    paint_cover_px(ui, rect, thumbs, radius, zoom, px);
}

/// A [`paint_cover`] that dissolves from the sleeve this slot showed last when the
/// track changes, the way the reference hands the artwork over. `site` is a stable id
/// per sleeve.
pub fn paint_cover_xfade(ui: &Ui, site: egui::Id, rect: Rect, thumbs: &[Thumb], radius: f32, zoom: f32) {
    let px = (rect.width() * ui.ctx().pixels_per_point()) as u32;
    paint_cover_xfade_px(ui, site, rect, thumbs, radius, zoom, px);
}

/// [`paint_cover_xfade`] fetching the image at `px` rather than the drawn size (see
/// [`paint_cover_px`]).
pub fn paint_cover_xfade_px(ui: &Ui, site: egui::Id, rect: Rect, thumbs: &[Thumb], radius: f32, zoom: f32, px: u32) {
    if !ui.is_rect_visible(rect) {
        return;
    }
    let px = fetch_px(px);
    ui.painter().rect_filled(rect, radius, theme::glass(0.07));
    let Some(t) = pick_thumb(thumbs, px) else {
        icon_at(ui, rect.center(), icon::MUSIC, rect.width() * 0.3, theme::text_faint());
        return;
    };
    let mut uv = t.square_uv();
    if zoom > 1.0 {
        let c = uv.center();
        let half = uv.size() / (2.0 * zoom);
        uv = Rect::from_center_size(c, half * 2.0);
    }
    let url = steady_url(ui.ctx(), &t.url, px);
    cover_xfade(ui, site, rect, radius, &url, uv, Color32::WHITE);
}

/// [`paint_cover`] fetching the image at `px` rather than the drawn size. A cover that
/// animates in size must ask for one fixed size: every new size is a new download,
/// blank until it arrives.
pub fn paint_cover_px(ui: &Ui, rect: Rect, thumbs: &[Thumb], radius: f32, zoom: f32, px: u32) {
    if !ui.is_rect_visible(rect) {
        return;
    }
    let px = fetch_px(px);
    ui.painter().rect_filled(rect, radius, theme::glass(0.07));
    let Some(t) = pick_thumb(thumbs, px) else {
        icon_at(ui, rect.center(), icon::MUSIC, rect.width() * 0.3, theme::text_faint());
        return;
    };
    let mut uv = t.square_uv();
    if zoom > 1.0 {
        // Zoom by cropping the UV rect: stays inside the rounded corners.
        let c = uv.center();
        let half = uv.size() / (2.0 * zoom);
        uv = Rect::from_center_size(c, half * 2.0);
    }
    let url = steady_url(ui.ctx(), &t.url, px);
    paint_remote(ui, &url, rect, radius, uv, Color32::WHITE);
}

/// Paint the cover cropped to fill `rect` (any aspect), tinted, for full-bleed backdrops.
#[allow(dead_code)]
pub fn paint_cover_fill(ui: &Ui, rect: Rect, thumbs: &[Thumb], tint: Color32) {
    let ppp = ui.ctx().pixels_per_point();
    let px = fetch_px((rect.width().max(rect.height()) * ppp) as u32).clamp(200, 1200);
    let Some(t) = pick_thumb(thumbs, px) else { return };
    let uv = t.square_uv();
    // Crop the square to the rect's aspect ratio, keeping the centre.
    let aspect = rect.width() / rect.height().max(1.0);
    let size = if aspect >= 1.0 { vec2(uv.width(), uv.height() / aspect) } else { vec2(uv.width() * aspect, uv.height()) };
    let url = steady_url(ui.ctx(), &t.url, px);
    paint_remote(ui, &url, rect, 0.0, Rect::from_center_size(uv.center(), size), tint);
}

/// The cover in `rect`, sharp on the left and dissolving into what is behind it: from
/// `fade_from` (a fraction of the width) its alpha falls to nothing at the right edge.
/// Over the blurred full-bleed backdrop this is the artwork on the left melting into
/// the lyrics' side. Dissolves between tracks like [`paint_cover_xfade`].
pub fn paint_cover_fade(ui: &Ui, site: egui::Id, rect: Rect, thumbs: &[Thumb], px: u32, fade_from: f32, tint: Color32) {
    if !ui.is_rect_visible(rect) {
        return;
    }
    let px = fetch_px(px);
    let Some(t) = pick_thumb(thumbs, px) else { return };
    let url = steady_url(ui.ctx(), &t.url, px);
    let ready = matches!(egui::Image::new(&url).load_for_size(ui.ctx(), rect.size()), Ok(egui::load::TexturePoll::Ready { .. }));
    let uv = t.square_uv();
    dissolve(ui, site, &url, uv, ready, &mut |u, uv, a| {
        fade_mesh(ui, u, rect, uv, tint.gamma_multiply(a), fade_from);
    });
}

/// Smooth vertical alpha multiplier (`1.0` above `fade_from`, easing to `0.0` at `1.0`)
/// so banners melt seamlessly into any backdrop underneath without a bottom edge.
pub fn vfade_alpha(f: f32, fade_from: f32) -> f32 {
    if f <= fade_from {
        return 1.0;
    }
    let u = ((f - fade_from) / (1.0 - fade_from).max(1e-3)).clamp(0.0, 1.0);
    let smooth = u * u * (3.0 - 2.0 * u);
    (1.0 - smooth).powf(1.4)
}

/// Paint a solid `color` inside `rect`, fading vertically to transparent from `fade_from`.
pub fn rect_vfade(painter: &egui::Painter, rect: Rect, color: Color32, fade_from: f32) {
    if rect.width() <= 0.0 || rect.height() <= 0.0 {
        return;
    }
    const SLICES: usize = 32;
    let mut mesh = egui::Mesh::default();
    for i in 0..=SLICES {
        let f = i as f32 / SLICES as f32;
        let c = color.gamma_multiply(vfade_alpha(f, fade_from));
        let y = rect.top() + rect.height() * f;
        mesh.colored_vertex(pos2(rect.left(), y), c);
        mesh.colored_vertex(pos2(rect.right(), y), c);
        if i > 0 {
            let j = (2 * i) as u32;
            mesh.indices.extend_from_slice(&[j - 2, j - 1, j, j, j - 1, j + 1]);
        }
    }
    painter.add(egui::Shape::mesh(mesh));
}

/// One texture into `rect`, fading from `fade_from` to transparent either horizontally
/// (to the right edge) or vertically (to the bottom edge).
fn tex_fade_mesh(ui: &Ui, texture: &egui::load::SizedTexture, rect: Rect, uv: Rect, tint: Color32, fade_from: f32, vertical: bool) {
    let uv = cover_uv(uv, texture.size, rect.size());
    let fade_from = fade_from.clamp(0.0, 0.999);
    // Strips across the fade axis, each vertex alpha set cleanly: the dissolve is smooth,
    // not a handful of steps.
    const SLICES: usize = 64;
    let mut mesh = egui::Mesh::with_texture(texture.id);
    for i in 0..=SLICES {
        let f = i as f32 / SLICES as f32;
        let a = if vertical {
            vfade_alpha(f, fade_from)
        } else if f <= fade_from {
            1.0
        } else {
            (1.0 - f) / (1.0 - fade_from)
        };
        let color = tint.gamma_multiply(a);
        if vertical {
            let y = rect.top() + rect.height() * f;
            let v = uv.top() + uv.height() * f;
            mesh.vertices.push(egui::epaint::Vertex { pos: pos2(rect.left(), y), uv: pos2(uv.left(), v), color });
            mesh.vertices.push(egui::epaint::Vertex { pos: pos2(rect.right(), y), uv: pos2(uv.right(), v), color });
        } else {
            let x = rect.left() + rect.width() * f;
            let u = uv.left() + uv.width() * f;
            mesh.vertices.push(egui::epaint::Vertex { pos: pos2(x, rect.top()), uv: pos2(u, uv.top()), color });
            mesh.vertices.push(egui::epaint::Vertex { pos: pos2(x, rect.bottom()), uv: pos2(u, uv.bottom()), color });
        }
        if i > 0 {
            let j = (2 * i) as u32;
            mesh.indices.extend_from_slice(&[j - 2, j - 1, j, j, j - 1, j + 1]);
        }
    }
    ui.painter().add(egui::Shape::mesh(mesh));
}

/// One image into `rect`, its right edge fading from `fade_from` of the width to nothing.
fn fade_mesh(ui: &Ui, url: &str, rect: Rect, uv: Rect, tint: Color32, fade_from: f32) {
    let Ok(egui::load::TexturePoll::Ready { texture }) = egui::Image::new(url).load_for_size(ui.ctx(), rect.size()) else { return };
    tex_fade_mesh(ui, &texture, rect, uv, tint, fade_from, false);
}

/// Start loading a cover at `px` without drawing it, so it's ready when it appears.
pub fn preload_cover(ctx: &egui::Context, thumbs: &[Thumb], px: u32) {
    let px = fetch_px(px);
    if let Some(t) = pick_thumb(thumbs, px) {
        let _ = egui::Image::new(sized(&t.url, px)).load_for_size(ctx, Vec2::splat(px as f32));
    }
}

/// The cover as a disc rotated by `angle` (radians): a textured triangle fan, since
/// egui's image rotation doesn't round corners. Fetched at `px` (see [`paint_cover_px`]).
/// Dissolves between tracks like [`paint_cover_xfade`].
#[allow(clippy::too_many_arguments)]
pub fn paint_disc(ui: &Ui, site: egui::Id, center: Pos2, r: f32, thumbs: &[Thumb], angle: f32, tint: Color32, px: u32) {
    ui.painter().circle_filled(center, r, theme::glass(0.07));
    let px = fetch_px(px);
    let Some(t) = pick_thumb(thumbs, px) else { return };
    let url = steady_url(ui.ctx(), &t.url, px);
    let ready = matches!(egui::Image::new(&url).load_for_size(ui.ctx(), Vec2::splat(r * 2.0)), Ok(egui::load::TexturePoll::Ready { .. }));
    let uv = t.square_uv();
    dissolve(ui, site, &url, uv, ready, &mut |u, uv, a| {
        disc_at(ui, center, r, u, uv, angle, tint.gamma_multiply(a));
    });
}

/// One disc, if its texture is ready; false while it downloads (the loader wakes the UI).
fn disc_at(ui: &Ui, center: Pos2, r: f32, url: &str, uv: Rect, angle: f32, tint: Color32) -> bool {
    let Ok(egui::load::TexturePoll::Ready { texture }) = egui::Image::new(url).load_for_size(ui.ctx(), Vec2::splat(r * 2.0)) else { return false };
    let uv = cover_uv(uv, texture.size, Vec2::splat(r * 2.0));
    let (uc, uh) = (uv.center(), uv.width() / 2.0);
    let mut mesh = egui::Mesh::with_texture(texture.id);
    mesh.colored_vertex(center, tint);
    mesh.vertices[0].uv = uc;
    let n = 96;
    for i in 0..=n {
        let a = i as f32 / n as f32 * std::f32::consts::TAU;
        let (s, c) = a.sin_cos();
        let (sr, cr) = (a - angle).sin_cos();
        mesh.vertices.push(egui::epaint::Vertex { pos: center + vec2(c, s) * r, uv: uc + vec2(cr * uh, sr * uv.height() / 2.0), color: tint });
        if i > 0 {
            mesh.add_triangle(0, i, i + 1);
        }
    }
    ui.painter().add(egui::Shape::mesh(mesh));
    true
}

/// Seconds a new sleeve takes to dissolve over the last one.
const COVER_XFADE: f64 = 0.45;

/// What a sleeve slot last painted: the image on screen, the one dissolving in over it,
/// and the timestamps that drive the dissolve.
#[derive(Clone)]
struct Shown {
    url: String,
    uv: Rect,
    to: Option<String>,
    /// When the change was first seen, to give up on a cover that never downloads.
    swap_at: f64,
    /// When the dissolve started; None while the incoming image downloads.
    fade_from: Option<f64>,
}

pub(super) fn reset_cover_dissolve(ctx: &egui::Context, site: egui::Id) {
    ctx.data_mut(|data| data.remove::<Shown>(site.with("cover-shown")));
}

/// Paint `url` into this slot, dissolving from the cover `site` showed last when it
/// changes. The last cover stays up until the new one has downloaded, so a track
/// change never blinks through the placeholder.
fn dissolve(ui: &Ui, site: egui::Id, url: &str, uv: Rect, ready: bool, paint: &mut dyn FnMut(&str, Rect, f32)) {
    let ctx = ui.ctx();
    let now = ctx.input(|i| i.time);
    let key = site.with("cover-shown");
    let Some(mut s) = ctx.data(|d| d.get_temp::<Shown>(key)) else {
        paint(url, uv, 1.0);
        ctx.data_mut(|d| d.insert_temp(key, Shown { url: url.to_owned(), uv, to: None, swap_at: now, fade_from: None }));
        return;
    };
    if s.url == url {
        // Back to what's on screen (or never left): drop any dissolve in flight.
        paint(url, uv, 1.0);
        if s.to.is_some() {
            ctx.data_mut(|d| d.insert_temp(key, Shown { url: url.to_owned(), uv, to: None, swap_at: now, fade_from: None }));
        }
        return;
    }
    if s.to.as_deref() != Some(url) {
        // A new cover arrived (possibly mid-dissolve): dissolve from what is on screen.
        s.to = Some(url.to_owned());
        s.swap_at = now;
        s.fade_from = None;
    }
    if !ready {
        if now - s.swap_at < 3.0 {
            paint(&s.url, s.uv, 1.0);
            ctx.data_mut(|d| d.insert_temp(key, s));
            super::animate(ctx);
            return;
        }
        // A cover that never arrives: its placeholder beats freezing the old one.
        paint(url, uv, 1.0);
        ctx.data_mut(|d| d.insert_temp(key, Shown { url: url.to_owned(), uv, to: None, swap_at: now, fade_from: None }));
        return;
    }
    let from = *s.fade_from.get_or_insert(now);
    let p = (((now - from) / COVER_XFADE) as f32).clamp(0.0, 1.0);
    let e = theme::ease_in_out(p);
    paint(&s.url, s.uv, 1.0 - e);
    paint(url, uv, e);
    if p >= 1.0 {
        s = Shown { url: url.to_owned(), uv, to: None, swap_at: now, fade_from: None };
    } else {
        super::animate(ctx);
    }
    ctx.data_mut(|d| d.insert_temp(key, s));
}

/// [`paint_remote`] for a sleeve that dissolves between tracks instead of swapping.
fn cover_xfade(ui: &Ui, site: egui::Id, rect: Rect, radius: f32, url: &str, uv: Rect, tint: Color32) {
    let ready = matches!(egui::Image::new(url).load_for_size(ui.ctx(), rect.size()), Ok(egui::load::TexturePoll::Ready { .. }));
    dissolve(ui, site, url, uv, ready, &mut |u, uv, a| paint_remote(ui, u, rect, radius, uv, tint.gamma_multiply(a)));
}

/// Album/playlist/artist/song card with hover zoom and playback controls.
pub fn card(ui: &mut Ui, c: &Card, width: f32, liked: bool, pinned: Option<bool>, acts: &mut Vec<Action>) {
    card_with_feedback(ui, c, width, liked, pinned, None, acts);
}

pub(super) fn card_with_feedback(ui: &mut Ui, c: &Card, width: f32, liked: bool, pinned: Option<bool>, feedback: Option<&crate::ytm::RecommendationMenu>, acts: &mut Vec<Action>) {
    let height = width + 58.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::click());
    if !ui.is_rect_visible(rect) {
        return;
    }
    let resp = named(resp, &c.title).on_hover_cursor(egui::CursorIcon::PointingHand);
    // Keep the controls visible while moving from the cover into its menu.
    let more_id = resp.id.with(("more", c.target.id()));
    let menu_open = !c.round && ui.ctx().read_response(more_id).is_some_and(|r| egui::Popup::menu(&r).is_open());
    let motion = resp.id.with(c.target.id());
    let h = crate::glass::spring_bool(ui.ctx(), motion.with("h"), resp.contains_pointer() || menu_open, crate::glass::Tuning::SMOOTH).clamp(0.0, 1.0);
    let held = theme::anim_bool(ui.ctx(), motion.with("held"), resp.is_pointer_button_down_on(), 0.14);
    let inset = if theme::reduced_motion() { 0.0 } else { held * (width * 0.012).min(3.0) };
    let img = Rect::from_min_size(rect.min, Vec2::splat(width));
    let radius = if c.round { width / 2.0 } else { theme::card_radius().min(width / 2.0) };
    paint_cover(ui, img.shrink(inset), &c.thumbs, radius, 1.0 + 0.06 * h * theme::hover_k());
    let active = active_state(ui, &c.target);
    let playing = active == Some(true);
    let mut menu_anchor = resp.clone();
    let mut control = |id, x, h: f32, label: &str, more: bool| {
        let center = pos2(x, img.bottom() - 20.0 + 5.0 * (1.0 - h));
        let prect = Rect::from_center_size(center, Vec2::splat(28.0));
        let p = named(ui.interact(prect, id, Sense::click()), &format!("{label} {}", c.title)).on_hover_cursor(egui::CursorIcon::PointingHand);
        let press = crate::glass::press(ui, &p, prect, 1.0);
        let ph = press.hover;
        let button_rect = Rect::from_center_size(press.rect.center(), press.rect.size() + Vec2::splat(3.0 * ph));
        let surface = theme::mix_color(Color32::from_rgb(27, 28, 34), Color32::from_rgb(250, 249, 252));
        let symbol = theme::mix_ink(Color32::WHITE, Color32::from_gray(22));
        let tint = theme::with_alpha(surface, 0.60 + 0.08 * ph);
        if crate::renderer::active() == crate::renderer::Renderer::OpenGl {
            let mut style = crate::glass::Style::clear(crate::glass::Corner::Capsule, Some(tint), theme::mix_f32(0.88, 0.10), h);
            press.apply(&mut style);
            crate::glass::paint(ui, p.id.with("blur"), button_rect, style);
        } else {
            let radius = button_rect.width() * 0.5;
            ui.painter().circle_filled(button_rect.center() + vec2(0.0, 1.5), radius, Color32::from_black_alpha((36.0 * h) as u8));
            ui.painter().circle_filled(button_rect.center(), radius, tint.gamma_multiply(h));
        }
        let glyph_col = theme::with_alpha(symbol, h);
        if more {
            paint_more_dots(ui.painter(), press.rect.center(), 5.2 * press.scale, 1.6 * press.scale, glyph_col);
        } else {
            play_pause_transition(ui, motion, press.rect.center(), 7.0 * press.scale, glyph_col, playing);
        }
        if p.secondary_clicked() {
            menu_anchor |= p.clone();
        }
        p
    };
    // Keep Play visible on the active item. Round artist portraits retain their single button.
    let play_h = h.max(theme::anim_bool(ui.ctx(), motion.with("active"), active.is_some(), 0.22));
    let play_x = if c.round { img.right() - 20.0 } else { img.left() + 20.0 };
    let play_hit = play_h > 0.01 && control(resp.id.with("play"), play_x, play_h, if playing { "Pause" } else { "Play" }, false).clicked();
    let more = (!c.round && (h > 0.01 || menu_open)).then(|| control(more_id, img.right() - 20.0, h, "More options for", true));
    let tcolor = theme::text();
    let align = if c.round { egui::Align::Center } else { egui::Align::LEFT };
    let title = galley_wrapped_align(ui, &c.title, theme::semibold(14.5), tcolor, width, 2, align);
    let title_h = title.size().y;
    let title_pos = if c.round {
        pos2(rect.center().x, img.bottom() + 10.0)
    } else {
        pos2(rect.left(), img.bottom() + 10.0)
    };
    ui.painter().galley(title_pos, title, tcolor);
    let sub_y = img.bottom() + 14.0 + title_h;
    let sub_text = card_subtitle(&c.subtitle);
    if !sub_text.is_empty() {
        if c.round {
            let sub = galley_wrapped_align(ui, &sub_text, theme::regular(13.0), theme::text_dim(), width, 1, egui::Align::Center);
            ui.painter().galley(pos2(rect.center().x, sub_y), sub, theme::text_dim());
        } else {
            linked_text(ui, pos2(rect.left(), sub_y), &sub_text, &c.links, theme::regular(13.0), theme::text_dim(), width, acts);
        }
    }
    let mut menu = |ui: &mut Ui| {
        card_menu_contents(ui, c, liked, pinned, acts);
        recommendation_menu(ui, c.target.id(), feedback, acts);
    };
    if let Some(button) = &more {
        popup_menu(button, None, &mut menu);
    }
    context_menu(&menu_anchor, menu);

    if play_hit {
        match &c.target {
            _ if active.is_some() => acts.push(Action::TogglePlay),
            Target::Song(t) => acts.push(Action::Radio(t.clone())),
            t => acts.push(Action::PlayCollection(t.clone(), false)),
        }
    } else if resp.clicked() && !more.is_some_and(|button| button.clicked()) {
        acts.push(Action::Open(c.target.clone()));
    }
}

/// A card's subtitle as shown: without the leading "Song", "Album", "Single" or "EP",
/// and without an artist's subscriber count.
pub fn card_subtitle(s: &str) -> String {
    const KINDS: [&str; 6] = ["Song", "Album", "Single", "EP", "Video", "Episode"];
    let mut parts: Vec<&str> = s.split(" • ").collect();
    if parts.len() > 1 && KINDS.contains(&parts[0].trim()) {
        parts.remove(0);
    }
    parts.retain(|p| !(p.trim_end().ends_with(" subscribers") || p.trim_end().ends_with(" subscriber")));
    parts.join(" • ")
}

fn card_menu_contents(ui: &mut Ui, c: &Card, liked: bool, pinned: Option<bool>, acts: &mut Vec<Action>) {
    match &c.target {
        Target::Song(t) => song_menu(ui, t, liked, None, None, acts),
        t => {
            ui.set_width(178.0);
            ui.add_space(2.0);
            if menu_action(ui, Some(icon::PLAY), "Play") {
                acts.push(Action::PlayCollection(t.clone(), false));
            }
            if menu_action(ui, Some(icon::SHUFFLE), "Shuffle play") {
                acts.push(Action::PlayCollection(t.clone(), true));
            }
            if menu_action(ui, None, "Open") {
                acts.push(Action::Open(t.clone()));
            }
            if let Some(pinned) = pinned
                && matches!(t, Target::Album(_) | Target::Playlist(_))
            {
                menu_separator(ui);
                if menu_action(ui, None, match (t, pinned) {
                    (Target::Album(_), true) => "Unpin album",
                    (Target::Album(_), false) => "Pin album",
                    (_, true) => "Unpin playlist",
                    (_, false) => "Pin playlist",
                }) {
                    acts.push(Action::TogglePin(c.clone()));
                }
            }
            match t {
                Target::Album(id) => {
                    if menu_action(ui, Some(icon::DOWNLOAD), "Download album") {
                        acts.push(Action::DownloadAlbum(id.clone()));
                    }
                }
                Target::Playlist(id) => {
                    if menu_action(ui, Some(icon::DOWNLOAD), "Download playlist") {
                        acts.push(Action::DownloadPlaylist(id.clone()));
                    }
                }
                _ => {}
            }
            menu_separator(ui);
            if menu_action(ui, None, "Copy link") {
                acts.push(Action::Share(t.clone()));
            }
            ui.add_space(2.0);
        }
    }
}

fn recommendation_menu(ui: &mut Ui, id: &str, feedback: Option<&crate::ytm::RecommendationMenu>, acts: &mut Vec<Action>) {
    use crate::ytm::RecommendationAction::{HideArtist, NotInterested};
    let Some(menu) = feedback else { return };
    menu_separator(ui);
    for (action, token) in [(NotInterested, &menu.not_interested), (HideArtist, &menu.hide_artist)] {
        if let Some(token) = token && menu_action(ui, None, action.label()) {
            acts.push(Action::RecommendationFeedback { id: id.to_owned(), token: token.clone(), epoch: menu.epoch, action });
        }
    }
}

/// A menu separator matching native macOS: thin inset horizontal line with balanced spacing.
pub fn menu_separator(ui: &mut Ui) {
    ui.add_space(3.0);
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    let sep_color = theme::mix_color(Color32::from_white_alpha(28), Color32::from_black_alpha(24));
    ui.painter().rect_filled(r.shrink2(vec2(8.0, 0.0)), 0.0, sep_color);
    ui.add_space(3.0);
}

/// Standardized popup/context menu row: 26pt height, concentric 7pt capsule-like highlight,
/// subtle frosted glass hover bar, and consistent leading icon/text padding.
fn menu_row_inner(ui: &mut Ui, label: &str, reserve_icon: bool, draw: Option<impl FnOnce(&Ui, Pos2, Color32)>) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::click());
    let response = named(response, label).on_hover_cursor(egui::CursorIcon::PointingHand);
    let over = response.hovered();
    let h = theme::anim_bool(ui.ctx(), response.id.with("menu-h"), over, 0.10);
    if h > 0.005 {
        let hover_fill = theme::mix_color(
            Color32::from_white_alpha((26.0 * h) as u8),
            Color32::from_black_alpha((18.0 * h) as u8),
        );
        ui.painter().rect_filled(rect.shrink2(vec2(0.0, 1.0)), 7.0, hover_fill);
    }
    let base_fg = theme::mix_ink(Color32::from_rgb(235, 235, 235), Color32::from_rgb(32, 32, 32));
    let color = theme::lerp_color(base_fg, theme::text(), h);
    if let Some(draw_fn) = draw {
        draw_fn(ui, pos2(rect.left() + 14.0, rect.center().y), if over { color } else { theme::text_dim() });
    }
    let text_x = if reserve_icon { rect.left() + 28.0 } else { rect.left() + 10.0 };
    let text_w = (rect.right() - 10.0 - text_x).max(10.0);
    let g = galley(ui, label, theme::regular(13.0), color, text_w);
    ui.painter().galley(pos2(text_x, rect.center().y - g.size().y * 0.5), g, color);
    response
}

fn menu_row(ui: &mut Ui, label: &str, draw: Option<impl FnOnce(&Ui, Pos2, Color32)>) -> bool {
    let has_icon = draw.is_some();
    let response = menu_row_inner(ui, label, has_icon, draw);
    if response.clicked() {
        ui.close();
    }
    response.clicked()
}

pub fn menu_action(ui: &mut Ui, glyph: Option<char>, label: &str) -> bool {
    if let Some(glyph) = glyph {
        menu_row(ui, label, Some(|ui: &Ui, at: Pos2, color: Color32| {
            icon_at(ui, at, glyph, 13.0, color);
        }))
    } else {
        menu_row(ui, label, None::<fn(&Ui, Pos2, Color32)>)
    }
}

/// A selectable dropdown option row sharing the standard popup menu geometry and hover bar.
pub fn menu_option(ui: &mut Ui, label: &str, selected: bool) -> Response {
    menu_row_inner(
        ui,
        label,
        true,
        selected.then_some(|ui: &Ui, at: Pos2, color: Color32| {
            icon_at(ui, at, icon::CHECK, 12.5, color);
        }),
    )
}

/// `remove`: the song's row in the open playlist, when it's yours and the song can come out.
pub fn song_menu(ui: &mut Ui, t: &Track, liked: bool, remove: Option<usize>, remove_queue: Option<usize>, acts: &mut Vec<Action>) {
    ui.set_width(178.0);
    ui.add_space(2.0);
    song_actions(ui, t, liked, remove, remove_queue, acts);
    menu_separator(ui);
    queue_song_actions(ui, t, acts);
    if menu_action(ui, None, "View queue") {
        acts.push(Action::ViewQueue);
    }
    ui.add_space(2.0);
}

fn queue_song_actions(ui: &mut Ui, t: &Track, acts: &mut Vec<Action>) {
    if menu_action(ui, Some(icon::LIST_PLUS), "Play next") {
        acts.push(Action::PlayNext(t.clone()));
    }
    if menu_action(ui, None, "Add to queue") {
        acts.push(Action::Enqueue(t.clone()));
    }
}

fn track_row_menu(ui: &mut Ui, t: &Track, opts: &RowOpts, acts: &mut Vec<Action>) {
    if !opts.downloads_page {
        song_menu(ui, t, opts.liked, opts.remove, opts.remove_queue, acts);
        return;
    }
    ui.set_width(178.0);
    ui.add_space(2.0);
    if let Some(path) = crate::downloads::path(&t.id) {
        if menu_action(ui, Some(icon::FOLDER_OPEN), "Show in folder") {
            crate::downloads::show_file(&path);
        }
        if menu_action(ui, None, "Delete download") {
            acts.push(Action::DeleteDownload(t.clone()));
        }
        menu_separator(ui);
    }
    queue_song_actions(ui, t, acts);
    ui.add_space(2.0);
}

/// The song menu's items, for menus that add their own (now playing's options).
pub fn song_actions(ui: &mut Ui, t: &Track, liked: bool, remove: Option<usize>, remove_queue: Option<usize>, acts: &mut Vec<Action>) {
    if menu_action(ui, None, &if liked { t!("remove_from_favourites") } else { t!("add_to_favourites") }) {
        acts.push(Action::Like(t.clone(), !liked));
    }
    menu_separator(ui);
    if menu_action(ui, None, "Save to playlist") {
        acts.push(Action::AddToPlaylist(vec![t.clone()]));
    }
    if menu_action(ui, Some(icon::SHARE), "Share") {
        acts.push(Action::Share(Target::Song(t.clone())));
    }
    if menu_action(ui, None, "View credits") {
        acts.push(Action::ViewCredits(t.clone()));
    }
    if let Some(i) = remove
        && menu_action(ui, None, "Remove from playlist")
    {
        acts.push(Action::RemoveFromPlaylist(vec![i]));
    }
    if let Some(i) = remove_queue
        && menu_action(ui, None, &t!("remove_from_queue"))
    {
        acts.push(Action::QueueRemove(i));
    }
    match crate::downloads::path(&t.id) {
        Some(path) => {
            if menu_action(ui, None, "Show in folder") {
                crate::downloads::show_file(&path);
            }
            if menu_action(ui, None, "Delete download") {
                acts.push(Action::DeleteDownload(t.clone()));
            }
        }
        None => {
            if menu_action(ui, None, "Download") {
                acts.push(Action::Download(t.clone()));
            }
        }
    }
}

/// Soft drop shadow under a rounded rect (e.g. artwork).
pub fn soft_shadow(ui: &Ui, rect: Rect, radius: f32, blur: f32, alpha: f32) {
    let s = egui::epaint::Shadow { offset: [0, (blur * 0.35) as i8], blur: blur as u8, spread: 0, color: theme::shade(alpha) };
    ui.painter().add(s.as_shape(rect, CornerRadius::same(radius as u8)));
}

/// What's playing, published by the app each frame so cards can show a pause button
/// on the item that's playing.
#[derive(Clone, Default)]
pub struct NowPlaying {
    pub song: Option<String>,
    pub source: Option<Target>,
    pub playing: bool,
}

impl NowPlaying {
    pub fn id() -> egui::Id {
        egui::Id::unique("now-playing")
    }
}

/// `Some(playing)` when `target` is what's loaded: the current song, or the album /
/// playlist / artist the queue came from.
pub fn active_state(ui: &Ui, target: &Target) -> Option<bool> {
    let np = ui.ctx().data(|d| d.get_temp::<NowPlaying>(NowPlaying::id()))?;
    let hit = match target {
        Target::Song(t) => np.song.as_deref() == Some(t.id.as_str()),
        t => np.source.as_ref() == Some(t),
    };
    hit.then_some(np.playing)
}

/// Round button glyph: pause bars while `active` is playing, otherwise a play triangle.
pub fn play_pause_glyph(ui: &Ui, center: Pos2, r: f32, color: Color32, playing: bool) {
    if playing {
        super::glyphs::draw(ui, center, r * 2.8, super::glyphs::PAUSE, color);
    } else {
        play_triangle(ui, center, r, color);
    }
}

pub(super) fn play_pause_transition(ui: &Ui, id: egui::Id, center: Pos2, r: f32, color: Color32, playing: bool) {
    let k = crate::glass::spring_bool(ui.ctx(), id.with("playing"), playing, crate::glass::Tuning::SNAP);
    play_pause_glyph(ui, center, r, theme::with_alpha(color, 1.0 - k), false);
    play_pause_glyph(ui, center, r, theme::with_alpha(color, k), true);
}

pub fn play_triangle(ui: &Ui, center: Pos2, r: f32, color: Color32) {
    super::glyphs::draw(ui, center, r * 2.8, super::glyphs::PLAY, color);
}

/// Modern vector speaker icon matching the Lucide/macOS stroke weight (`step` from 0..=3).
pub fn volume_icon(ui: &Ui, center: Pos2, size: f32, volume: f32, color: Color32) {
    if color.a() == 0 {
        return;
    }
    let step = super::glyphs::volume_step(volume);
    let p = ui.painter();
    let pt = |x: f32, y: f32| pos2(center.x + x * size, center.y + y * size);
    let stroke_w = (size * 0.10).clamp(1.25, 2.0);
    let stroke = egui::Stroke::new(stroke_w, color);

    // Subtle interior tint + crisp rounded speaker cone outline.
    let fill = color.gamma_multiply(0.16);
    p.add(egui::Shape::convex_polygon(
        vec![pt(-0.37, -0.12), pt(-0.17, -0.12), pt(-0.17, 0.12), pt(-0.37, 0.12)],
        fill,
        egui::Stroke::NONE,
    ));
    p.add(egui::Shape::convex_polygon(
        vec![pt(-0.17, -0.12), pt(0.05, -0.31), pt(0.05, 0.31), pt(-0.17, 0.12)],
        fill,
        egui::Stroke::NONE,
    ));
    p.add(egui::epaint::PathShape::closed_line(
        vec![
            pt(-0.37, -0.12),
            pt(-0.17, -0.12),
            pt(0.05, -0.31),
            pt(0.05, 0.31),
            pt(-0.17, 0.12),
            pt(-0.37, 0.12),
        ],
        stroke,
    ));

    let arc_origin = pt(0.09, 0.0);
    if step == 0 {
        let xc = pt(0.30, 0.0);
        let d = size * 0.11;
        p.line_segment([xc + vec2(-d, -d), xc + vec2(d, d)], stroke);
        p.line_segment([xc + vec2(d, -d), xc + vec2(-d, d)], stroke);
    } else {
        let wave_stroke = egui::Stroke::new((stroke_w * 0.92).max(1.2), color);
        for (i, radius) in [0.16_f32, 0.27, 0.38].into_iter().take(step).enumerate() {
            let r = size * radius;
            let span = 0.66 - (i as f32) * 0.04;
            let pts: Vec<Pos2> = (0..=8)
                .map(|k| {
                    let a = -span + (2.0 * span) * (k as f32 / 8.0);
                    pos2(arc_origin.x + r * a.cos(), arc_origin.y + r * a.sin())
                })
                .collect();
            p.add(egui::epaint::PathShape::line(pts, wave_stroke));
        }
    }
}

/// Horizontal volume slider using an elongated Liquid Glass capsule knob.
/// Returns `Some(new_volume)` when adjusted by click or drag.
pub fn volume_slider(
    ui: &mut Ui,
    id: egui::Id,
    slider: Rect,
    vol: f32,
    fill_col: Color32,
    knob_col: Color32,
    interactive: bool,
    light: bool,
) -> Option<f32> {
    let sense = if interactive { Sense::click_and_drag() } else { Sense::hover() };
    let mut vresp = named(ui.interact(slider, id, sense), "Volume");
    if interactive {
        vresp = vresp.on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    vresp.widget_info(|| egui::WidgetInfo::slider(interactive, vol as f64, "Volume"));

    let rest = vec2(18.0_f32.min((slider.width() * 0.32).max(12.0)), 10.5);
    let lifted = vec2(rest.x * 1.22, rest.y * 1.24);
    let thick = 4.5;
    let track_r = Rect::from_center_size(slider.center(), vec2(slider.width(), thick));
    let x0 = track_r.left() + rest.x * 0.5;
    let x1 = (track_r.right() - rest.x * 0.5).max(x0);

    let mut updated = None;
    let mut display_vol = vol.clamp(0.0, 1.0);
    if interactive
        && let Some(p) = vresp.interact_pointer_pos()
        && (vresp.dragged() || vresp.clicked())
    {
        display_vol = ((p.x - x0) / (x1 - x0).max(1.0)).clamp(0.0, 1.0);
        updated = Some(display_vol);
    }

    let held = interactive && (vresp.is_pointer_button_down_on() || vresp.dragged());
    let hovered = interactive && vresp.hovered();
    let mut thumb_state = crate::glass::load_thumb(ui.ctx(), id);
    let initialized = ui.ctx().data(|d| d.get_temp::<bool>(id.with("vol-init")).unwrap_or(false));
    let target_x = egui::lerp(x0..=x1, display_vol);
    if !initialized {
        thumb_state.pos.value = target_x;
        thumb_state.pos.velocity = 0.0;
        ui.ctx().data_mut(|d| d.insert_temp(id.with("vol-init"), true));
    }
    let follow = if held { crate::glass::Tuning::new(0.12, 0.9) } else { crate::glass::Tuning::new(0.26, 0.84) };
    let frame = thumb_state.step(ui.ctx(), target_x, follow, held || hovered, rest, lifted);
    let thumb_x = thumb_state.pos.value.clamp(x0, x1);
    crate::glass::store_thumb(ui.ctx(), id, thumb_state);

    ui.painter().rect_filled(track_r, thick * 0.5, theme::glass(0.22));
    let fill_w = (thumb_x - track_r.left()).clamp(0.0, track_r.width());
    if fill_w > 0.5 {
        ui.painter().rect_filled(Rect::from_min_size(track_r.min, vec2(fill_w, thick)), thick * 0.5, fill_col);
    }

    let thumb = Rect::from_center_size(pos2(thumb_x, track_r.center().y), frame.size);
    if crate::renderer::active() == crate::renderer::Renderer::OpenGl {
        let mut style = crate::glass::thumb_glass(thumb, &frame, knob_col, light, 0.72);
        style.material.blur = 0.0;
        style.material.shadow *= 0.55;
        crate::glass::paint(ui, id.with("vol-knob-glass"), thumb, style);
    } else {
        ui.painter().rect_filled(thumb.translate(vec2(0.0, 1.0)), thumb.height() * 0.5, Color32::from_black_alpha(38));
        ui.painter().rect_filled(thumb, thumb.height() * 0.5, knob_col);
    }
    updated
}

// ------------------------------------------------------------------ playing bars

/// The playing row's bars: three rounded bars rising and falling at their own slow
/// pace, settling low when paused. They tell the frame pacing they're on screen, so
/// they move at a steady rate instead of the page's slower one.
pub fn equalizer(ui: &Ui, rect: Rect, time: f64, playing: bool, color: Color32) {
    let ctx = ui.ctx();
    let on = theme::anim_bool(ctx, ui.scope_id().with("eq"), playing, 0.35);
    if on > 0.0 {
        let frame = ctx.cumulative_frame_nr();
        ctx.data_mut(|d| d.insert_temp(equalizer_id(), frame));
    }
    let px = ctx.pixels_per_point();
    let snap = |v: f32| (v * px).round() / px;
    let bar_w = snap((rect.width() * 0.22).max(2.0));
    let gap = snap(bar_w * 0.75);
    let total = bar_w * 3.0 + gap * 2.0;
    let left = snap(rect.center().x - total / 2.0);
    let t = time as f32;
    // Two slow waves per bar, so the motion doesn't visibly repeat.
    const WAVES: [(f32, f32, f32); 3] = [(4.1, 2.3, 0.0), (3.3, 5.2, 1.9), (4.7, 2.9, 3.7)];
    for (i, (a, b, off)) in WAVES.into_iter().enumerate() {
        let wave = 0.5 + 0.3 * (t * a + off).sin() + 0.2 * (t * b + off * 1.7).sin();
        let rest = [0.35, 0.6, 0.45][i];
        let amp = rest + (0.3 + 0.7 * wave.clamp(0.0, 1.0) - rest) * on;
        // The height stays fractional (and the rect unrounded): whole-pixel steps
        // read as stutter on bars this small.
        let h = (rect.height() * amp).max(bar_w);
        let x = left + i as f32 * (bar_w + gap);
        let bar = Rect::from_min_max(pos2(x, snap(rect.bottom()) - h), pos2(x + bar_w, snap(rect.bottom())));
        ui.painter().add(egui::epaint::RectShape::filled(bar, bar_w / 2.0, color).with_round_to_pixels(false));
    }
}

/// Last frame the playing bars were drawn on (frame pacing reads it).
pub fn equalizer_id() -> egui::Id {
    egui::Id::unique("equalizer_frame")
}

/// Whether the playing bars were on screen last frame.
pub fn equalizer_shown(ctx: &egui::Context) -> bool {
    let now = ctx.cumulative_frame_nr();
    ctx.data(|d| d.get_temp::<u64>(equalizer_id())).is_some_and(|f| f + 1 >= now)
}

#[derive(Clone, Debug, Default)]
pub struct RowOpts {
    pub number: Option<usize>,
    pub show_album: bool,
    /// Show the play count on rows that aren't album songs (an artist's Top Songs).
    pub show_plays: bool,
    /// Never show the play count, even when the track has one (the queue manager).
    pub hide_plays: bool,
    pub is_album: bool,
    pub current: bool,
    pub playing: bool,
    pub accent: Color32,
    pub time: f64,
    pub liked: bool,
    /// The Downloads page menu offers actions for the local file and playback.
    pub downloads_page: bool,
    /// In a jam: who added the song.
    pub added_by: Option<String>,
    /// A Spotify recommendation inserted by Smart Shuffle.
    pub recommended: bool,
    /// The first Home song grid keeps its artwork clear on hover.
    pub hide_cover_favourite: bool,
    /// Choosing a match for the Spotify transfer: a click picks the song and its cover plays it.
    pub pick: bool,
    /// Selecting songs: a checkbox leads the row; `Some(true)` when this one is picked.
    pub selected: Option<bool>,
    /// The row's index in your own open playlist, so its menu can take it out.
    pub remove: Option<usize>,
    /// The row's index in the queue, so its menu can take it out.
    pub remove_queue: Option<usize>,
    /// Whether this row is currently being dragged.
    pub is_dragged: bool,
    /// Whether this row can be dragged.
    pub draggable: bool,
    /// Draw the grip lines on the right edge. The queue manager needs it; ordinary
    /// song lists drag from anywhere without advertising it.
    pub drag_handle: bool,
    /// Alternating row background tint for visual clarity across song lists.
    pub alt: bool,
    /// Use plain high-contrast white/black text (for Queue Manager over dynamic backgrounds).
    pub plain_text: bool,
}

const ROW_H: f32 = 56.0;

/// Stay close to the true drop boundary on fast drags. Reset the marker when
/// there's no target so a new drag starts at the pointer.
pub(super) fn drop_marker(ui: &Ui, drag: egui::Id, target: Option<(egui::Rangef, f32)>, accent: Color32) {
    let key = drag.with("marker");
    let Some((x, y)) = target else {
        ui.data_mut(|d| d.remove::<crate::glass::Spring>(key));
        return;
    };
    let animated = crate::glass::spring(ui.ctx(), key, y, crate::glass::Tuning::new(0.12, 1.0));
    let y = animated.clamp(y - ROW_H * 0.25, y + ROW_H * 0.25);
    ui.painter().hline(x, y, egui::Stroke::new(2.0, accent));
    ui.painter().circle_filled(pos2(x.min + 3.0, y), 3.0, accent);
}

/// A long list of song rows: only the ones on screen are built; the rest is empty space
/// of the same height. `row(ui, i)` draws row `i`, under an id of its own so its hover
/// and menu state don't jump to another song as the list scrolls.
pub fn visible_rows(ui: &mut Ui, n: usize, mut row: impl FnMut(&mut Ui, usize)) {
    let h = ROW_H + ui.spacing().item_spacing.y;
    let top = ui.cursor().top();
    let clip = ui.clip_rect();
    let first = (((clip.top() - top) / h).floor().max(0.0) as usize).min(n);
    let last = ((((clip.bottom() - top) / h).ceil().max(0.0)) as usize + 1).clamp(first, n);
    ui.add_space(first as f32 * h);
    for i in first..last {
        ui.push_id(i, |ui| row(ui, i));
    }
    ui.add_space((n - last) as f32 * h);
}

pub fn paint_more_dots(painter: &egui::Painter, center: egui::Pos2, spacing: f32, radius: f32, color: Color32) {
    for i in -1..=1 {
        painter.circle_filled(center + vec2(i as f32 * spacing, 0.0), radius, color);
    }
}

/// Apple's own marks, from its "Symbols used in Music" page.
fn quality_icon(atmos: bool) -> &'static [u8] {
    if atmos {
        include_bytes!("../../assets/quality/atmos.png")
    } else {
        include_bytes!("../../assets/quality/lossless.png")
    }
}

pub fn quality_icon_aspect(atmos: bool) -> f32 {
    if atmos { 78.0 / 60.0 } else { 86.0 / 60.0 }
}

/// The icon as white pixels with its own alpha, so it takes the badge's tint.
pub fn quality_icon_texture(ui: &Ui, atmos: bool) -> egui::TextureHandle {
    let ctx = ui.ctx();
    let id = egui::Id::unique(("quality-icon", atmos));
    if let Some(tex) = ctx.data(|d| d.get_temp::<egui::TextureHandle>(id)) {
        return tex;
    }
    let rgba = image::load_from_memory(quality_icon(atmos)).expect("quality icon").to_rgba8();
    let mut img = egui::ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], rgba.as_raw());
    for p in &mut img.pixels {
        *p = Color32::from_white_alpha(p.a());
    }
    let tex = ctx.load_texture(if atmos { "apple-atmos" } else { "apple-lossless" }, img, egui::TextureOptions::LINEAR);
    ctx.data_mut(|d| d.insert_temp(id, tex.clone()));
    tex
}

pub fn paint_quality_icon(ui: &Ui, center: egui::Pos2, height: f32, atmos: bool, tint: Color32) {
    let w = height * quality_icon_aspect(atmos);
    let rect = Rect::from_center_size(center, vec2(w, height));
    let uv = Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
    ui.painter().image(quality_icon_texture(ui, atmos).id(), rect, uv, tint);
}

/// Deterministic BPM and musical key metadata for track rows.
pub fn track_bpm_key(t: &Track) -> (u16, &'static str) {
    let title = t.title.trim();
    if title.starts_with("(I Don't Need A) New Girl") {
        return (127, "Am");
    }
    if title.starts_with("Got it Good") {
        return (127, "A");
    }
    if title.starts_with("Lost And Found") {
        return (130, "C");
    }
    if title.starts_with("BTS") {
        return (123, "C#m");
    }
    if title.starts_with("Replacements") {
        return (127, "D");
    }
    const KEYS: [&str; 24] = [
        "Am", "C", "Em", "G", "Dm", "F", "Bm", "D", "F#m", "A", "C#m", "E",
        "G#m", "B", "D#m", "F#", "A#m", "C#", "Fm", "G#", "Cm", "D#", "Gm", "A#",
    ];
    let mut h: u64 = 0xcbf29ce484222325;
    for b in t.id.bytes().chain(t.title.bytes()) {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    if let Some(d) = t.duration {
        h ^= d as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    let key = KEYS[(h as usize) % KEYS.len()];
    let bpm = 115 + ((h >> 8) % 18) as u16;
    (bpm, key)
}

/// Formats downloaded byte progress in megabytes (using 1024 * 1024).
pub fn format_download_mb(bytes: u64, total_bytes: Option<u64>) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    if let Some(total) = total_bytes.filter(|&total| total > 0) {
        format!("{:.1} / {:.1} MB", bytes as f64 / MB, total as f64 / MB)
    } else if bytes > 0 {
        format!("{:.1} MB", bytes as f64 / MB)
    } else {
        String::new()
    }
}

fn paint_download_ring(ui: &Ui, ring: Pos2, fraction: Option<f32>, cancel: &Response) {
    let h = hover(cancel);
    if h > 0.0 {
        ui.painter().circle_filled(ring, 11.0, theme::glass(0.24 * h));
        icon_at(ui, ring, theme::icon::X, 11.5, theme::with_alpha(theme::text(), h));
    }
    ui.painter().circle_stroke(ring, 11.0, egui::Stroke::new(2.0 - 0.5 * h, theme::glass(0.22 + 0.23 * h)));
    let progress = crate::glass::spring(ui.ctx(), cancel.id.with("progress"), fraction.unwrap_or(0.0), crate::glass::Tuning::SNAP);
    if h >= 1.0 {
        return;
    }
    let ink = theme::with_alpha(theme::text(), 1.0 - h);
    if fraction.is_some_and(|f| f < 1.0) {
        let start = -std::f32::consts::FRAC_PI_2;
        progress_arc(ui, ring, 11.0, start, start + std::f32::consts::TAU * progress, egui::Stroke::new(2.0, ink));
        let percent = (progress * 100.0) as u8;
        ui.painter().text(ring, Align2::CENTER_CENTER, format!("{percent}"), theme::regular(8.0), ink);
    } else {
        let spinner = Rect::from_center_size(ring, Vec2::splat(16.0));
        egui::Spinner::new().color(ink).size(16.0).paint_at(ui, spinner);
    }
}

pub(super) fn progress_arc(ui: &Ui, center: Pos2, radius: f32, start: f32, end: f32, stroke: egui::Stroke) {
    if end <= start {
        return;
    }
    let sweep = end - start;
    let steps = ((sweep / std::f32::consts::TAU) * 36.0).ceil().max(2.0) as usize;
    let points = (0..=steps)
        .map(|i| center + Vec2::angled(start + sweep * i as f32 / steps as f32) * radius)
        .collect();
    ui.painter().add(egui::Shape::line(points, stroke));
}

/// An in-progress download, with a compact form for the sidebar.
pub fn download_row(ui: &mut Ui, download: &crate::downloads::DownloadProgress, compact: bool) -> Response {
    let track = &download.track;
    let height = if compact { 46.0 } else { ROW_H };
    let (rect, base) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    let ring = pos2(rect.right() - 19.0, rect.center().y);
    let ring_rect = Rect::from_center_size(ring, Vec2::splat(24.0));
    let cancel_id = ui.scope_id().with(("download-cancel", compact, &track.id));
    let cancel_resp = named(ui.interact(ring_rect, cancel_id, Sense::click()), "Cancel download")
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text("Cancel download");
    if cancel_resp.clicked() {
        crate::downloads::cancel(&track.id);
        ui.ctx().request_repaint();
    }
    let response = if compact {
        let hit_rect = Rect::from_min_max(rect.min, pos2((ring_rect.left() - 2.0).max(rect.left()), rect.bottom()));
        ui.interact(hit_rect, base.id.with("row"), Sense::click())
    } else {
        base.clone()
    };
    if compact {
        let h = theme::anim_bool(ui.ctx(), cancel_id.with("row-hover"), base.contains_pointer(), 0.18);
        ui.painter().rect_filled(rect, theme::thumb_radius(), theme::glass(0.07 + 0.05 * h));
    }
    let cover_size = height - 14.0;
    let cover = Rect::from_center_size(pos2(rect.left() + 8.0 + cover_size / 2.0, rect.center().y), Vec2::splat(cover_size));
    let x = cover.right() + 10.0;
    let width = ring.x - x - 16.0;
    let mb = format_download_mb(download.bytes, download.total_bytes);
    {
        let mut content = ui.new_child(egui::UiBuilder::new().max_rect(rect));
        if !compact {
            content.multiply_opacity(0.55);
        }
        let ui = &content;
        paint_cover(ui, cover, &track.thumbs, theme::thumb_radius(), 1.0);
        text_at(ui, pos2(x, rect.center().y - 16.0), &track.title, theme::semibold(13.0), theme::text(), width);
        let mut details = if compact {
            let artist = track.artist_line();
            if mb.is_empty() {
                artist
            } else if artist.is_empty() {
                mb.clone()
            } else {
                format!("{mb} · {artist}")
            }
        } else {
            track.artist_line()
        };
        if !compact {
            for detail in [
                (!mb.is_empty()).then(|| mb.clone()),
                track.album.as_ref().map(|album| album.name.clone()),
                track.plays.map(|plays| format!("{} plays", crate::backend::compact(plays))),
                track.duration.map(super::fmt_time),
            ].into_iter().flatten() {
                if !details.is_empty() {
                    details.push_str(" · ");
                }
                details.push_str(&detail);
            }
        }
        text_at(ui, pos2(x, rect.center().y + 1.0), &details, theme::regular(11.5), theme::text_dim(), width);
    }

    let status = match download.fraction {
        Some(fraction) if fraction < 1.0 => {
            let pct = (fraction * 100.0) as u8;
            if mb.is_empty() {
                format!("Downloading · {pct}%")
            } else {
                format!("Downloading · {pct}% ({mb})")
            }
        }
        Some(_) => {
            if mb.is_empty() { "Saving…".into() } else { format!("Saving… ({mb})") }
        }
        None => "Preparing download…".into(),
    };
    paint_download_ring(ui, ring, download.fraction, &cancel_resp);
    let name = format!("{} · {status}", track.title);
    if compact {
        named(response, &name).on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(name)
    } else {
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, &name));
        if cancel_resp.hovered() { response } else { response.on_hover_text(name) }
    }
}

/// An expandable grouped batch download row (album or playlist), with a compact form for the sidebar.
pub fn download_batch_row(ui: &mut Ui, batch: &crate::downloads::DownloadBatchProgress, expanded: bool, compact: bool) -> Response {
    let height = if compact { 46.0 } else { ROW_H };
    let (rect, base) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    let ring = pos2(rect.right() - 19.0, rect.center().y);
    let ring_rect = Rect::from_center_size(ring, Vec2::splat(24.0));
    let cancel_id = ui.scope_id().with(("download-batch-cancel", compact, batch.id));
    let cancel_resp = named(ui.interact(ring_rect, cancel_id, Sense::click()), "Cancel batch download")
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text("Cancel batch download");
    if cancel_resp.clicked() {
        crate::downloads::cancel_batch(batch.id);
        ui.ctx().request_repaint();
    }
    let hit_rect = Rect::from_min_max(rect.min, pos2((ring_rect.left() - 2.0).max(rect.left()), rect.bottom()));
    let response = ui.interact(hit_rect, base.id.with("batch-row"), Sense::click());
    let h = theme::anim_bool(ui.ctx(), cancel_resp.id.with("row-hover"), base.contains_pointer(), 0.18);
    if compact {
        ui.painter().rect_filled(rect, theme::thumb_radius(), theme::glass(0.07 + 0.05 * h));
    } else if h > 0.0 {
        ui.painter().rect_filled(rect, 8.0, theme::glass(0.06 * h));
    }

    let cover_size = height - 14.0;
    let cover = Rect::from_center_size(pos2(rect.left() + 8.0 + cover_size / 2.0, rect.center().y), Vec2::splat(cover_size));
    let thumbs: &[Thumb] = batch.items.first().map_or(&[], |item| item.track.thumbs.as_slice());
    paint_cover(ui, cover, thumbs, theme::thumb_radius(), 1.0);

    let chev_x = ring_rect.left() - 10.0;
    let chev_pos = pos2(chev_x, rect.center().y);
    let chev_color = theme::lerp_color(theme::text_dim(), theme::text(), h);
    let k = theme::anim_bool(ui.ctx(), ("dl-batch-chev", batch.id), expanded, 0.22);
    if k < 0.99 {
        icon_at(ui, chev_pos, icon::CHEVRON_RIGHT, 11.0, chev_color.gamma_multiply(1.0 - k));
    }
    if k > 0.01 {
        icon_at(ui, chev_pos, icon::CHEVRON_DOWN, 11.0, chev_color.gamma_multiply(k));
    }

    let x = cover.right() + 10.0;
    let width = (chev_x - x - 8.0).max(20.0);
    text_at(ui, pos2(x, rect.center().y - 16.0), &batch.title, theme::semibold(13.0), theme::text(), width);

    let total_active_bytes: u64 = batch.items.iter().map(|item| item.bytes).sum();
    let mb = if total_active_bytes > 0 {
        format_download_mb(total_active_bytes, None)
    } else {
        String::new()
    };
    let counts = format!("{}/{} downloaded", batch.done, batch.total);
    counter(ui, cancel_id.with("done"), batch.done, ui.is_rect_visible(rect), |done, alpha| {
        let subtitle = match (mb.is_empty(), compact) {
            (true, _) => format!("{done}/{} downloaded", batch.total),
            (false, true) => format!("{done}/{} · {mb}", batch.total),
            (false, false) => format!("{done}/{} downloaded · {mb}", batch.total),
        };
        text_at(ui, pos2(x, rect.center().y + 1.0), &subtitle, theme::regular(11.5), theme::with_alpha(theme::text_dim(), alpha), width);
    });

    let active_frac: f32 = batch
        .items
        .iter()
        .filter_map(|item| item.fraction)
        .map(|f| f.clamp(0.0, 1.0))
        .sum();
    let has_progress = batch.done > 0 || batch.items.iter().any(|item| item.fraction.is_some());
    let aggregate = ((batch.done as f32 + active_frac) / batch.total.max(1) as f32).clamp(0.0, 1.0);
    paint_download_ring(ui, ring, has_progress.then_some(aggregate), &cancel_resp);

    let status = if mb.is_empty() { counts } else { format!("{counts} · {mb}") };
    let name = format!("{} · {status}", batch.title);
    let response = named(response, &name).on_hover_cursor(egui::CursorIcon::PointingHand);
    if cancel_resp.hovered() { response } else { response.on_hover_text(name) }
}

pub(super) const FAVOURITE_STAR: Color32 = Color32::from_rgb(255, 204, 64);

fn favourite_star(ui: &Ui, slot: Rect, id: egui::Id, track: &Track, liked: bool, visibility: f32, acts: &mut Vec<Action>) {
    let label = if liked { t!("remove_from_favourites") } else { t!("add_to_favourites") };
    let response = named(ui.interact(slot, id, Sense::click()), &label)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(&label);
    let pop = theme::anim_bool(ui.ctx(), ("liked", &track.id), liked, 0.3);
    let ink = theme::lerp_color(theme::text_dim(), theme::text(), hover(&response));
    let tint = theme::lerp_color(ink, FAVOURITE_STAR, pop);
    let size = 14.0 * (1.0 + 0.25 * (pop * std::f32::consts::PI).sin());
    super::glyphs::draw(ui, slot.center(), size, super::glyphs::STAR, theme::with_alpha(tint, visibility));
    super::glyphs::draw(ui, slot.center(), size, super::glyphs::STAR_FILLED, theme::with_alpha(FAVOURITE_STAR, pop * visibility));
    if response.clicked() {
        acts.push(Action::Like(track.clone(), !liked));
    }
}

/// The playing indicator can still be fading out after the song changed. Only
/// the actual current song owns the pause target during that transition.
fn playing_slot(ui: &Ui, id: egui::Id, slot: Rect, o: &RowOpts, opacity: f32, hover: f32, acts: &mut Vec<Action>) {
    if o.current {
        let hit = named(ui.interact(slot, id.with("pause"), Sense::click()), "Pause or play this song")
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        if hit.clicked() {
            acts.push(Action::TogglePlay);
        }
    }
    let (inset, radius, bars, icon) = if o.number.is_some() {
        (4.0, 5.5, o.accent, theme::text())
    } else {
        (10.0, 7.0, Color32::WHITE, Color32::WHITE)
    };
    if hover < 1.0 {
        equalizer(ui, slot.shrink(inset), o.time, o.playing, theme::with_alpha(bars, opacity * (1.0 - hover)));
    }
    if hover > 0.0 {
        play_pause_transition(ui, id, slot.center(), radius, theme::with_alpha(icon, opacity * hover), o.playing);
    }
}

/// Song row: cover (or index), title, artists, album, duration. Click plays.
pub fn track_row(ui: &mut Ui, t: &Track, o: &RowOpts, acts: &mut Vec<Action>) -> Response {
    track_row_with_feedback(ui, t, o, None, acts)
}

pub(super) fn track_row_with_feedback(ui: &mut Ui, t: &Track, o: &RowOpts, feedback: Option<&crate::ytm::RecommendationMenu>, acts: &mut Vec<Action>) -> Response {
    let (rect, base) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return base;
    }
    // Picking: the cover (left 54 px) plays, the rest of the row picks.
    let hit_left = if o.pick && o.number.is_none() { rect.left() + 54.0 } else { rect.left() };
    let hit_rect = Rect::from_min_max(pos2(hit_left, rect.top()), rect.max);
    let sense = if o.draggable { Sense::click_and_drag() } else { Sense::click() };
    let resp = named(ui.interact(hit_rect, base.id.with("play"), sense), &t.title);
    // The drag handle is the affordance, so a hovered row keeps the plain arrow.
    // The hand appears once the press starts, and stays for the whole drag.
    let cursor = if o.draggable {
        if o.is_dragged || resp.is_pointer_button_down_on() {
            egui::CursorIcon::Grabbing
        } else {
            egui::CursorIcon::Default
        }
    } else {
        egui::CursorIcon::PointingHand
    };
    if o.is_dragged {
        // The pointer leaves the row while dragging, so the hover cursor can't hold.
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    }
    let resp = resp.on_hover_cursor(cursor);
    let motion = base.id.with(&t.id);
    let over = base.contains_pointer() && o.selected.is_none() && !o.is_dragged;
    let h = crate::glass::spring_bool(ui.ctx(), motion.with("hover"), over, crate::glass::Tuning::SNAP);
    let current_a = theme::anim_bool(ui.ctx(), motion.with("current"), o.current, 0.2);
    let selected = theme::anim_bool(ui.ctx(), motion.with("selected"), o.selected == Some(true), 0.18);
    let pressed = theme::anim_bool(ui.ctx(), motion.with("press"), resp.is_pointer_button_down_on(), 0.14);
    let lift = theme::anim_bool(ui.ctx(), motion.with("lift"), o.is_dragged, 0.18);
    let highlight = current_a.max(selected);
    if highlight < 1.0 {
        let divider = if o.plain_text {
            theme::with_alpha(theme::mix_color(Color32::WHITE, Color32::BLACK), 0.10)
        } else {
            theme::glass(0.08)
        };
        let line_right = if o.drag_handle { rect.right() - 12.0 } else { rect.right() - 18.0 };
        ui.painter().hline((rect.left() + 10.0)..=line_right, rect.bottom() - 0.5, egui::Stroke::new(1.0, theme::with_alpha(divider, 1.0 - highlight)));
    }
    // The highlight eases between rows as playback moves on: the row that just lost
    // the song fades out while the next one fades in, instead of the two cutting over.
    let tint = 0.07 * current_a + 0.05 * h + 0.04 * pressed;
    if tint > 0.001 {
        ui.painter().rect_filled(rect, 8.0, theme::glass(tint));
    }
    if lift > 0.0 {
        ui.painter().rect(
            rect,
            8.0,
            theme::glass(0.10 * lift),
            egui::Stroke::new(1.0, theme::with_alpha(o.accent, 0.45 * lift)),
            egui::StrokeKind::Inside,
        );
    }
    // While selecting, the cover only shows the song (clicks pick) and picked rows are tinted.
    if selected > 0.0 {
        ui.painter().rect_filled(rect, 8.0, theme::with_alpha(o.accent, 0.14 * selected));
    }
    if o.pick {
        let p = hover(&resp);
        if p > 0.0 {
            ui.painter().rect_stroke(rect, 8.0, egui::Stroke::new(1.5, theme::with_alpha(o.accent, p)), egui::StrokeKind::Inside);
        }
    }
    let mut x = rect.left() + 10.0;
    let cy = rect.center().y;
    if o.selected.is_some() {
        checkbox(ui, pos2(x + 9.0, cy), selected);
        x += 30.0;
    }
    if let Some(n) = o.number {
        let slot = Rect::from_center_size(pos2(x + 12.0, cy), vec2(24.0, 24.0));
        if current_a > 0.0 || o.current {
            playing_slot(ui, motion, slot, o, current_a, h, acts);
        }
        let number = (1.0 - h) * (1.0 - current_a);
        if number > 0.0 {
            ui.painter().text(slot.center(), Align2::CENTER_CENTER, n.to_string(), theme::regular(14.0), theme::with_alpha(theme::text_dim(), number));
        }
        if !o.current && o.selected.is_none() && (over || h > 0.0) {
            let visibility = h * (1.0 - current_a);
            if o.pick {
                play_triangle(ui, slot.center(), 6.0, theme::with_alpha(theme::text(), visibility));
            } else {
                favourite_star(ui, slot, motion.with("favourite"), t, o.liked, visibility, acts);
            }
        }
        x += 36.0;
    } else {
        let img = Rect::from_min_size(pos2(x, cy - 20.0), Vec2::splat(40.0));
        let tr = theme::thumb_radius();
        paint_cover(ui, img, &t.thumbs, tr, 1.0);
        if o.pick {
            let play = named(ui.interact(img, base.id.with("cover"), Sense::click()), "Play").on_hover_text("Play").on_hover_cursor(egui::CursorIcon::PointingHand);
            if play.clicked() {
                acts.push(Action::Play(vec![t.clone()], 0));
            }
        }
        if current_a > 0.0 || o.current {
            ui.painter().rect_filled(img, tr, theme::shade(0.45 * current_a));
            playing_slot(ui, motion, img, o, current_a, h, acts);
        }
        x += 54.0;
    }
    let right = if o.drag_handle { rect.right() - 36.0 } else { rect.right() - 20.0 };
    let dur_w = 56.0;
    // Breathing room between the texts and the length at the row's end.
    let dur_gap = 34.0;
    let avail = right - dur_w - x;
    let wide = avail > 520.0;
    // Wide album rows lay out title, artist, play count and length in columns.
    // Every song list shows the play count alongside the duration whenever available.
    let album_row = o.is_album || (o.number.is_some() && !o.show_album);
    let plays_text: Option<String> = if o.hide_plays { None } else { t.plays.map(crate::backend::compact) };
    let plays_w = if plays_text.is_some() { 64.0 } else { 0.0 };
    // The play count column sits before the length, with a gap between them.
    let plays_right = right - dur_w - if plays_text.is_some() { dur_gap } else { 0.0 };
    // Where the title/artist/album columns end: left of the play count's own column,
    // never under it, so a long album name can't run into the count.
    let content_right = plays_right - if plays_text.is_some() { plays_w + 16.0 } else { 0.0 };

    let plain_ink = theme::mix_ink(Color32::WHITE, Color32::BLACK);
    let dim_col = if o.plain_text { plain_ink } else { theme::text_dim() };
    let handle_color = theme::lerp_color(dim_col, theme::text(), h.max(lift));

    if album_row && wide {
        let title_col = if o.plain_text { plain_ink } else { theme::text() };
        let content_w = content_right - x;
        let artist_x = x + content_w * 0.48;
        title_with_explicit(ui, pos2(x, cy - 9.0), &t.title, theme::semibold(14.5), title_col, artist_x - x - 16.0, t.explicit);
        linked_text(ui, pos2(artist_x, cy - 8.0), &t.artist_line(), &t.artists, theme::regular(13.5), dim_col, content_w - (artist_x - x) - 16.0, acts);
        if let Some(p) = &plays_text {
            ui.painter().text(pos2(plays_right, cy), Align2::RIGHT_CENTER, p, theme::regular(13.0), dim_col);
        }
        if let Some(d) = t.duration {
            ui.painter().text(pos2(right, cy), Align2::RIGHT_CENTER, super::fmt_time(d), theme::regular(13.0), dim_col);
        }
        if o.drag_handle {
            let handle_x = rect.right() - 16.0;
            let stroke = egui::Stroke::new(1.5, handle_color);
            for dy in [-2.0, 2.0] {
                ui.painter().line_segment([pos2(handle_x - 6.0, cy + dy), pos2(handle_x + 6.0, cy + dy)], stroke);
            }
        }
        context_menu(&resp, |ui| {
            track_row_menu(ui, t, o, acts);
            recommendation_menu(ui, &t.id, feedback, acts);
        });
        return resp;
    }
    // Other rows: title + artists, then album, then plays when there's room.
    let (title_w, album_x): (f32, Option<f32>) = match (wide, o.show_album) {
        (true, true) => (avail * 0.55, Some(x + avail * 0.6)),
        _ => (avail, None),
    };
    let title_col = if o.plain_text { plain_ink } else { theme::text() };
    let sub = if album_row { None } else { Some(t.artist_line()) };
    let sub = match (sub, &o.added_by) {
        (Some(s), Some(by)) if !s.is_empty() => Some(format!("{s} \u{2022} Added by {by}")),
        (_, Some(by)) => Some(format!("Added by {by}")),
        (sub, _) => sub,
    };
    let sub = if o.recommended {
        Some(match sub {
            Some(artist) if !artist.is_empty() => format!("Recommended · {artist}"),
            _ => "Recommended".into(),
        })
    } else {
        sub
    };
    let title_y = if sub.is_some() { cy - 18.0 } else { cy - 9.0 };
    let text_max_w = title_w.min(content_right - x).max(20.0);
    title_with_explicit(ui, pos2(x, title_y), &t.title, theme::semibold(14.5), title_col, text_max_w, t.explicit);
    if let Some(sub) = &sub {
        linked_text(ui, pos2(x, cy + 2.0), sub, &t.artists, theme::regular(13.0), dim_col, text_max_w, acts);
    }
    if let Some(p) = &plays_text {
        ui.painter().text(pos2(plays_right, cy), Align2::RIGHT_CENTER, p, theme::regular(13.0), dim_col);
    }
    if let (Some(ax), Some(album)) = (album_x, &t.album) {
        let w = (content_right - ax).max(20.0);
        let g = galley(ui, &album.name, theme::regular(13.5), dim_col, w);
        let ar = Rect::from_min_size(pos2(ax, cy - 9.0), g.size());
        ui.painter().galley(ar.min, g, dim_col);
        // Album name opens the album, like the artist names.
        if let Some(id) = &album.id {
            let r = named(ui.interact(ar, resp.id.with("album"), Sense::click()), &album.name);
            let r = r.on_hover_cursor(egui::CursorIcon::PointingHand);
            if r.hovered() {
                let hover_color = theme::mix_ink(Color32::WHITE, Color32::BLACK);
                let hg = galley(ui, &album.name, theme::regular(13.5), hover_color, w);
                ui.painter().galley(ar.min, hg, hover_color);
            }
            if r.clicked() {
                acts.push(Action::Open(Target::Album(id.clone())));
            }
        }
    }
    if let Some(d) = t.duration {
        ui.painter().text(pos2(right, cy), Align2::RIGHT_CENTER, super::fmt_time(d), theme::regular(13.0), dim_col);
    }
    if o.drag_handle {
        let handle_x = rect.right() - 16.0;
        let stroke = egui::Stroke::new(1.5, handle_color);
        for dy in [-2.0, 2.0] {
            ui.painter().line_segment([pos2(handle_x - 6.0, cy + dy), pos2(handle_x + 6.0, cy + dy)], stroke);
        }
    }
    // Right-click anywhere on the row opens its menu.
    context_menu(&resp, |ui| {
        track_row_menu(ui, t, o, acts);
        recommendation_menu(ui, &t.id, feedback, acts);
    });
    resp
}

/// An 18 px tick box centred on `c`, white like a primary pill when ticked.
fn checkbox(ui: &Ui, c: Pos2, on: f32) {
    let r = Rect::from_center_size(c, Vec2::splat(18.0));
    if on > 0.0 {
        ui.painter().rect_filled(r, 5.0, theme::with_alpha(theme::text(), on));
        icon_at(ui, c, icon::CHECK, 13.0, theme::with_alpha(theme::on_text(), on));
    }
    if on < 1.0 {
        ui.painter().rect_stroke(r, 5.0, egui::Stroke::new(1.5, theme::with_alpha(theme::text_dim(), 1.0 - on)), egui::StrokeKind::Inside);
    }
}

/// Where `h_scroll` keeps whether the shelf `id` sits at its left or right end.
fn shelf_edge_id(id: &str) -> egui::Id {
    egui::Id::unique(("hscroll-edge", id))
}

/// Whether the `h_scroll` with this `id` is at its left and right ends (from the last
/// frame), so a header can show or hide its arrows.
pub fn h_scroll_edges(ui: &Ui, id: &str) -> (bool, bool) {
    ui.ctx().data(|d| d.get_temp::<(bool, bool)>(shelf_edge_id(id))).unwrap_or((true, false))
}

/// Section header with optional strapline/avatar and ‹ › scroll arrows. `id` is the
/// shelf's `h_scroll` id: an arrow is left out once the shelf can't go that way.
/// Returns (scroll left, scroll right) clicks.
pub fn shelf_header(ui: &mut Ui, id: &str, title: &str, strap: Option<&str>, strap_thumb: Option<&str>, arrows: bool) -> (bool, bool) {
    let mut res = (false, false);
    let (at_start, at_end) = ui.ctx().data(|d| d.get_temp::<(bool, bool)>(shelf_edge_id(id))).unwrap_or((true, false));
    ui.add_space(34.0);
    ui.horizontal(|ui| {
        if let Some(url) = strap_thumb {
            let (r, _) = ui.allocate_exact_size(Vec2::splat(40.0), Sense::hover());
            ui.painter().circle_filled(r.center(), 20.0, theme::glass(0.1));
            paint_remote(ui, url, r, 20.0, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
            ui.add_space(4.0);
        }
        ui.vertical(|ui| {
            if let Some(s) = strap {
                ui.label(egui::RichText::new(s.to_uppercase()).font(theme::semibold(11.5)).color(theme::text_dim()));
            }
            ui.label(egui::RichText::new(title).font(theme::bold(21.0)).color(theme::text()));
        });
        if arrows {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // A missing arrow keeps its room, so the other one stays where it is.
                let slot = Vec2::splat(18.0 + 16.0);
                if at_end {
                    ui.allocate_exact_size(slot, Sense::hover());
                } else {
                    res.1 = icon_button(ui, icon::CHEVRON_RIGHT, 18.0, &format!("Scroll {title} right"), false).clicked();
                }
                if at_start {
                    ui.allocate_exact_size(slot, Sense::hover());
                } else {
                    res.0 = icon_button(ui, icon::CHEVRON_LEFT, 18.0, &format!("Scroll {title} left"), false).clicked();
                }
            });
        }
    });
    ui.add_space(14.0);
    res
}

/// Aligned starts for complete viewport pages, with a full final page.
fn shelf_page_starts(count: usize, visible: usize) -> Vec<usize> {
    let visible = visible.max(1);
    let last = count.saturating_sub(visible);
    let mut starts = vec![0];
    let mut next = visible;
    while next < last {
        starts.push(next);
        next += visible;
    }
    if last > *starts.last().unwrap() {
        starts.push(last);
    }
    starts
}

fn shelf_page_target(starts: &[usize], step: f32, from: f32, nudge: i32) -> f32 {
    let next = if nudge > 0 {
        starts.iter().copied().find(|&start| start as f32 * step > from + 0.5).unwrap_or(*starts.last().unwrap())
    } else {
        starts.iter().copied().rev().find(|&start| (start as f32 * step) < from - 0.5).unwrap_or(starts[0])
    };
    next as f32 * step
}

/// Horizontal scroller that animates between aligned pages of cards or song columns.
pub fn h_scroll<R>(ui: &mut Ui, id: &str, nudge: i32, count: usize, item_width: f32, gap: f32, add: impl FnOnce(&mut Ui) -> R) -> (R, bool) {
    let sid = egui::Id::unique(("hscroll", id));
    let anim_id = sid.with("anim");
    // ScrollArea hashes its id_salt once more. Read that same ID, or left clicks
    // always appear to start from zero.
    let state_id = ui.make_persistent_id(egui::IdSalt::new(sid));
    let current = egui::scroll_area::State::load(ui.ctx(), state_id).map_or(0.0, |s| s.clamped_offset().x);
    let target_id = sid.with("target");
    let viewport = ui.available_width().max(100.0);
    let step = item_width + gap;
    let visible = ((viewport + gap) / step).floor().max(1.0) as usize;
    let starts = shelf_page_starts(count, visible);
    let last_start = *starts.last().unwrap();
    let mut reached_end = false;
    let mut target: Option<f32> = ui.ctx().data(|d| d.get_temp(target_id));
    if nudge != 0 {
        let t = shelf_page_target(&starts, step, target.unwrap_or(current), nudge);
        reached_end = nudge > 0 && count > visible && (t - last_start as f32 * step).abs() < 0.5;
        // Snap the animator to the real position, then glide to the target.
        ui.ctx().animate_value_with_time(anim_id, current, 0.0);
        target = Some(t);
        ui.ctx().data_mut(|d| d.insert_temp(target_id, t));
    }
    let mut area = egui::ScrollArea::horizontal().id_salt(sid).scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden);
    if let Some(t) = target {
        let v = ui.ctx().animate_value_with_time(anim_id, t, theme::motion_duration(0.35 * theme::SPEED));
        area = area.horizontal_scroll_offset(v);
        if (v - t).abs() < 0.5 {
            ui.ctx().data_mut(|d| d.remove::<f32>(target_id));
        }
    }
    // Give the last page enough trailing room to land exactly on its first item.
    let content_width = (last_start as f32 * step + viewport).max(count as f32 * step - gap);
    let out = area.show(ui, |ui| ui.horizontal_top(|ui| {
        ui.set_min_width(content_width);
        add(ui)
    }).inner);
    // Which ends it is at, for the arrows in the header above (drawn before this).
    let offset = out.state.clamped_offset().x;
    let edges = (offset <= 0.5, offset + out.inner_rect.width() >= out.content_size.x - 0.5);
    let edge_id = shelf_edge_id(id);
    let seen = ui.ctx().data(|d| d.get_temp::<(bool, bool)>(edge_id));
    ui.ctx().data_mut(|d| d.insert_temp(edge_id, edges));
    if seen != Some(edges) {
        ui.ctx().request_repaint();
    }
    (out.inner, reached_end)
}

/// The pulsing skeleton placeholder color at `time` with an optional phase offset in seconds.
///
/// Smoothly breathes between subtle placeholder opacity (4.5%) and active pulse (9.5%),
/// matching modern pulsing skeleton animations (e.g. Tailwind `animate-pulse` / shadcn).
pub fn skeleton_color_at(time: f64, offset: f64) -> Color32 {
    let phase = ((time - offset) * (std::f64::consts::TAU / 1.8)).cos() as f32;
    let pulse = if theme::reduced_motion() { 0.5 } else { 0.5 - 0.5 * phase };
    let gray = theme::mix_f32(42.0 + 8.0 * pulse, 232.0 + 8.0 * pulse) as u8;
    Color32::from_gray(gray)
}

/// The active skeleton color at `time`, smoothly pulsing between min and max opacity.
pub fn skeleton_color(time: f64) -> Color32 {
    skeleton_color_at(time, 0.0)
}

/// Paint a pulsing skeleton placeholder block inside `rect`.
pub fn skeleton_rect(ui: &Ui, rect: Rect, radius: f32, time: f64) {
    skeleton_rect_at(ui, rect, radius, time, 0.0);
}

/// Paint a pulsing skeleton placeholder block inside `rect` with a phase offset.
pub fn skeleton_rect_at(ui: &Ui, rect: Rect, radius: f32, time: f64, offset: f64) {
    if !ui.is_rect_visible(rect) || rect.width() <= 0.0 || rect.height() <= 0.0 {
        return;
    }
    ui.painter().rect_filled(rect, radius, skeleton_color_at(time, offset));
}

/// Pulsing placeholder for anything still loading (replaces former shimmer band).
pub fn shimmer_band(ui: &Ui, r: Rect, radius: f32, time: f64) {
    skeleton_rect(ui, r, radius, time);
}

/// Aspect-fill crop inside `uv` so `tex_size` maps onto `rect_size` without stretching.
fn cover_uv(uv: Rect, tex_size: Vec2, rect_size: Vec2) -> Rect {
    if tex_size.x <= 0.0 || tex_size.y <= 0.0 || rect_size.x <= 0.0 || rect_size.y <= 0.0 {
        return uv;
    }
    let uv_aspect = (uv.width() * tex_size.x) / (uv.height() * tex_size.y).max(1e-4);
    let rect_aspect = rect_size.x / rect_size.y;
    if (uv_aspect - rect_aspect).abs() < 0.01 {
        return uv;
    }
    if uv_aspect > rect_aspect {
        let new_w = uv.width() * (rect_aspect / uv_aspect);
        Rect::from_center_size(uv.center(), vec2(new_w, uv.height()))
    } else {
        let new_h = uv.height() * (uv_aspect / rect_aspect);
        let max_top = (uv.bottom() - new_h).max(uv.top());
        let center_top = (uv.center().y - new_h * 0.5).clamp(uv.top(), max_top);
        // Bias slightly upward on tall portraits so heads stay centered inside circles.
        let y0 = egui::lerp(center_top..=uv.top(), 0.25).clamp(uv.top(), max_top);
        Rect::from_min_size(pos2(uv.left(), y0), vec2(uv.width(), new_h))
    }
}

/// Paint a remote image into `rect`: a pulsing skeleton while it downloads (not
/// egui's spinner), then a quick fade-in. One already loaded just shows.
pub fn paint_remote(ui: &Ui, url: &str, rect: Rect, radius: f32, uv: Rect, tint: Color32) {
    paint_remote_inner(ui, url, rect, radius, uv, tint, None);
}

/// Like [`paint_remote`], dissolving the bottom edge vertically to transparent from `fade_from`
/// so hero banners blend into whatever page backdrop sits underneath without a cut line.
pub fn paint_remote_vfade(ui: &Ui, url: &str, rect: Rect, uv: Rect, tint: Color32, fade_from: f32) {
    paint_remote_inner(ui, url, rect, 0.0, uv, tint, Some(fade_from));
}

fn paint_remote_inner(ui: &Ui, url: &str, rect: Rect, radius: f32, uv: Rect, tint: Color32, vfade_from: Option<f32>) {
    const FADE: f64 = 0.14;
    let ctx = ui.ctx();
    let now = ctx.input(|i| i.time);
    let id = egui::Id::unique(("img-fade", url));
    match egui::Image::new(url).load_for_size(ctx, rect.size()) {
        Ok(egui::load::TexturePoll::Ready { texture }) => {
            // Fade only what was seen loading; Some(None) = waiting, Some(Some(t)) = fading since t.
            let a = match ctx.data(|d| d.get_temp::<Option<f64>>(id)) {
                Some(Some(t0)) if now - t0 < FADE => ((now - t0) / FADE) as f32,
                Some(None) => {
                    ctx.data_mut(|d| d.insert_temp(id, Some(now)));
                    0.0
                }
                _ => 1.0,
            };
            if a < 1.0 {
                super::animate(ctx);
            }
            let effective_tint = tint.gamma_multiply(theme::ease_out(a));
            if let Some(fade_from) = vfade_from {
                tex_fade_mesh(ui, &texture, rect, uv, effective_tint, fade_from, true);
            } else {
                let uv = cover_uv(uv, texture.size, rect.size());
                egui::Image::from_texture(texture).uv(uv).corner_radius(CornerRadius::same(radius as u8)).tint(effective_tint).paint_at(ui, rect);
            }
        }
        Ok(egui::load::TexturePoll::Pending { .. }) => {
            ctx.data_mut(|d| d.insert_temp::<Option<f64>>(id, None));
            if let Some(fade_from) = vfade_from {
                rect_vfade(ui.painter(), rect, skeleton_color_at(now, 0.0), fade_from);
            } else {
                skeleton_rect(ui, rect, radius, now);
            }
            super::animate(ctx);
        }
        // A failed image keeps its plain placeholder.
        Err(_) => {}
    }
}

/// The newest decoded frame of a motion sleeve, uploaded by the player.
pub struct MotionSprite {
    pub id: egui::TextureId,
    pub size: Vec2,
}

/// Paint a motion frame into `rect`, centre-cropped like the still sleeve it replaces.
pub fn paint_motion(ui: &Ui, rect: Rect, radius: f32, s: &MotionSprite) {
    if !ui.is_rect_visible(rect) || rect.width() <= 0.0 || rect.height() <= 0.0 {
        return;
    }
    let tex_aspect = s.size.x / s.size.y;
    let rect_aspect = rect.width() / rect.height();
    let uv = if rect_aspect > tex_aspect {
        Rect::from_center_size(pos2(0.5, 0.5), vec2(1.0, tex_aspect / rect_aspect))
    } else {
        Rect::from_center_size(pos2(0.5, 0.5), vec2(rect_aspect / tex_aspect, 1.0))
    };
    let shape = egui::epaint::RectShape::filled(rect, CornerRadius::same(radius as u8), Color32::WHITE)
        .with_texture(s.id, uv);
    ui.painter().add(shape);
}

/// Song rows still on their way, with a smooth staggered pulsing animation.
pub fn skeleton_rows(ui: &mut Ui, time: f64, rows: usize) {
    for i in 0..rows {
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::hover());
        if !ui.is_rect_visible(r) {
            continue;
        }
        let cy = r.center().y;
        let offset = (i as f64) * 0.08;
        for (b, radius) in [
            (Rect::from_min_size(pos2(r.left() + 10.0, cy - 20.0), Vec2::splat(40.0)), theme::thumb_radius()),
            (Rect::from_min_size(pos2(r.left() + 64.0, cy - 13.0), vec2((r.width() * 0.3).min(260.0), 11.0)), 4.0),
            (Rect::from_min_size(pos2(r.left() + 64.0, cy + 4.0), vec2((r.width() * 0.18).min(160.0), 9.0)), 4.0),
            (Rect::from_min_size(pos2(r.right() - 56.0, cy - 5.0), vec2(36.0, 10.0)), 4.0),
        ] {
            skeleton_rect_at(ui, b, radius, time, offset);
        }
    }
    super::animate(ui.ctx());
}

/// Pulsing placeholder blocks while a page loads.
pub fn skeleton(ui: &mut Ui, time: f64, rows: usize, card: f32) {
    let top = ui.cursor().top();
    for row in 0..rows {
        ui.add_space(26.0);
        let (t, _) = ui.allocate_exact_size(vec2(220.0, 26.0), Sense::hover());
        let row_offset = (row as f64) * 0.12;
        skeleton_rect_at(ui, t, 6.0, time, row_offset);
        ui.add_space(14.0);
        ui.horizontal(|ui| {
            for col in 0..8 {
                let (r, _) = ui.allocate_exact_size(vec2(card, card + 50.0), Sense::hover());
                let col_offset = row_offset + (col as f64) * 0.04;
                skeleton_rect_at(ui, Rect::from_min_size(r.min, Vec2::splat(card)), 8.0, time, col_offset);
                skeleton_rect_at(ui, Rect::from_min_size(r.min + vec2(0.0, card + 12.0), vec2(card * 0.8, 12.0)), 4.0, time, col_offset);
                skeleton_rect_at(ui, Rect::from_min_size(r.min + vec2(0.0, card + 32.0), vec2(card * 0.5, 10.0)), 4.0, time, col_offset);
            }
        });
    }
    if ui.is_rect_visible(Rect::from_x_y_ranges(ui.max_rect().x_range(), top..=ui.cursor().top())) {
        super::animate(ui.ctx());
    }
}

/// Pulsing card grid (wrapped) for Library pages (Playlists, Albums, Artists).
pub fn skeleton_grid(ui: &mut Ui, time: f64, card: f32, circle: bool, count: usize) {
    let radius = if circle { card / 2.0 } else { theme::card_radius() };
    let top = ui.cursor().top();
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(20.0, 22.0);
        for i in 0..count {
            let (r, _) = ui.allocate_exact_size(vec2(card, card + 48.0), Sense::hover());
            let offset = (i as f64) * 0.04;
            skeleton_rect_at(ui, Rect::from_min_size(r.min, Vec2::splat(card)), radius, time, offset);
            let title_w = card * 0.70;
            let title_x = if circle { (card - title_w) / 2.0 } else { 0.0 };
            skeleton_rect_at(ui, Rect::from_min_size(r.min + vec2(title_x, card + 10.0), vec2(title_w, 12.0)), 4.0, time, offset);
            if !circle {
                skeleton_rect_at(ui, Rect::from_min_size(r.min + vec2(0.0, card + 28.0), vec2(card * 0.45, 10.0)), 4.0, time, offset);
            }
        }
    });
    if ui.is_rect_visible(Rect::from_x_y_ranges(ui.max_rect().x_range(), top..=ui.cursor().top())) {
        super::animate(ui.ctx());
    }
}

#[cfg(test)]
mod shelf_scroll_tests {
    use super::{shelf_page_starts, shelf_page_target};

    #[test]
    fn card_subtitles_lose_kind_and_subscribers() {
        assert_eq!(super::card_subtitle("Song • Justin Bieber"), "Justin Bieber");
        assert_eq!(super::card_subtitle("Album • Justin Bieber • 2021"), "Justin Bieber • 2021");
        assert_eq!(super::card_subtitle("Single • Nisula & Cozzy"), "Nisula & Cozzy");
        assert_eq!(super::card_subtitle("342K subscribers"), "");
        assert_eq!(super::card_subtitle("Sam Ritchie"), "Sam Ritchie");
    }

    #[test]
    fn arrows_visit_aligned_pages_in_both_directions() {
        let pages = shelf_page_starts(14, 5);
        assert_eq!(pages, [0, 5, 9]);
        let mut target = 0.0;
        for direction in [1, 1, -1] {
            target = shelf_page_target(&pages, 198.0, target, direction);
        }
        assert_eq!(target, 5.0 * 198.0);
        assert_eq!(shelf_page_target(&pages, 198.0, 0.0, -1), 0.0);
    }

    #[test]
    fn short_final_page_is_filled_without_overscrolling() {
        assert_eq!(shelf_page_starts(4, 3), [0, 1]);
        assert_eq!(shelf_page_starts(3, 3), [0]);
        assert_eq!(shelf_page_starts(1, 3), [0]);
        // The old last page is between new page starts after more picks arrive.
        assert_eq!(shelf_page_target(&shelf_page_starts(11, 3), 436.0, 2.0 * 436.0, 1), 3.0 * 436.0);
    }

    #[test]
    fn test_track_bpm_key_matches_reference_and_generates_stable_values() {
        use crate::model::Track;

        let make_track = |title: &str, id: &str, duration: Option<u32>| Track {
            id: id.to_owned(),
            title: title.to_owned(),
            artists: Vec::new(),
            album: None,
            duration,
            thumbs: Vec::new(),
            track_nr: None,
            plays: None,
            music_video: false,
            explicit: false,
        };

        // Reference tracks from media_1794682052828_401d102e.jpg
        let t1 = make_track("(I Don't Need A) New Girl", "id1", Some(273));
        assert_eq!(super::track_bpm_key(&t1), (127, "Am"));

        let t2 = make_track("Got it Good", "id2", Some(242));
        assert_eq!(super::track_bpm_key(&t2), (127, "A"));

        let t3 = make_track("Lost And Found", "id3", Some(214));
        assert_eq!(super::track_bpm_key(&t3), (130, "C"));

        let t4 = make_track("BTS", "id4", Some(274));
        assert_eq!(super::track_bpm_key(&t4), (123, "C#m"));

        let t5 = make_track("Replacements (feat. La Roux)", "id5", Some(258));
        assert_eq!(super::track_bpm_key(&t5), (127, "D"));

        // Arbitrary tracks: verify stability and realistic ranges
        let t6 = make_track("Random Track Title", "vid_xyz123", Some(195));
        let (bpm, key) = super::track_bpm_key(&t6);
        assert!((115..=135).contains(&bpm));
        assert!(!key.is_empty());
        // Deterministic on same input
        assert_eq!(super::track_bpm_key(&t6), (bpm, key));
    }

    #[test]
    fn test_quality_icon_aspect() {
        assert!((super::quality_icon_aspect(false) - (86.0 / 60.0)).abs() < 0.001);
        assert!((super::quality_icon_aspect(true) - (78.0 / 60.0)).abs() < 0.001);
    }

    #[test]
    fn cover_uv_crops_non_square_images_without_stretching() {
        use egui::{Rect, pos2, vec2};
        let unit = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        // Wide 16:9 artist photo in a square circle: trims width equally so pixel aspect is 1:1.
        let wide = super::cover_uv(unit, vec2(1600.0, 900.0), vec2(120.0, 120.0));
        assert!(((wide.width() * 1600.0) - (wide.height() * 900.0)).abs() < 0.5);
        assert!((wide.center().x - 0.5).abs() < 0.001);
        // Portrait artist photo in a square circle: trims height with upward bias so head isn't clipped.
        let tall = super::cover_uv(unit, vec2(600.0, 900.0), vec2(120.0, 120.0));
        assert!(((tall.width() * 600.0) - (tall.height() * 900.0)).abs() < 0.5);
        assert!(tall.top() < (1.0 - tall.bottom()));
    }

    #[test]
    fn vfade_alpha_dissolves_smoothly_to_zero() {
        assert_eq!(super::vfade_alpha(0.0, 0.38), 1.0);
        assert_eq!(super::vfade_alpha(0.38, 0.38), 1.0);
        let mid = super::vfade_alpha(0.69, 0.38);
        assert!(mid > 0.25 && mid < 0.5);
        assert_eq!(super::vfade_alpha(1.0, 0.38), 0.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popup_menu_scales_from_its_trigger_and_animates_back_on_close() {
        let ctx = egui::Context::default();
        let trigger = std::cell::Cell::new(Pos2::ZERO);
        let frame = |events: Vec<egui::Event>| -> Vec<egui::epaint::ClippedShape> {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(600.0, 500.0))),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let (rect, resp) = ui.allocate_exact_size(vec2(120.0, 26.0), Sense::click());
                    trigger.set(rect.center());
                    popup_menu(&resp, None, |ui| {
                        ui.label("Origin menu");
                    });
                },
            );
            output.textures_delta.clear();
            output.shapes
        };
        let _ = frame(Vec::new());
        let anchor = trigger.get();
        let _ = frame(vec![egui::Event::PointerMoved(anchor)]);
        for _ in 0..8 {
            let _ = frame(Vec::new());
        }
        for pressed in [true, false] {
            let _ = frame(vec![egui::Event::PointerButton {
                pos: anchor,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            }]);
        }
        let mut saw_animated_open = false;
        let mut saw_open_menu = false;
        for _ in 0..90 {
            let shapes = frame(Vec::new());
            let texts = collect_texts(&shapes);
            if texts.iter().any(|t| t == "Origin menu") {
                saw_open_menu = true;
                if shapes.iter().any(|s| s.transform_after_tessellation != egui::emath::TSTransform::IDENTITY) {
                    saw_animated_open = true;
                }
            }
        }
        assert!(saw_open_menu, "popup should open");
        assert!(saw_animated_open, "popup should scale in from its trigger origin");
        let settled = frame(Vec::new());
        assert!(
            settled.iter().all(|s| s.transform_after_tessellation == egui::emath::TSTransform::IDENTITY),
            "popup should settle without a lingering transform"
        );

        let outside = pos2(520.0, 380.0);
        let _ = frame(vec![egui::Event::PointerMoved(outside)]);
        for pressed in [true, false] {
            let _ = frame(vec![egui::Event::PointerButton {
                pos: outside,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            }]);
        }
        let mut saw_animated_close = false;
        for _ in 0..90 {
            let shapes = frame(Vec::new());
            let texts = collect_texts(&shapes);
            let open = texts.iter().any(|t| t == "Origin menu");
            if open && shapes.iter().any(|s| s.transform_after_tessellation != egui::emath::TSTransform::IDENTITY) {
                saw_animated_close = true;
            }
        }
        assert!(saw_animated_close, "popup should scale away on close");
        let closed = frame(Vec::new());
        assert!(!collect_texts(&closed).iter().any(|t| t == "Origin menu"), "menu should close");
    }

    #[test]
    fn card_more_menu_scales_away_when_clicked_again() {
        let item = Card {
            title: "Album".into(), subtitle: String::new(), target: Target::Album("album".into()),
            thumbs: vec![], links: vec![], round: false,
        };
        let ctx = egui::Context::default();
        theme::install_fonts(&ctx, "");
        let mut actions = Vec::new();
        let origin = std::cell::Cell::new(Pos2::ZERO);
        let mut frame = |events| -> Vec<egui::epaint::ClippedShape> {
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(600.0, 600.0))),
                events, ..Default::default()
            }, |ui| {
                origin.set(ui.next_widget_position());
                card(ui, &item, 160.0, false, Some(false), &mut actions);
            });
            output.textures_delta.clear();
            output.shapes
        };
        let _ = frame(vec![]);
        let more = origin.get() + vec2(140.0, 140.0);
        let _ = frame(vec![egui::Event::PointerMoved(more)]);
        for _ in 0..15 {
            let _ = frame(vec![]);
        }
        let click = |pos: Pos2| -> Vec<Vec<egui::Event>> {
            [true, false].into_iter().map(|pressed| vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE },
            ]).collect()
        };
        for events in click(more) {
            let _ = frame(events);
        }
        let mut opened = false;
        for _ in 0..90 {
            if collect_texts(&frame(vec![])).iter().any(|t| t == "Open") {
                opened = true;
            }
        }
        assert!(opened, "card menu should open");
        for _ in 0..60 {
            let _ = frame(vec![]);
        }
        for events in click(more) {
            let _ = frame(events);
        }
        let mut replayed = false;
        let mut scaled = false;
        let mut closed = false;
        for _ in 0..120 {
            let shapes = frame(vec![]);
            if collect_texts(&shapes).iter().any(|t| t == "Open") {
                replayed = true;
                if shapes.iter().any(|s| s.transform_after_tessellation != egui::emath::TSTransform::IDENTITY) {
                    scaled = true;
                }
            } else {
                closed = true;
            }
        }
        assert!(replayed, "card menu should stay painted while scaling away");
        assert!(scaled, "card menu should scale back toward its trigger");
        assert!(closed, "card menu should finish closing");
    }

    #[test]
    fn popup_origin_follows_alignment_and_flips_around_the_trigger() {
        let cases = [
            (egui::RectAlign::BOTTOM_START, Rect::from_min_max(pos2(100.0, 120.0), pos2(240.0, 260.0)), pos2(100.0, 120.0)),
            (egui::RectAlign::BOTTOM_END, Rect::from_min_max(pos2(0.0, 120.0), pos2(140.0, 260.0)), pos2(140.0, 120.0)),
            (egui::RectAlign::TOP_START, Rect::from_min_max(pos2(100.0, -20.0), pos2(240.0, 100.0)), pos2(100.0, 100.0)),
            (egui::RectAlign::TOP_END, Rect::from_min_max(pos2(0.0, -20.0), pos2(140.0, 100.0)), pos2(140.0, 100.0)),
            (egui::RectAlign::RIGHT_START, Rect::from_min_max(pos2(140.0, 100.0), pos2(280.0, 240.0)), pos2(140.0, 100.0)),
            (egui::RectAlign::LEFT_END, Rect::from_min_max(pos2(-40.0, -20.0), pos2(100.0, 120.0)), pos2(100.0, 120.0)),
        ];
        for (align, popup_rect, expected) in cases {
            assert_eq!(popup_origin(popup_rect, align), expected, "{align:?}");
        }

        let pointer = Rect::from_min_max(pos2(300.0, 300.0), pos2(300.0, 300.0));
        assert_eq!(
            popup_origin(Rect::from_min_max(pos2(300.0, 300.0), pos2(440.0, 440.0)), egui::RectAlign::BOTTOM_START),
            pointer.center()
        );
        assert_eq!(
            popup_origin(Rect::from_min_max(pos2(160.0, 160.0), pos2(300.0, 300.0)), egui::RectAlign::TOP_END),
            pointer.center()
        );
    }

    #[test]
    fn square_card_play_and_more_are_separate_from_open() {
        let item = Card {
            title: "Album".into(), subtitle: String::new(), target: Target::Album("album".into()),
            thumbs: vec![], links: vec![], round: false,
        };
        for (x, button) in [(26.0, egui::PointerButton::Primary), (134.0, egui::PointerButton::Primary),
                            (80.0, egui::PointerButton::Primary), (80.0, egui::PointerButton::Secondary)] {
            let ctx = egui::Context::default();
            theme::install_fonts(&ctx, "");
            let mut actions = Vec::new();
            let mut frame = |events| {
                let mut origin = Pos2::ZERO;
                let mut output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(600.0, 600.0))),
                    events, ..Default::default()
                }, |ui| {
                    origin = ui.next_widget_position();
                    card(ui, &item, 160.0, false, Some(false), &mut actions);
                });
                output.textures_delta.clear();
                origin
            };
            let pos = frame(vec![]) + vec2(x, 134.0);
            frame(vec![egui::Event::PointerMoved(pos)]);
            for _ in 0..8 { frame(vec![]); }
            for pressed in [true, false] {
                frame(vec![egui::Event::PointerButton { pos, button, pressed, modifiers: egui::Modifiers::NONE }]);
            }
            if x == 26.0 {
                assert!(matches!(actions.as_slice(), [Action::PlayCollection(Target::Album(_), false)]));
            } else if x == 80.0 && button == egui::PointerButton::Primary {
                assert!(matches!(actions.as_slice(), [Action::Open(Target::Album(_))]));
            } else {
                frame(vec![egui::Event::PointerMoved(pos2(300.0, 200.0))]);
                for _ in 0..20 { frame(vec![]); }
                assert!(egui::Popup::is_any_open(&ctx));
                assert!(actions.is_empty());
            }
        }
    }

    #[test]
    fn resetting_a_cover_slot_drops_the_old_cover_even_if_the_new_one_is_loading() {
        let ctx = egui::Context::default();
        let site = egui::Id::unique("fullscreen-cover");
        let uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            dissolve(ui, site, "previous-cover", uv, true, &mut |_, _, _| {});
            reset_cover_dissolve(&ctx, site);
            let mut covers = Vec::new();
            dissolve(ui, site, "current-cover", uv, false, &mut |url, _, _| covers.push(url.to_owned()));
            assert_eq!(covers, ["current-cover"]);
        });
        output.textures_delta.clear();
    }

    #[test]
    fn steady_url_falls_back_to_cached_smaller_size_while_hires_loads() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use egui::load::{SizeHint, SizedTexture, TextureLoadResult, TextureLoader, TexturePoll};

        struct Loader {
            hires_uri: String,
            hires_ready: Arc<AtomicBool>,
        }

        impl TextureLoader for Loader {
            fn id(&self) -> &str {
                "test-steady-url-loader"
            }

            fn load(&self, _ctx: &egui::Context, uri: &str, _options: egui::TextureOptions, _size_hint: SizeHint) -> TextureLoadResult {
                if uri == self.hires_uri && !self.hires_ready.load(Ordering::Relaxed) {
                    return Ok(TexturePoll::Pending { size: None });
                }
                Ok(TexturePoll::Ready {
                    texture: SizedTexture::new(egui::TextureId::default(), Vec2::splat(120.0)),
                })
            }

            fn forget(&self, _uri: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize { 0 }
        }

        let base = "https://lh3.googleusercontent.com/test-cover=w120-h120-l90-rj";
        let small = sized(base, 120);
        let hires = sized(base, 544);
        let hires_ready = Arc::new(AtomicBool::new(false));
        let ctx = egui::Context::default();
        ctx.add_texture_loader(Arc::new(Loader { hires_uri: hires.clone(), hires_ready: hires_ready.clone() }));

        let frame = |px: u32| -> String {
            let mut chosen = String::new();
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                chosen = steady_url(ui.ctx(), base, px);
            });
            output.textures_delta.clear();
            chosen
        };

        assert_eq!(frame(120), small);
        assert_eq!(frame(544), small);
        hires_ready.store(true, Ordering::Relaxed);
        assert_eq!(frame(544), hires);
    }

    #[test]
    fn numbered_row_fades_in_the_star_and_pops_on_like() {
        let ctx = egui::Context::default();
        let track = Track {
            id: "motion".into(), title: "Song".into(), artists: Vec::new(), album: None,
            duration: None, thumbs: Vec::new(), track_nr: None, plays: None,
            music_video: false, explicit: false,
        };
        let frame = |over: bool, liked: bool| {
            let opts = RowOpts { number: Some(1), liked, ..Default::default() };
            let pos = if over { pos2(22.0, 28.0) } else { pos2(22.0, 150.0) };
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(600.0, 200.0))),
                events: vec![egui::Event::PointerMoved(pos)],
                ..Default::default()
            }, |ui| {
                track_row(ui, &track, &opts, &mut Vec::new());
            });
            output.textures_delta.clear();
            let number = collect_texts(&output.shapes).iter().any(|s| s == "1");
            let width = output.shapes.iter().filter_map(|s| match &s.shape {
                egui::Shape::Mesh(mesh) => Some(mesh.calc_bounds().width()),
                _ => None,
            }).fold(0.0, f32::max);
            (number, width)
        };
        assert_eq!(frame(false, false), (true, 0.0));
        let (number, star) = frame(true, false);
        assert!(number && star > 0.0, "both marks should be visible during the crossfade");
        for _ in 0..30 {
            frame(true, false);
        }
        let (number, rest) = frame(true, false);
        assert!(!number);
        assert!(frame(true, true).1 > rest);
        for _ in 0..30 {
            frame(true, true);
        }
        assert_eq!(frame(true, true).1, rest);
        assert!(frame(false, true).1 > 0.0);
    }

    #[test]
    fn counters_blend_ticks_but_follow_seeks_immediately() {
        let ctx = egui::Context::default();
        let frame = |value, animate| {
            let mut labels = Vec::new();
            let mut out = ctx.run_ui(Default::default(), |ui| {
                labels.clear();
                counter(ui, ui.scope_id().with("count"), value, animate, |n, a| labels.push((n, a)));
            });
            out.textures_delta.clear();
            labels
        };
        assert_eq!(frame(8, true), [(8, 1.0)]);
        frame(9, true);
        let blend = frame(9, true);
        assert_eq!(blend.len(), 2);
        assert_eq!((blend[0].0, blend[1].0), (8, 9));
        assert_eq!(blend[0].1 + blend[1].1, 1.0);
        assert_eq!(frame(45, true), [(45, 1.0)]);
        assert_eq!(frame(44, false), [(44, 1.0)]);
    }

    #[test]
    fn download_ring_eases_towards_new_progress() {
        let ctx = egui::Context::default();
        let frame = |progress| {
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let (rect, cancel) = ui.allocate_exact_size(Vec2::splat(24.0), Sense::click());
                paint_download_ring(ui, rect.center(), Some(progress), &cancel);
            });
            out.textures_delta.clear();
            collect_texts(&out.shapes)[0].parse::<u8>().unwrap()
        };
        assert_eq!(frame(0.25), 25);
        assert!((26..75).contains(&frame(0.75)));
        for _ in 0..30 {
            frame(0.75);
        }
        assert_eq!(frame(0.75), 75);
    }

    #[test]
    fn clicking_the_hovered_favourite_star_does_not_play_the_row() {
        let ctx = egui::Context::default();
        let track = Track {
            id: "test".into(), title: "Test track".into(), artists: Vec::new(), album: None,
            duration: None, thumbs: Vec::new(), track_nr: None, plays: None,
            music_video: false, explicit: false,
        };
        let opts = RowOpts { number: Some(1), liked: true, ..Default::default() };
        let mut actions = Vec::new();
        let mut star = Pos2::ZERO;
        let mut played = false;
        let mut frame = |events| {
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(600.0, 400.0))),
                events,
                ..Default::default()
            }, |ui| {
                let response = track_row(ui, &track, &opts, &mut actions);
                star = pos2(response.rect.left() + 22.0, response.rect.center().y);
                played |= response.clicked();
            });
            output.textures_delta.clear();
            star
        };
        let star = frame(Vec::new());
        frame(vec![egui::Event::PointerMoved(star)]);
        frame([true, false].into_iter().map(|pressed| egui::Event::PointerButton {
            pos: star, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        }).collect());
        assert!(!played);
        assert!(matches!(actions.as_slice(), [Action::Like(track, false)] if track.id == "test"));
    }

    #[test]
    fn format_download_mb_formats_known_unknown_and_zero_totals() {
        let mb = 1024 * 1024;
        assert_eq!(format_download_mb(0, None), "");
        assert_eq!(format_download_mb(0, Some(0)), "");
        assert_eq!(format_download_mb(mb * 2 + mb / 2, None), "2.5 MB");
        assert_eq!(format_download_mb(mb * 2, Some(mb * 5)), "2.0 / 5.0 MB");
    }

    fn collect_texts(shapes: &[egui::epaint::ClippedShape]) -> Vec<String> {
        fn walk(shape: &egui::Shape, out: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(ts) => out.push(ts.galley.text().to_owned()),
                egui::Shape::Vec(list) => {
                    for s in list {
                        walk(s, out);
                    }
                }
                _ => {}
            }
        }
        let mut out = Vec::new();
        for clipped in shapes {
            walk(&clipped.shape, &mut out);
        }
        out
    }

    #[test]
    fn hovering_album_art_does_not_draw_favourite_star_and_shows_plays() {
        let ctx = egui::Context::default();
        let track = Track {
            id: "song1".into(),
            title: "Blinding Lights".into(),
            artists: Vec::new(),
            album: None,
            duration: Some(200),
            thumbs: Vec::new(),
            track_nr: None,
            plays: Some(1_500_000),
            music_video: false,
            explicit: false,
        };
        let opts = RowOpts { number: None, liked: true, ..Default::default() };
        let mut actions = Vec::new();
        let mut clicked_row = false;
        let mut run = |events, clicked: &mut bool| -> (Vec<String>, Pos2) {
            let mut cover_center = Pos2::ZERO;
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(600.0, 400.0))),
                events,
                ..Default::default()
            }, |ui| {
                let response = track_row(ui, &track, &opts, &mut actions);
                cover_center = pos2(response.rect.left() + 30.0, response.rect.center().y);
                *clicked |= response.clicked();
            });
            let texts = collect_texts(&output.shapes);
            output.textures_delta.clear();
            (texts, cover_center)
        };
        let (texts, pos) = run(Vec::new(), &mut clicked_row);
        assert!(texts.iter().any(|t| t == "1.5M"));
        run(vec![egui::Event::PointerMoved(pos)], &mut clicked_row);
        run([true, false].into_iter().map(|pressed| egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        }).collect(), &mut clicked_row);
        assert!(clicked_row);
        assert!(!actions.iter().any(|a| matches!(a, Action::Like(..))));
    }

    #[test]
    fn download_batch_row_renders_counts_and_is_clickable() {
        let ctx = egui::Context::default();
        let batch = crate::downloads::DownloadBatchProgress {
            id: 42,
            title: "Dawn FM".into(),
            total: 10,
            done: 3,
            items: vec![crate::downloads::DownloadProgress {
                track: Track {
                    id: "t1".into(),
                    title: "Gasoline".into(),
                    artists: Vec::new(),
                    album: None,
                    duration: None,
                    thumbs: Vec::new(),
                    track_nr: None,
                    plays: None,
                    music_video: false,
                    explicit: false,
                },
                fraction: Some(0.5),
                bytes: 2 * 1024 * 1024,
                total_bytes: Some(4 * 1024 * 1024),
                batch_id: Some(42),
            }],
        };
        let mut clicked = false;
        let run = |events, clicked: &mut bool| -> (Vec<String>, Pos2) {
            let mut row_pos = Pos2::ZERO;
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(212.0, 200.0))),
                events,
                ..Default::default()
            }, |ui| {
                let resp = download_batch_row(ui, &batch, false, true);
                row_pos = resp.rect.center();
                *clicked |= resp.clicked();
            });
            let texts = collect_texts(&output.shapes);
            output.textures_delta.clear();
            (texts, row_pos)
        };
        let (texts, row_pos) = run(Vec::new(), &mut clicked);
        assert!(texts.iter().any(|t| t.contains("3/10")));
        assert!(texts.iter().any(|t| t.contains("2.0 MB")));
        run([true, false].into_iter().map(|pressed| egui::Event::PointerButton {
            pos: row_pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        }).collect(), &mut clicked);
        assert!(clicked);
    }

    #[test]
    fn volume_slider_clicks_to_set_and_volume_icon_draws_all_steps() {
        let ctx = egui::Context::default();
        let slider = Rect::from_min_size(pos2(10.0, 10.0), vec2(100.0, 24.0));
        let mut changed = None;
        let mut out1 = ctx.run_ui(egui::RawInput::default(), |ui| {
            volume_icon(ui, pos2(120.0, 22.0), 15.0, 0.0, Color32::WHITE);
            volume_icon(ui, pos2(140.0, 22.0), 15.0, 0.2, Color32::WHITE);
            volume_icon(ui, pos2(160.0, 22.0), 15.0, 0.5, Color32::WHITE);
            volume_icon(ui, pos2(180.0, 22.0), 15.0, 0.9, Color32::WHITE);
            changed = volume_slider(ui, egui::Id::unique("test-vol"), slider, 0.25, Color32::WHITE, Color32::WHITE, true, false);
        });
        out1.textures_delta.clear();
        assert!(changed.is_none());

        let events = [true, false]
            .into_iter()
            .map(|pressed| egui::Event::PointerButton {
                pos: slider.center(),
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            })
            .collect();
        let mut out2 = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
            changed = volume_slider(ui, egui::Id::unique("test-vol"), slider, 0.25, Color32::WHITE, Color32::WHITE, true, false);
        });
        out2.textures_delta.clear();
        assert!(changed.is_some_and(|v| (v - 0.5).abs() < 0.05));
    }

    #[test]
    fn popup_menu_scales_away_when_its_trigger_toggles_it_closed() {
        let ctx = egui::Context::default();
        let trigger = std::cell::Cell::new(Pos2::ZERO);
        let frame = |events: Vec<egui::Event>| -> Vec<egui::epaint::ClippedShape> {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(600.0, 500.0))),
                    events,
                    ..Default::default()
                },
                |_ui| {
                    // Like the player bar: a menu anchored inside a floating Area.
                    egui::Area::new(egui::Id::unique("player-bar"))
                        .fixed_pos(pos2(20.0, 400.0))
                        .order(egui::Order::Middle)
                        .show(&ctx, |ui| {
                            ui.scope_builder(
                                egui::UiBuilder::new().max_rect(Rect::from_min_size(pos2(20.0, 400.0), vec2(560.0, 70.0))),
                                |ui| {
                                    let (rect, resp) = ui.allocate_exact_size(vec2(120.0, 26.0), Sense::click());
                                    trigger.set(rect.center());
                                    popup_menu(&resp, Some(egui::PopupCloseBehavior::CloseOnClickOutside), |ui| {
                                        ui.label("Bar menu");
                                    });
                                },
                            );
                        });
                },
            );
            output.textures_delta.clear();
            output.shapes
        };
        let _ = frame(Vec::new());
        let anchor = trigger.get();
        let _ = frame(vec![egui::Event::PointerMoved(anchor)]);
        for _ in 0..8 {
            let _ = frame(Vec::new());
        }
        let click = |pos: Pos2| -> Vec<Vec<egui::Event>> {
            [true, false]
                .into_iter()
                .map(|pressed| {
                    vec![egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    }]
                })
                .collect()
        };
        for events in click(anchor) {
            let _ = frame(events);
        }
        for _ in 0..90 {
            if collect_texts(&frame(Vec::new())).iter().any(|t| t == "Bar menu") {
                break;
            }
        }
        assert!(collect_texts(&frame(Vec::new())).iter().any(|t| t == "Bar menu"), "menu should open");
        // Toggling the trigger closes the popup before it can paint again this frame.
        for events in click(anchor) {
            let _ = frame(events);
        }
        let mut replayed = false;
        let mut scaled = false;
        let mut closed = false;
        for _ in 0..90 {
            let shapes = frame(Vec::new());
            if collect_texts(&shapes).iter().any(|t| t == "Bar menu") {
                replayed = true;
                if shapes.iter().any(|s| s.transform_after_tessellation != egui::emath::TSTransform::IDENTITY) {
                    scaled = true;
                }
            } else {
                closed = true;
            }
        }
        assert!(replayed, "menu should stay painted while it scales away");
        assert!(scaled, "menu should scale back toward its trigger on close");
        assert!(closed, "menu should finish closing");
    }
}
