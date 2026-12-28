//! Springs for what moves. `Spring`, `Animated` and the tokens are ported from the motion crate
//! of Smooth, MIT: Copyright (c) 2026 Smooth contributors, see assets/motion/LICENSE.txt.
//!
//! Motion is off until the window turns it on, so tests see every value at its end.

use std::cell::Cell;
use std::time::Instant;

/// A mass-1 spring. `omega` is the undamped angular frequency in rad/s, `zeta` the damping ratio,
/// at most 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spring {
    pub omega: f32,
    pub zeta: f32,
}

const fn spring(omega: f32, zeta: f32) -> Spring {
    Spring { omega, zeta }
}

/// A panel coming in: nearly there after 150 ms.
pub const PANEL: Spring = spring(24.0, 0.86);
/// Going away, and scrolling: never past the end.
pub const RETREAT: Spring = spring(27.0, 1.0);
/// The mark of what is chosen.
pub const FOLLOW: Spring = spring(22.0, 0.82);
/// Hover, press, and what appears in front.
pub const FEEDBACK: Spring = spring(32.0, 1.0);

impl Spring {
    /// Position and velocity `t` seconds after starting at `x0` with velocity `v0`.
    fn sample(&self, x0: f32, v0: f32, target: f32, t: f32) -> (f32, f32) {
        let (w, z, d) = (self.omega, self.zeta, x0 - target);
        if t <= 0.0 {
            return (x0, v0);
        }
        if z > 0.999 {
            let c = v0 + w * d;
            let e = (-w * t).exp();
            return (target + (d + c * t) * e, (c - w * (d + c * t)) * e);
        }
        let wd = w * (1.0 - z * z).sqrt();
        let e = (-z * w * t).exp();
        let b = (v0 + z * w * d) / wd;
        let (s, c) = (wd * t).sin_cos();
        let x = e * (d * c + b * s);
        (target + x, -z * w * x + e * wd * (b * c - d * s))
    }
}

thread_local! {
    static ON: Cell<bool> = const { Cell::new(false) };
    static MOVING: Cell<bool> = const { Cell::new(false) };
    #[cfg(test)]
    static STILL: Cell<bool> = const { Cell::new(false) };
    #[cfg(test)]
    static CLOCK: Cell<Option<Instant>> = const { Cell::new(None) };
}

fn now() -> Instant {
    #[cfg(test)]
    if let Some(t) = CLOCK.get() {
        return t;
    }
    Instant::now()
}

/// From here on it is `t` for all springs of this thread: a film takes longer to draw than to watch.
#[cfg(test)]
pub fn set_clock(t: Instant) {
    CLOCK.set(Some(t));
}

/// For a test that opens and closes things hundreds of times.
#[cfg(test)]
pub fn hold_still() {
    STILL.set(true);
}

/// Off when Windows' animations are off and in a remote session.
pub fn set_on(on: bool) {
    #[cfg(test)]
    let on = on && !STILL.get();
    ON.set(on);
}

pub fn on() -> bool {
    ON.get()
}

/// Starts a frame: forgets what was moving.
pub fn frame() {
    MOVING.set(false);
}

/// Something read since `frame` is still on its way, so another frame is due.
pub fn moving() -> bool {
    MOVING.get()
}

/// A value on a spring. A new target starts from the position and velocity it has.
#[derive(Clone, Copy, Debug)]
pub struct Animated {
    spring: Spring,
    from: f32,
    velocity: f32,
    target: f32,
    start: Instant,
    instant: bool,
}

impl Default for Animated {
    fn default() -> Self {
        Animated::new(0.0)
    }
}

impl Animated {
    pub fn new(value: f32) -> Self {
        Self {
            spring: FEEDBACK,
            from: value,
            velocity: 0.0,
            target: value,
            start: now(),
            instant: true,
        }
    }

    pub fn target(&self) -> f32 {
        self.target
    }

    /// Position and velocity, without asking for another frame.
    fn at(&self, now: Instant) -> (f32, f32) {
        if self.instant {
            return (self.target, 0.0);
        }
        let t = now.saturating_duration_since(self.start).as_secs_f32();
        let (x, v) = self.spring.sample(self.from, self.velocity, self.target, t);
        // There when what is left cannot be seen: a thousandth of the way.
        let near = (self.from - self.target).abs().clamp(1.0, 500.0) * 0.001;
        if (x - self.target).abs() <= near && v.abs() <= near * self.spring.omega {
            (self.target, 0.0)
        } else {
            (x, v)
        }
    }

    /// Where it is now, for a frame that shows it.
    pub fn value(&mut self) -> f32 {
        let x = self.at(now()).0;
        if x == self.target {
            self.instant = true;
        } else {
            MOVING.set(true);
        }
        x
    }

    pub fn set(&mut self, value: f32) {
        (self.target, self.instant) = (value, true);
    }

    /// Heads for `target`, keeping position and velocity. At once when motion is off.
    pub fn go(&mut self, target: f32, spring: Spring) {
        if !on() {
            return self.set(target);
        }
        let now = now();
        let (x, v) = self.at(now);
        *self = Self {
            spring,
            from: x,
            velocity: v,
            target,
            start: now,
            instant: x == target && v == 0.0,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn interrupted_motion_goes_on_and_ends() {
        let mut a = Animated::new(0.0);
        set_on(true);
        a.go(500.0, PANEL);
        let soon = a.start + Duration::from_millis(80);
        let (x, v) = a.at(soon);
        assert!(x > 0.0 && x < 500.0 && v > 0.0);
        // Turned back: same place and speed at the turn.
        let back = Animated {
            from: x,
            velocity: v,
            target: 0.0,
            start: soon,
            spring: RETREAT,
            instant: false,
        };
        assert_eq!(back.at(soon), (x, v));
        assert_eq!(back.at(soon + Duration::from_secs(2)), (0.0, 0.0));
        frame();
        assert!(a.value() < 500.0 && moving());
        set_on(false);
        a.go(7.0, PANEL);
        frame();
        assert_eq!(a.value(), 7.0);
        assert!(!moving());
    }
}
