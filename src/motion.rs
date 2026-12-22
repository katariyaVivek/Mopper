//! Shared motion tokens and cubic ease-out animation helpers.
//!
//! All durations collapse to `0.0` when OS reduced motion is active, and every
//! animation settles to its exact terminal value so idle CPU ticks remain zero
//! (docs/performance.md, docs/wireframes.md).

use std::time::Duration;

use eframe::egui::{style::ScrollAnimation, Context, Id};

/// Tank water level transition duration (seconds).
pub const TANK_LEVEL_S: f32 = 0.32;
/// Tank projection band / active cue fade duration (seconds).
pub const PROJECTION_FADE_S: f32 = 0.22;
/// Disclosure vertical reveal duration (seconds).
pub const DISCLOSURE_S: f32 = 0.18;
/// Disclosure chevron rotation duration (seconds).
pub const CHEVRON_S: f32 = 0.18;
/// Calm horizontal sweep cycle while an operation is active (seconds).
pub const SWEEP_CYCLE_S: f32 = 2.4;
/// Repaint cadence for the active progress sweep while focused (20 FPS).
pub const SWEEP_FRAME_INTERVAL: Duration = Duration::from_millis(50);

/// Motion policy for the current frame, derived from OS reduced-motion state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Motion {
    pub reduced: bool,
}

impl Motion {
    pub const fn new(reduced: bool) -> Self {
        Self { reduced }
    }

    pub const fn tank_level(self) -> f32 {
        if self.reduced {
            0.0
        } else {
            TANK_LEVEL_S
        }
    }

    pub const fn projection_fade(self) -> f32 {
        if self.reduced {
            0.0
        } else {
            PROJECTION_FADE_S
        }
    }

    pub const fn disclosure(self) -> f32 {
        if self.reduced {
            0.0
        } else {
            DISCLOSURE_S
        }
    }

    pub const fn chevron(self) -> f32 {
        if self.reduced {
            0.0
        } else {
            CHEVRON_S
        }
    }

    pub const fn sweep_enabled(self) -> bool {
        !self.reduced
    }

    pub fn scroll_animation(self) -> ScrollAnimation {
        if self.reduced {
            ScrollAnimation::none()
        } else {
            ScrollAnimation::default()
        }
    }

    /// Syncs egui's built-in widget and scroll animations with the motion policy.
    pub fn apply_to_ctx(self, ctx: &Context) {
        let t = self.disclosure();
        let scroll = self.scroll_animation();
        ctx.all_styles_mut(|s| {
            s.animation_time = t;
            s.scroll_animation = scroll;
        });
    }
}

/// Cubic ease-out curve: fast, responsive start with a calm settle.
#[inline]
pub fn cubic_out(t: f32) -> f32 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u
}

#[derive(Clone, Copy, Debug, Default)]
struct ValueAnim {
    from: f32,
    to: f32,
    start_time: f64,
}

/// Smoothly animates an `f32` value with cubic ease-out, settling to `target`
/// with zero repaints once complete.
///
/// - On the first call for `id`, initializes immediately at `target` (no repaint).
/// - When `duration <= 0.0` (reduced motion), snaps immediately to `target` (no repaint).
pub fn animate_f32(ctx: &Context, id: Id, target: f32, duration: f32) -> f32 {
    let now = ctx.input(|i| i.time);
    let mut needs_repaint = false;
    let value = ctx.data_mut(|d| {
        if duration <= 0.0 {
            d.insert_temp(
                id,
                ValueAnim {
                    from: target,
                    to: target,
                    start_time: -f64::INFINITY,
                },
            );
            return target;
        }

        let Some(mut anim) = d.get_temp::<ValueAnim>(id) else {
            d.insert_temp(
                id,
                ValueAnim {
                    from: target,
                    to: target,
                    start_time: -f64::INFINITY,
                },
            );
            return target;
        };

        let current = eval_value(&anim, now, duration);
        if (anim.to - target).abs() > 1e-4 {
            anim.from = current;
            anim.to = target;
            anim.start_time = now;
            d.insert_temp(id, anim);
            needs_repaint = true;
            return current;
        }

        let elapsed = (now - anim.start_time) as f32;
        if elapsed < duration && (anim.to - anim.from).abs() > 1e-4 {
            needs_repaint = true;
            current
        } else {
            // Exact terminal settle: stop repainting at idle.
            if anim.from != anim.to {
                anim.from = anim.to;
                anim.start_time = -f64::INFINITY;
                d.insert_temp(id, anim);
            }
            anim.to
        }
    });

    if needs_repaint {
        ctx.request_repaint();
    }
    value
}

