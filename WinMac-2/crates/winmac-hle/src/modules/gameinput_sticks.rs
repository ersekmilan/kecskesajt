//! Radial response for each physical stick during gameplay. Scaling the
//! magnitude preserves direction, including diagonals beyond the unit circle.
//! Menus and wheels need full travel for selection. Keyboard and mouse
//! emulation is merged after shaping.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

use crate::settings::options::Stick;

use super::PadState;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Response {
    sensitivity: f32,
    quadratic: bool,
}

impl Response {
    /// The stick as it comes.
    const PLAIN: Self = Self { sensitivity: 1.0, quadratic: false };

    /// A stick at (`x`, `y`) through this response. Most pads reach past a
    /// distance of 1 on the diagonals: that distance is then the full push, so
    /// the plain curve and the quadratic one agree there too.
    fn shape(self, x: f32, y: f32) -> (f32, f32) {
        if self == Self::PLAIN {
            return (x, y);
        }
        let reach = x.hypot(y);
        if reach == 0.0 || !reach.is_finite() {
            return (x, y);
        }
        let pushed = reach.min(1.0);
        let eased = if self.quadratic { pushed * pushed } else { pushed };
        let scale = (eased * self.sensitivity).min(1.0) / pushed;
        (x * scale, y * scale)
    }
}

/// One stick's settings as the menu leaves them.
struct Setting {
    percent: AtomicU32,
    quadratic: AtomicBool,
}

impl Setting {
    const fn new() -> Self {
        Self { percent: AtomicU32::new(100), quadratic: AtomicBool::new(false) }
    }

    fn set_sensitivity(&self, factor: f64) {
        self.percent.store((factor * 100.0).round() as u32, Relaxed);
    }

    fn response(&self) -> Response {
        Response { sensitivity: self.percent.load(Relaxed) as f32 / 100.0, quadratic: self.quadratic.load(Relaxed) }
    }
}

static LEFT: Setting = Setting::new();
static RIGHT: Setting = Setting::new();

fn setting(stick: Stick) -> &'static Setting {
    match stick {
        Stick::Left => &LEFT,
        Stick::Right => &RIGHT,
    }
}

/// How strong `stick` is; 1 leaves it as it comes.
pub(crate) fn set_sensitivity(stick: Stick, factor: f64) {
    setting(stick).set_sensitivity(factor);
}

/// Whether `stick` moves less near its rest.
pub(crate) fn set_quadratic(stick: Stick, on: bool) {
    setting(stick).quadratic.store(on, Relaxed);
}

/// Shape the physical pad sticks during gameplay.
pub(super) fn shape_pad(mut pad: PadState, gameplay: impl FnOnce() -> bool) -> PadState {
    let (left, right) = (LEFT.response(), RIGHT.response());
    if (left, right) == (Response::PLAIN, Response::PLAIN) || !gameplay() {
        return pad;
    }
    (pad.left_x, pad.left_y) = left.shape(pad.left_x, pad.left_y);
    (pad.right_x, pad.right_y) = right.shape(pad.right_x, pad.right_y);
    pad
}

#[cfg(test)]
mod tests {
    use super::*;

    const QUADRATIC: Response = Response { quadratic: true, ..Response::PLAIN };

    fn strong(sensitivity: f32) -> Response {
        Response { sensitivity, ..Response::PLAIN }
    }

    fn near(a: (f32, f32), b: (f32, f32)) {
        assert!((a.0 - b.0).abs() < 1e-5 && (a.1 - b.1).abs() < 1e-5, "{a:?} {b:?}");
    }

    #[test]
    fn the_defaults_pass_every_reading_through_unchanged() {
        assert_eq!(Setting::new().response(), Response::PLAIN);
        for (x, y) in [(0.0, 0.0), (0.013, -0.2), (1.0, 1.0), (-0.7071, 0.7072), (f32::NAN, 0.1)] {
            let (a, b) = Response::PLAIN.shape(x, y);
            assert_eq!((a.to_bits(), b.to_bits()), (x.to_bits(), y.to_bits()));
        }
    }

    #[test]
    fn the_quadratic_curve_eases_small_moves_and_keeps_the_full_push() {
        near(QUADRATIC.shape(0.5, 0.0), (0.25, 0.0));
        near(QUADRATIC.shape(0.0, -0.1), (0.0, -0.01));
        near(QUADRATIC.shape(-1.0, 0.0), (-1.0, 0.0));
        near(QUADRATIC.shape(0.9, 0.9), (0.9, 0.9));
        assert_eq!(QUADRATIC.shape(0.0, 0.0), (0.0, 0.0));
    }

    #[test]
    fn sensitivity_scales_the_push_and_stops_at_the_sticks_own_reach() {
        near(strong(0.5).shape(1.0, 0.0), (0.5, 0.0));
        near(strong(1.5).shape(0.4, 0.2), (0.6, 0.3));
        near(strong(2.0).shape(0.8, 0.0), (1.0, 0.0));
        near(strong(2.0).shape(0.9, -0.9), (0.9, -0.9));
        near(Response { sensitivity: 2.0, quadratic: true }.shape(0.5, 0.0), (0.5, 0.0));
    }

    #[test]
    fn every_response_keeps_direction_order_and_range() {
        let offered = crate::settings::options::SETTINGS
            .iter()
            .find(|d| d.key == "left_stick_sensitivity")
            .unwrap();
        for quadratic in [false, true] {
            for sensitivity in offered.choices.iter().map(|c| c.value as f32) {
                let r = Response { sensitivity, quadratic };
                for degrees in (0..360).step_by(15) {
                    let (sin, cos) = (degrees as f32).to_radians().sin_cos();
                    let most = 1.0 / sin.abs().max(cos.abs());
                    let mut last = 0.0;
                    for step in 0..=100 {
                        let reach = most * step as f32 / 100.0;
                        let (x, y) = r.shape(cos * reach, sin * reach);
                        assert!(x.abs() <= 1.0001 && y.abs() <= 1.0001, "{r:?} {degrees} {reach}: {x} {y}");
                        assert!((x * sin - y * cos).abs() < 1e-4, "{r:?} turned at {degrees}");
                        let out = x * cos + y * sin;
                        assert!(out + 1e-5 >= last, "{r:?} fell back at {degrees} {reach}");
                        last = out;
                    }
                }
            }
        }
    }

    #[test]
    fn every_offered_sensitivity_is_kept_to_the_percent() {
        let s = Setting::new();
        let offered = crate::settings::options::SETTINGS
            .iter()
            .find(|d| d.key == "right_stick_sensitivity")
            .unwrap();
        for choice in offered.choices {
            s.set_sensitivity(choice.value);
            assert_eq!(format!("{}%", s.percent.load(Relaxed)), choice.text);
        }
        s.set_sensitivity(1.0);
        assert_eq!(s.response(), Response::PLAIN);
        assert!(!std::ptr::eq(setting(Stick::Left), setting(Stick::Right)));
    }
}
