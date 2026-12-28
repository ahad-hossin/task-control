//! The stutter check: one line above the drivers, and the answer in the same place.

use super::*;
use crate::stutter::{self, State, SECS};

/// The numbers of its widgets.
pub(super) const IDS: std::ops::Range<u32> = super::IDS + 0x70..super::IDS + 0x80;
const GO: u32 = IDS.start;
const STOP: u32 = GO + 1;
const HIDE: u32 = GO + 2;
const TITLE: u32 = GO + 3;
const BAR: u32 = GO + 4;
/// Plus the number of the line.
const MORE: u32 = GO + 5;
const LINES: usize = 5;

/// What is said: title, more lines, and the button.
fn words(state: &State, now: i64) -> (String, Vec<String>, (u32, &'static str)) {
    match state {
        State::Idle => (
            t!("Does the PC stutter? Find the driver.").into(),
            Vec::new(),
            (GO, t!("Watch for 30 seconds")),
        ),
        State::Running { since } => {
            let left = (i64::from(SECS) - (now - since)).clamp(0, SECS.into());
            let title = match left {
                0 => t!("Adding up\u{2026}").into(),
                n => tn!(
                    n,
                    "Watching the drivers, 1 second left",
                    "Watching the drivers, {n} seconds left"
                ),
            };
            let text = t!("Do now what makes the PC stutter. You can leave this page.");
            (title, vec![text.into()], (STOP, t!("Stop")))
        }
        State::Done(found) => {
            let mut more = found.more();
            more.truncate(LINES - 1);
            let time = fmt::axis_time(found.t, DAY);
            more.push(tf!(
                "Checked at {time}. The result is also in Events.",
                time = time
            ));
            (found.title(), more, (GO, t!("Check again")))
        }
        State::Failed(why) => (
            t!("The check did not work").into(),
            vec![why.clone()],
            (GO, t!("Try again")),
        ),
    }
}

impl System {
    /// It is about drivers, so it stands where they are.
    pub(super) fn has_check(&self) -> bool {
        self.tab == Tab::Services && self.kind == 1
    }

    /// Each second: true when it has to be drawn again.
    pub(super) fn check_changed(&self) -> bool {
        let now = lock(&self.shared.stutter);
        self.has_check() && (matches!(*now, State::Running { .. }) || *now != self.check)
    }

    pub(super) fn act_on_check(&mut self, a: u32) -> bool {
        match a {
            GO => {
                stutter::start(&self.shared);
                // The button is another one now, and keeps the focus.
                self.grab = Some(STOP);
            }
            STOP => {
                stutter::cancel(&self.shared);
                self.grab = Some(GO);
            }
            HIDE => {
                *lock(&self.shared.stutter) = State::Idle;
                self.grab = Some(GO);
            }
            _ => return false,
        }
        true
    }

    /// Returns the lower end.
    pub(super) fn draw_check(
        &mut self,
        g: &mut Gfx,
        ui: &mut Ui,
        (x, y, w): (f32, f32, f32),
        t: &Theme,
    ) -> f32 {
        self.check = lock(&self.shared.stutter).clone();
        let running = matches!(self.check, State::Running { .. });
        // It has ended by itself: the focus goes to what is there now instead of "Stop".
        if !running && ui.focus == Some(STOP) {
            ui.focus = Some(GO);
        }
        let (title, more, (id, label)) = words(&self.check, unix_now());
        let mut end = x + w;
        if matches!(self.check, State::Done(_) | State::Failed(_)) {
            let at = rect(end - 28.0, y, 28.0, 28.0);
            kit::icon_button(g, ui, HIDE, at, ("close", 14.0), t!("Hide the result"), t);
            end -= 36.0;
        }
        let bw = kit::button_width(g, label);
        let at = rect(end - bw, y, bw, 28.0);
        kit::button(g, ui, id, at, label, Look::Plain, true, t);
        let room = (at.x - 16.0 - x).max(0.0);
        let size = font(14, if self.check == State::Idle { 400 } else { 500 });
        // One line stands in the middle of the button, more begin at its top.
        let h = g.paragraph(&title, (x, y), room, size, None);
        let top = y + ((28.0 - h) / 2.0).max(0.0);
        g.paragraph(&title, (x, top), room, size, Some(t.text));
        ui.add(Widget::new(TITLE, Role::Text, rect(x, top, room, h), title));
        let mut y = (y + 28.0).max(top + h);
        if let State::Running { since } = self.check {
            let part = (unix_now() - since) as f32 / SECS as f32;
            let line = rect(x, y + 6.0, w, 4.0);
            g.rrect(line, 2.0, Some(faded(t.text, 0.12)), edge(t));
            let done = rect(line.x, line.y, w * part.clamp(0.0, 1.0), line.h);
            g.rrect(done, 2.0, Some(t.accent), None);
            let said = format!("{:.0}%", part.clamp(0.0, 1.0) * 100.0);
            ui.add(Widget::new(
                BAR,
                Role::Image,
                line,
                tf!("Progress: {said}", said = said),
            ));
            y += 14.0;
        }
        for (i, line) in more.iter().enumerate() {
            let h = g.paragraph(line, (x, y + 4.0), w, font(13, 400), Some(t.text_secondary));
            let at = rect(x, y + 4.0, w, h);
            ui.add(Widget::new(MORE + i as u32, Role::Text, at, line.clone()));
            y += h + 4.0;
        }
        y
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{draw, filled, light, SIZE, SMALLEST};
    use super::*;
    use crate::stutter::{Driver, Found};
    use crate::ui::apps::tests::contrast;
    use crate::ui::gfx::testutil::out_dir;
    use crate::ui::theme::{resolve, Accent, Mode};

    fn driver(file: &str, maker: &str, long: u32, longest_us: u32) -> Driver {
        Driver {
            file: file.into(),
            maker: maker.into(),
            long,
            longest_us,
            ..Driver::default()
        }
    }

    fn done(drivers: Vec<Driver>, lost: u32) -> State {
        State::Done(Box::new(Found {
            t: unix_now(),
            secs: SECS,
            longest_us: drivers.first().map_or(310, |d| d.longest_us),
            drivers,
            lost,
        }))
    }

    fn states() -> Vec<(&'static str, State)> {
        let since = unix_now() - 12;
        let nvidia = driver("nvlddmkm.sys", "NVIDIA Corporation", 14, 3240);
        let ndis = driver("ndis.sys", "Microsoft Corporation", 9, 2100);
        let odd = driver("", "", 2, 1300);
        let long = "a_driver_with_a_very_long_name_that_somebody_gave_it.sys";
        let maker = "Advanced Devices and Peripherals Manufacturing Company, Limited";
        let long = driver(long, maker, 2, 1100);
        let full = "Too many programs measure Windows at the same time. Close one of them. These \
                    run now: NT Kernel Logger, Circular Kernel Context Logger, HWiNFO.";
        vec![
            ("idle", State::Idle),
            ("running", State::Running { since }),
            ("clean", done(vec![], 0)),
            ("one", done(vec![nvidia.clone()], 0)),
            ("many", done(vec![ndis, odd, long], 40)),
            ("failed", State::Failed(full.into())),
        ]
    }

    fn drivers(state: State) -> System {
        let mut p = filled(Tab::Services);
        p.kind = 1;
        p.relist();
        *lock(&p.shared.stutter) = state;
        p
    }

    #[test]
    fn it_stands_with_the_drivers_only() {
        let mut p = drivers(State::Idle);
        let (_, ui) = draw(&mut p, SIZE, 100, &light());
        assert_eq!(ui.get(GO).unwrap().name, "Watch for 30 seconds");
        for (tab, kind) in [(Tab::Services, 0), (Tab::Startup, 1), (Tab::Disks, 1)] {
            let mut p = filled(tab);
            p.kind = kind;
            let (_, ui) = draw(&mut p, SIZE, 100, &light());
            assert!(ui.get(GO).is_none() && ui.get(TITLE).is_none());
            *lock(&p.shared.stutter) = State::Running { since: 0 };
            assert!(!p.check_changed(), "nothing to draw there");
        }
    }

    #[test]
    fn every_state_fits_and_says_what_can_be_done() {
        for size in [SIZE, SMALLEST] {
            for (name, state) in states() {
                let mut p = drivers(state);
                assert_eq!(p.check_changed(), name != "idle");
                let (_, ui) = draw(&mut p, size, 100, &light());
                assert_eq!(p.check_changed(), name == "running", "{name}");
                assert!(!ui.get(TITLE).unwrap().name.is_empty());
                let id = if name == "running" { STOP } else { GO };
                assert!(ui.get(id).unwrap().focusable(), "{name}");
                let hide = ["clean", "one", "many", "failed"].contains(&name);
                assert_eq!(ui.get(HIDE).is_some(), hide, "{name}");
                // The list is still there.
                assert!(p.list.h > 100.0, "{name}: {}", p.list.h);
            }
        }
    }

    #[test]
    fn stop_and_hide_lead_back_to_the_question() {
        for (state, button) in [
            (State::Running { since: unix_now() }, STOP),
            (done(vec![], 0), HIDE),
        ] {
            let mut p = drivers(state);
            assert!(p.on_event(&Event::Action(button)));
            assert_eq!(*lock(&p.shared.stutter), State::Idle);
            let (_, ui) = draw(&mut p, SIZE, 100, &light());
            assert_eq!(ui.focus, Some(GO));
        }
        // It ends by itself while "Stop" has the focus.
        let mut p = drivers(done(vec![], 0));
        p.grab = Some(STOP);
        let (_, ui) = draw(&mut p, SIZE, 100, &light());
        assert_eq!(ui.focus, Some(GO));
    }

    #[test]
    fn the_time_left_is_never_below_zero() {
        let title = |ago: i64| words(&State::Running { since: 1000 }, 1000 + ago).0;
        assert!(title(0).contains("30 seconds left"));
        assert!(title(29).contains("1 second left"));
        assert_eq!(title(30), "Adding up\u{2026}");
        assert_eq!(title(500), "Adding up\u{2026}");
        assert!(title(-5).contains("30 seconds left"), "the clock was set");
    }

    #[test]
    #[ignore = "writes pictures to the temp folder"]
    fn stutter_visual() {
        let dark = resolve(Mode::Dark, Accent::Teal);
        for (theme, t) in [("light", light()), ("dark", dark), ("contrast", contrast())] {
            for (name, state) in states() {
                let mut p = drivers(state);
                let looks = [
                    ("", SIZE, 100),
                    ("-small", SMALLEST, 100),
                    ("-150", SIZE, 150),
                ];
                for (look, size, zoom) in looks {
                    let path = out_dir().join(format!("stutter-{theme}-{name}{look}.bmp"));
                    draw(&mut p, size, zoom, &t).0.save_bmp(&path);
                }
            }
        }
        println!("{}", out_dir().display());
    }
}