#[derive(Clone, Copy, Debug, Default)]
struct ValueAnimU64 {
    from: u64,
    to: u64,
    start_time: f64,
}

/// Smoothly animates a `u64` value (such as drive free bytes) with cubic
/// ease-out using `f64` interpolation, settling to exact `target` with zero
/// repaints once complete.
///
/// - On the first call for `id`, initializes immediately at `target` (no repaint).
/// - When `duration <= 0.0` (reduced motion or drive switch snap), snaps
///   immediately to `target` (no repaint).
pub fn animate_u64(ctx: &Context, id: Id, target: u64, duration: f32) -> u64 {
    let now = ctx.input(|i| i.time);
    let mut needs_repaint = false;
    let value = ctx.data_mut(|d| {
        if duration <= 0.0 {
            d.insert_temp(
                id,
                ValueAnimU64 {
                    from: target,
                    to: target,
                    start_time: -f64::INFINITY,
                },
            );
            return target;
        }

        let Some(mut anim) = d.get_temp::<ValueAnimU64>(id) else {
            d.insert_temp(
                id,
                ValueAnimU64 {
                    from: target,
                    to: target,
                    start_time: -f64::INFINITY,
                },
            );
            return target;
        };

        let current = eval_u64(&anim, now, duration);
        if anim.to != target {
            anim.from = current;
            anim.to = target;
            anim.start_time = now;
            d.insert_temp(id, anim);
            needs_repaint = true;
            return current;
        }

        let elapsed = (now - anim.start_time) as f32;
        if elapsed < duration && anim.to != anim.from {
            needs_repaint = true;
            current
        } else {
            // Exact terminal settle: stop repainting at idle.
            if anim.from != anim.to {
                anim.from = anim.to;
                anim.start_time = -f64::INFINITY;
                d.insert_temp(id, anim);
            }
            anim.to
        }
    });

    if needs_repaint {
        ctx.request_repaint();
    }
    value
}

#[inline]
fn eval_u64(anim: &ValueAnimU64, now: f64, duration: f32) -> u64 {
    if !anim.start_time.is_finite() || duration <= 0.0 || anim.from == anim.to {
        return anim.to;
    }
    let t = ((now - anim.start_time) as f32 / duration).clamp(0.0, 1.0);
    if t >= 1.0 {
        anim.to
    } else {
        let delta = anim.to as f64 - anim.from as f64;
        (anim.from as f64 + delta * cubic_out(t) as f64)
            .round()
            .max(0.0) as u64
    }
}

/// Clears any stored `animate_f32` state for `id` so the next call initializes
/// directly at its target instead of easing from a previous run's value.
pub fn reset_f32(ctx: &Context, id: Id) {
    ctx.data_mut(|d| {
        d.remove_temp::<ValueAnim>(id);
    });
}

#[inline]
fn eval_value(anim: &ValueAnim, now: f64, duration: f32) -> f32 {
    if !anim.start_time.is_finite() || duration <= 0.0 {
        return anim.to;
    }
    let t = ((now - anim.start_time) as f32 / duration).clamp(0.0, 1.0);
    if t >= 1.0 {
        anim.to
    } else {
        anim.from + (anim.to - anim.from) * cubic_out(t)
    }
}

/// Smoothly animates a boolean state (`0.0` = false, `1.0` = true) with cubic
/// ease-out. When `duration <= 0.0`, snaps immediately without repainting.
pub fn animate_bool(ctx: &Context, id: Id, target: bool, duration: f32) -> f32 {
    if duration <= 0.0 {
        // Keep egui's internal animation state synced so re-enabling motion
        // later starts from the settled value.
        let _ = ctx.animate_bool_with_time_and_easing(id, target, 0.0, cubic_out);
        return if target { 1.0 } else { 0.0 };
    }
    ctx.animate_bool_with_time_and_easing(id, target, duration, cubic_out)
}

