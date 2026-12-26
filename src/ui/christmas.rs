//! Tiny falling dots drawn over the main window during December.

use egui::{Painter, Pos2, Rect};
use std::time::Duration;

use crate::theme;

const TAU: f32 = std::f32::consts::TAU;
const MAX_DT: f32 = 0.05;
const REPAINT: Duration = Duration::from_millis(33);
const DOT_OPACITY: f32 = 0.90;
const DOT_RADIUS: f32 = 2.2;

#[derive(Clone, Debug)]
struct Dot {
    /// Horizontal position as a fraction of the viewport width.
    fx: f32,
    /// Vertical position, measured down from the top of the viewport.
    y: f32,
    radius: f32,
    speed: f32,
    sway_amp: f32,
    sway_rate: f32,
    sway_phase: f32,
}

#[derive(Default)]
pub(crate) struct Dots {
    dots: Vec<Dot>,
    rng: u64,
    last_time: Option<f64>,
}

impl Dots {
    /// Draw the December dots over the main window, if it is December and enabled.
    pub(crate) fn paint(&mut self, ctx: &egui::Context, screen: Rect, now: f64, enabled: bool) {
        if ctx.viewport_id() != egui::ViewportId::ROOT {
            return;
        }
        if !enabled || !is_december_month(local_month()) {
            if !self.dots.is_empty() {
                self.dots.clear();
                self.last_time = None;
            }
            return;
        }
        if screen.width() <= 0.0 || screen.height() <= 0.0 {
            return;
        }
        if self.rng == 0 {
            self.rng = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0x9E37_79B9_7F4A_7C15);
        }
        let count = ((screen.width() * screen.height()) / 75_000.0)
            .round()
            .clamp(6.0, 16.0) as usize;
        self.ensure_count(count, screen);
        let dt = self
            .last_time
            .map_or(0.0, |t| (now - t).clamp(0.0, MAX_DT as f64) as f32);
        self.last_time = Some(now);
        if dt > 0.0 {
            self.advance(dt, screen);
        }

        let dot = theme::with_alpha(
            theme::mix_color(theme::text(), egui::Color32::from_rgb(0xAF, 0xC1, 0xE3)),
            DOT_OPACITY,
        );
        let time = now as f32;
        egui::Area::new(egui::Id::unique("christmas-dots"))
            .order(egui::Order::Foreground)
            .constrain(false)
            .fixed_pos(screen.min)
            .interactable(false)
            .show(ctx, |ui| {
                ui.set_clip_rect(screen);
                let painter = ui.painter();
                for dot_ in &self.dots {
                    let x = screen.left()
                        + dot_.fx * screen.width()
                        + (time * dot_.sway_rate + dot_.sway_phase).sin() * dot_.sway_amp;
                    let center = Pos2::new(x, screen.top() + dot_.y);
                    draw_dot(painter, center, dot_.radius, dot);
                }
            });
        ctx.request_repaint_after(REPAINT);
    }

    fn ensure_count(&mut self, count: usize, viewport: Rect) {
        let rng = &mut self.rng;
        while self.dots.len() < count {
            self.dots.push(spawn(rng, viewport, true));
        }
        self.dots.truncate(count);
    }

    fn advance(&mut self, dt: f32, viewport: Rect) {
        let rng = &mut self.rng;
        for dot in &mut self.dots {
            dot.y += dot.speed * dt;
            if dot.y > viewport.height() + dot.radius * 2.0 {
                *dot = spawn(rng, viewport, false);
            }
        }
    }
}

fn spawn(rng: &mut u64, viewport: Rect, initial: bool) -> Dot {
    Dot {
        fx: 0.04 + random01(rng) * 0.92,
        y: if initial {
            random01(rng) * viewport.height()
        } else {
            -DOT_RADIUS * 2.0 - random01(rng) * 36.0
        },
        radius: DOT_RADIUS,
        speed: 22.0 + random01(rng) * 26.0,
        sway_amp: 3.0 + random01(rng) * 9.0,
        sway_rate: 0.45 + random01(rng) * 0.75,
        sway_phase: random01(rng) * TAU,
    }
}

fn draw_dot(painter: &Painter, center: Pos2, radius: f32, color: egui::Color32) {
    painter.circle_filled(center, radius, color);
}

/// Small splitmix64 generator: enough for a little visual variation, no extra dependency.
fn random01(state: &mut u64) -> f32 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    ((z >> 40) as f32) / 16_777_216.0
}

/// The effect runs every December (the 1st through the 31st) and is off on January 1.
fn is_december_month(month: i8) -> bool {
    month == 12
}

fn local_month() -> i8 {
    let offset = crate::ytmapi::utc_offset_minutes().saturating_mul(60);
    let tz = jiff::tz::TimeZone::fixed(
        jiff::tz::Offset::from_seconds(offset).unwrap_or(jiff::tz::Offset::UTC),
    );
    jiff::Timestamp::now().to_zoned_datetime(tz).month()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_december_is_an_effect_month() {
        for month in 1..=12 {
            assert_eq!(is_december_month(month), month == 12, "month {month}");
        }
    }

    #[test]
    fn dots_are_tiny_and_respawn_at_the_top() {
        let viewport = Rect::from_min_size(Pos2::ZERO, egui::Vec2::new(1000.0, 800.0));
        let mut dots = Dots::default();
        dots.rng = 7;
        dots.ensure_count(12, viewport);
        assert_eq!(dots.dots.len(), 12);
        for dot in &dots.dots {
            assert_eq!(dot.radius, DOT_RADIUS);
            assert!((0.04..=0.96).contains(&dot.fx));
            assert!((0.0..=800.0).contains(&dot.y));
        }
        for dot in &mut dots.dots {
            dot.y = viewport.height() + dot.radius * 3.0;
        }
        dots.advance(0.016, viewport);
        for dot in &dots.dots {
            assert!(dot.y < 0.0, "a dot that leaves the bottom starts above the top");
        }
        dots.ensure_count(6, viewport);
        assert_eq!(dots.dots.len(), 6);
    }
}
