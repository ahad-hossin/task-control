//! Keeps the frames of a movement in step with the screen, without ever waiting for it for long.
//!
//! `DwmFlush` waits for the compositor, which can hang with the graphics driver. So a thread of its
//! own waits, and the window thread only so long. It ends when nothing has moved for a while.

use std::cell::RefCell;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

/// Far more than two refreshes of any screen.
const MOST: Duration = Duration::from_millis(100);
const IDLE: Duration = Duration::from_secs(2);
/// After a wait that took too long, movements do not ask the compositor for this long.
const REST: Duration = Duration::from_secs(5);

struct Pace {
    ask: Sender<Duration>,
    done: Receiver<()>,
}

#[derive(Default)]
struct Kept(Option<Pace>, Option<Instant>);

thread_local! {
    static PACE: RefCell<Kept> = RefCell::default();
}

/// Has `wait` run elsewhere with `drawing`, and returns when it has, or after `MOST`.
pub fn in_step(drawing: Duration, wait: fn(Duration)) {
    PACE.with_borrow_mut(|Kept(pace, stuck)| {
        if stuck.is_some_and(|at| at.elapsed() < REST) {
            return std::thread::sleep(Duration::from_millis(16));
        }
        *stuck = None;
        if pace.as_ref().is_none_or(|p| p.ask.send(drawing).is_err()) {
            *pace = start(wait);
            let asked = pace.as_ref().is_some_and(|p| p.ask.send(drawing).is_ok());
            if !asked {
                return std::thread::sleep(Duration::from_millis(16));
            }
        }
        if pace
            .as_ref()
            .is_some_and(|p| p.done.recv_timeout(MOST).is_err())
        {
            // Left behind; it ends when it gets its answer.
            (*pace, *stuck) = (None, Some(Instant::now()));
        }
    });
}

fn start(wait: fn(Duration)) -> Option<Pace> {
    let (ask, asked) = channel();
    let (tx, done) = channel();
    let run = move || {
        crate::sample::go_first();
        while let Ok(drawing) = asked.recv_timeout(IDLE) {
            wait(drawing);
            if tx.send(()).is_err() {
                return;
            }
        }
    };
    let thread = std::thread::Builder::new().name("pace".into());
    thread.spawn(run).ok().map(|_| Pace { ask, done })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_compositor_that_hangs_costs_one_short_wait() {
        let begun = Instant::now();
        in_step(Duration::ZERO, |_| {});
        assert!(begun.elapsed() < MOST);
        PACE.set(Kept::default());
        let hangs = |_| std::thread::sleep(Duration::from_secs(3));
        for _ in 0..5 {
            in_step(Duration::ZERO, hangs);
        }
        let took = begun.elapsed();
        assert!((MOST..Duration::from_secs(1)).contains(&took), "{took:?}");
    }
}