/// Normalized `[0.0, 1.0)` phase for an active progress sweep.
pub fn sweep_phase(ctx: &Context, cycle_s: f32) -> f32 {
    if cycle_s <= 0.0 {
        return 0.0;
    }
    let t = ctx.input(|i| i.time);
    ((t % cycle_s as f64) / cycle_s as f64).clamp(0.0, 1.0) as f32
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{self, RawInput};

    fn run_at(ctx: &Context, time: f64, f: impl FnMut(&mut egui::Ui)) -> egui::FullOutput {
        let input = RawInput {
            time: Some(time),
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::Vec2::new(400.0, 300.0),
            )),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, f);
        out.textures_delta.clear();
        out
    }

    #[test]
    fn cubic_out_endpoints_and_monotonic_deceleration() {
        assert_eq!(cubic_out(0.0), 0.0);
        assert_eq!(cubic_out(1.0), 1.0);
        assert_eq!(cubic_out(-0.5), 0.0);
        assert_eq!(cubic_out(1.5), 1.0);
        let mid = cubic_out(0.5);
        assert!(
            (mid - 0.875).abs() < 1e-6,
            "cubic_out(0.5) should be 0.875, got {mid}"
        );
        assert!(cubic_out(0.25) > 0.25, "ease-out leads linear");
    }

    #[test]
    fn reduced_motion_collapses_all_durations_to_zero() {
        let normal = Motion::new(false);
        assert!(normal.tank_level() > 0.0);
        assert!(normal.projection_fade() > 0.0);
        assert!(normal.disclosure() > 0.0);
        assert!(normal.chevron() > 0.0);
        assert!(normal.sweep_enabled());

        let reduced = Motion::new(true);
        assert_eq!(reduced.tank_level(), 0.0);
        assert_eq!(reduced.projection_fade(), 0.0);
        assert_eq!(reduced.disclosure(), 0.0);
        assert_eq!(reduced.chevron(), 0.0);
        assert!(!reduced.sweep_enabled());
    }

    fn warm_ctx() -> Context {
        let ctx = Context::default();
        let _ = run_at(&ctx, 0.0, |_| {});
        let _ = run_at(&ctx, 0.016, |_| {});
        ctx
    }

    #[test]
    fn animate_f32_eases_cubically_and_stops_repainting_at_idle() {
        let ctx = warm_ctx();
        let id = Id::unique("tank_level_test");
        let dur = TANK_LEVEL_S;

        // First frame initializes directly at 100.0 with no repaint.
        let mut val = 0.0;
        let out0 = run_at(&ctx, 1.0, |ui| {
            val = animate_f32(ui.ctx(), id, 100.0, dur);
        });
        assert_eq!(val, 100.0);
        assert_eq!(
            out0.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
            std::time::Duration::MAX
        );

        // Trigger change to 200.0 at t=1.0 -> requests repaint.
        let out1 = run_at(&ctx, 1.0, |ui| {
            val = animate_f32(ui.ctx(), id, 200.0, dur);
        });
        assert!((val - 100.0).abs() < 1e-4);
        assert!(out1.viewport_output[&egui::ViewportId::ROOT]
            .repaint_delay
            .is_zero());

        // Halfway through duration -> cubic ease-out is 87.5% of the way (187.5).
        let out2 = run_at(&ctx, 1.0 + (dur as f64) * 0.5, |ui| {
            val = animate_f32(ui.ctx(), id, 200.0, dur);
        });
        assert!((val - 187.5).abs() < 0.5, "expected ~187.5, got {val}");
        assert!(out2.viewport_output[&egui::ViewportId::ROOT]
            .repaint_delay
            .is_zero());

        // After duration -> exact terminal value and no further repaints once
        // egui finishes its trailing repaint pass.
        let _out3 = run_at(&ctx, 1.0 + (dur as f64) + 0.05, |ui| {
            val = animate_f32(ui.ctx(), id, 200.0, dur);
        });
        assert_eq!(val, 200.0);
        let out4 = run_at(&ctx, 1.0 + (dur as f64) + 0.10, |ui| {
            val = animate_f32(ui.ctx(), id, 200.0, dur);
        });
        assert_eq!(val, 200.0);
        assert_eq!(
            out4.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
            std::time::Duration::MAX
        );
    }

    #[test]
    fn reduced_motion_snaps_in_one_frame_without_repaint() {
        let ctx = warm_ctx();
        let id_f = Id::unique("reduced_f32");
        let id_b = Id::unique("reduced_bool");

        let mut vf = 0.0;
        let mut vb = 0.0;
        let _ = run_at(&ctx, 1.0, |ui| {
            vf = animate_f32(ui.ctx(), id_f, 10.0, 0.0);
            vb = animate_bool(ui.ctx(), id_b, false, 0.0);
        });
        assert_eq!((vf, vb), (10.0, 0.0));

        let out = run_at(&ctx, 1.016, |ui| {
            vf = animate_f32(ui.ctx(), id_f, 90.0, 0.0);
            vb = animate_bool(ui.ctx(), id_b, true, 0.0);
        });
        assert_eq!((vf, vb), (90.0, 1.0));
        assert_eq!(
            out.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
            std::time::Duration::MAX
        );
    }

    #[test]
    fn apply_to_ctx_toggles_scroll_animation_with_reduced_motion() {
        let ctx = Context::default();

        Motion::new(true).apply_to_ctx(&ctx);
        let reduced_scroll = ctx.global_style().scroll_animation;
        assert_eq!(reduced_scroll, ScrollAnimation::none());
        assert_eq!(reduced_scroll.duration.max, 0.0);
        assert_eq!(ctx.global_style().animation_time, 0.0);

        Motion::new(false).apply_to_ctx(&ctx);
        let normal_scroll = ctx.global_style().scroll_animation;
        assert_ne!(normal_scroll, ScrollAnimation::none());
        assert!(normal_scroll.duration.min > 0.0);
        assert!(normal_scroll.duration.max >= normal_scroll.duration.min);
        assert!(normal_scroll.points_per_second.is_finite());
        assert_eq!(ctx.global_style().animation_time, DISCLOSURE_S);
    }

    #[test]
    fn reset_f32_prevents_backward_animation_on_new_run() {
        let ctx = warm_ctx();
        let id = Id::unique("retry_reset_test");
        let dur = TANK_LEVEL_S;

        // Prior run settles at 1.0.
        let mut val = 0.0;
        let _ = run_at(&ctx, 1.0, |ui| {
            val = animate_f32(ui.ctx(), id, 1.0, dur);
        });
        assert_eq!(val, 1.0);

        // Reset before starting a new run at 0.0 -> initializes directly at 0.0 with no repaint.
        reset_f32(&ctx, id);
        let out = run_at(&ctx, 1.1, |ui| {
            val = animate_f32(ui.ctx(), id, 0.0, dur);
        });
        assert_eq!(val, 0.0);
        assert_eq!(
            out.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
            std::time::Duration::MAX
        );
    }

    #[test]
    fn animate_u64_eases_large_byte_counts_and_settles_exact_with_zero_repaints() {
        let ctx = warm_ctx();
        let id = Id::unique("free_headline_test");
        let dur = TANK_LEVEL_S;
        let start_bytes: u64 = 500_000_000_000;
        let gained_bytes: u64 = 452 * 1024 * 1024;
        let end_bytes: u64 = start_bytes + gained_bytes;

        // First frame initializes directly at start_bytes with no repaint.
        let mut val = 0;
        let out0 = run_at(&ctx, 1.0, |ui| {
            val = animate_u64(ui.ctx(), id, start_bytes, dur);
        });
        assert_eq!(val, start_bytes);
        assert_eq!(
            out0.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
            std::time::Duration::MAX
        );

        // Trigger change to end_bytes at t=1.0 -> requests repaint.
        let out1 = run_at(&ctx, 1.0, |ui| {
            val = animate_u64(ui.ctx(), id, end_bytes, dur);
        });
        assert_eq!(val, start_bytes);
        assert!(out1.viewport_output[&egui::ViewportId::ROOT]
            .repaint_delay
            .is_zero());

        // Halfway through 320 ms -> cubic ease-out is 87.5% of the way.
        let out2 = run_at(&ctx, 1.0 + (dur as f64) * 0.5, |ui| {
            val = animate_u64(ui.ctx(), id, end_bytes, dur);
        });
        let expected_mid = start_bytes + (gained_bytes as f64 * 0.875).round() as u64;
        assert!(
            val.abs_diff(expected_mid) <= 1024,
            "expected ~{expected_mid}, got {val}"
        );
        assert!(out2.viewport_output[&egui::ViewportId::ROOT]
            .repaint_delay
            .is_zero());

        // After 320 ms -> exact terminal u64 value and zero idle repaints.
        let _out3 = run_at(&ctx, 1.0 + (dur as f64) + 0.05, |ui| {
            val = animate_u64(ui.ctx(), id, end_bytes, dur);
        });
        assert_eq!(val, end_bytes);
        let out4 = run_at(&ctx, 1.0 + (dur as f64) + 0.10, |ui| {
            val = animate_u64(ui.ctx(), id, end_bytes, dur);
        });
        assert_eq!(val, end_bytes);
        assert_eq!(
            out4.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
            std::time::Duration::MAX
        );

        // Reduced motion / snap (duration == 0.0) snaps in one frame without repaint.
        let snap_target: u64 = 123_456_789_012;
        let out5 = run_at(&ctx, 2.0, |ui| {
            val = animate_u64(ui.ctx(), id, snap_target, 0.0);
        });
        assert_eq!(val, snap_target);
        assert_eq!(
            out5.viewport_output[&egui::ViewportId::ROOT].repaint_delay,
            std::time::Duration::MAX
        );
    }
}
