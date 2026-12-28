//! What Monitor shows above everything else while the PC is overloaded: the app that is the cause,
//! with "End", and that names and icons wait, unless the user wants them all the same.

use std::sync::atomic::Ordering::Relaxed;

use crate::apps::COMPRESSED;
use crate::lang;
use crate::model::Measure;
use crate::recorder::{lock, Shared};
use crate::steady::{self, Cause};
use crate::ui::actions::{why_not, Verb};
use crate::ui::dialog::Look;
use crate::ui::gfx::{Align, Font, Gfx, Rect};
use crate::ui::kit::{self, edge, font, rect};
use crate::ui::list;
use crate::ui::parts::{self, MARGIN};
use crate::ui::screens::Cmd;
use crate::ui::theme::Theme;
use crate::ui::timebar::{app_text, app_value};
use crate::ui::widgets::{Role, Ui, Widget};

/// What is measured never waits.
const WAITS: &str = n!("PC overloaded. Recording goes on, new icons wait.");
const ALL: &str = n!("PC overloaded. Everything is recorded in full.");
const H: f32 = 60.0;
/// Height of the strip with the space below it. More where its text needs a second line.
const STEP: f32 = 68.0;
const LINE_FONT: Font = font(12, 400);
/// Its widgets, in the numbers of Monitor.
const LINE: u32 = 0x106;
const NAME: u32 = 0x107;
pub const END: u32 = 0x108;
/// "Keep full details", until it is clicked. Settings takes it back.
pub const FULL: u32 = 0x10F;

/// The app that takes most of what is missing.
#[derive(Clone, PartialEq, Debug)]
struct Culprit {
    cause: Cause,
    app: u32,
    name: String,
    /// "uses 87% of the processor"
    does: String,
    /// It may be ended.
    end: bool,
}

#[derive(Default)]
pub struct State(Option<Culprit>);

impl State {
    /// For a click on "End". It means the app that was drawn.
    pub fn end(&self) -> Option<Cmd> {
        let c = self.0.as_ref().filter(|c| c.end)?;
        Some(Cmd::Act(c.app, Verb::Kill))
    }

    /// Draws the strip at the top of `r`, and returns how much of it that takes: 0 as long as all is
    /// well.
    pub fn draw(&mut self, shared: &Shared, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) -> f32 {
        let Some(cause) = shared.steady.cause() else {
            self.0 = None;
            return 0.0;
        };
        // Whoever is about to click ends what is written there, not what comes a moment later.
        let held = ui.hot == Some(END) || ui.focus == Some(END) || ui.down == Some(END);
        let last = self.0.as_ref().filter(|c| c.cause == cause);
        self.0 = find(shared, cause, last.map(|c| c.app), held);

        let ends = self.0.as_ref().is_some_and(|c| c.end);
        let waits = !shared.steady.full.load(Relaxed);
        let text = lang::get(if waits { WAITS } else { ALL });
        // The ground first, as high as what is left of the buttons.
        let mut room = r.w - 2.0 * MARGIN - 32.0;
        for (_, label) in [(ends, t!("End", "verb")), (waits, t!("Keep full details"))]
            .into_iter()
            .filter(|b| b.0)
        {
            room -= kit::button_width(g, label) + 12.0;
        }
        let text_h = parts::lines_h(g, text, room, LINE_FONT, 18.0);
        let more = text_h - 18.0;
        let row = rect(r.x + MARGIN, r.y + 8.0, r.w - 2.0 * MARGIN, H + more);
        g.rrect(row, 8.0, Some(t.unread_row), edge(t));
        let left = row.x + 16.0;
        let mut end = row.x + row.w - 16.0;
        let button_y = row.y + (row.h - 30.0) / 2.0;
        if ends {
            let w = kit::button_width(g, t!("End", "verb"));
            end -= w;
            let at = rect(end, button_y, w, 30.0);
            kit::button(g, ui, END, at, t!("End", "verb"), Look::Main, true, t);
            let name = self.0.as_ref().map_or("", |c| &c.name);
            if let Some(widget) = ui.widgets.last_mut() {
                widget.name = tf!("End: {name}", name = name);
            }
            end -= 12.0;
        }
        if waits {
            let label = t!("Keep full details");
            let w = kit::button_width(g, label);
            end -= w;
            let at = rect(end, button_y, w, 30.0);
            kit::button(g, ui, FULL, at, label, Look::Plain, true, t);
            end -= 12.0;
        }
        let line = |y: f32, h: f32| rect(left, row.y + y, (end - left).max(0.0), h);
        let (who, does) = match &self.0 {
            Some(c) => (c.name.as_str(), c.does.as_str()),
            None => (t!("The cause is not known yet"), ""),
        };
        let (at, big) = (line(9.0, 22.0), font(15, 600));
        let w = g.text_width(who, big).ceil() + 1.0;
        let rest = g.text_width(does, font(13, 400)).ceil() + 9.0;
        // A long name is cut, not what the app does.
        let w = w.min((at.w - rest).max(60.0));
        g.text(who, rect(at.x, at.y, w, at.h), big, t.text, Align::Left);
        let x = at.x + w + 8.0;
        let room = rect(x, at.y, (at.x + at.w - x).max(0.0), at.h);
        g.text(does, room, font(13, 400), t.text, Align::Left);
        ui.add(Widget::new(NAME, Role::Text, at, format!("{who} {does}")));
        let at = line(32.0, text_h);
        parts::lines(g, text, at, LINE_FONT, t.text_secondary);
        ui.add(Widget::new(LINE, Role::Text, at, text));
        STEP + more
    }
}

/// For a click on "Keep full details".
pub fn keep_full(shared: &Shared) {
    shared.steady.full.store(true, Relaxed);
    list::store(shared, steady::FULL, "1");
}

fn find(shared: &Shared, cause: Cause, last: Option<u32>, held: bool) -> Option<Culprit> {
    let measure = match cause {
        Cause::Cpu => Measure::Cpu,
        Cause::Memory => Measure::Mem,
        Cause::Disk => Measure::Disk,
    };
    let mut all: Vec<(u32, u64)> = {
        let live = lock(&shared.live);
        let n = live.ring.back().map_or(1, |r| r.sys.n);
        let of = |e: &crate::model::Entry| (e.id, app_value(e, measure, n));
        live.now.iter().map(of).filter(|a| a.1 > 0).collect()
    };
    all.sort_by_key(|a| std::cmp::Reverse(a.1));
    let value = |app: u32| all.iter().find(|a| a.0 == app).map(|a| a.1);
    // Memory that Windows has packed belongs to the apps it is from.
    let real = |app: &u32| {
        let apps = lock(&shared.apps);
        apps.meta(*app).is_some_and(|m| m.path != COMPRESSED)
    };
    let ends = |app: u32| why_not(shared, app, Verb::Kill).is_none();
    // What can be ended is worth more to know than a part of Windows that uses a little more.
    let top = all.iter().take(8).filter(|a| real(&a.0));
    let top = top.max_by_key(|a| if ends(a.0) { a.1 } else { a.1 / 2 });
    let top = *top?;
    // The one that is shown stays unless another is clearly worse.
    let stays = |v: u64| held || v.saturating_mul(3) >= top.1.saturating_mul(2);
    let kept = last.and_then(|app| value(app).filter(|v| stays(*v)).map(|v| (app, v)));
    let (app, v) = kept.unwrap_or(top);
    let text = app_text(measure, v);
    let does = match cause {
        Cause::Cpu => tf!("uses {text} of the processor", text = text),
        Cause::Memory => tf!("uses {text} of memory", text = text),
        Cause::Disk => tf!("reads and writes {text}", text = text),
    };
    let name = lock(&shared.apps).meta(app).map(|m| m.name.clone())?;
    Some(Culprit {
        cause,
        app,
        name,
        does,
        end: ends(app),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{A_CPU, A_DISK_R, A_MEM};
    use crate::ui::gallery::{desk, APPS};

    fn app(name: &str) -> u32 {
        APPS.iter().position(|a| a.0 == name).unwrap() as u32 + 1
    }

    #[test]
    fn the_cause_is_what_can_be_ended_and_stays_put() {
        let shared = desk(true);
        let set = |name: &str, field: usize, v: u64| {
            let mut live = lock(&shared.live);
            let e = live.now.iter_mut().find(|e| e.id == app(name)).unwrap();
            e.v[field] = v;
        };
        let look = |cause, last: Option<&str>, held| {
            let c = find(&shared, cause, last.map(app), held).unwrap();
            (c.name, c.does, c.end)
        };
        set("Video Editor", A_CPU, 5230);
        let (name, does, end) = look(Cause::Cpu, None, false);
        assert_eq!((&*name, end), ("Video Editor", true));
        assert!(
            does.starts_with("uses 52") && does.ends_with("% of the processor"),
            "{does}"
        );
        // Part of Windows, and a little more: what can be ended is said. Far more: the truth is.
        set("System", A_CPU, 7000);
        assert_eq!(look(Cause::Cpu, None, false).0, "Video Editor");
        set("Video Editor", A_CPU, 900);
        let (name, _, end) = look(Cause::Cpu, None, false);
        assert_eq!((&*name, end), ("System", false));
        set("System", A_CPU, 0);
        set("Video Editor", A_CPU, 5230);
        // It does not go back and forth between two that are alike.
        set("Chatter", A_CPU, 6000);
        assert_eq!(
            look(Cause::Cpu, Some("Video Editor"), false).0,
            "Video Editor"
        );
        assert_eq!(look(Cause::Cpu, None, false).0, "Chatter");
        // Clearly worse, but the pointer is on the button.
        set("Chatter", A_CPU, 9900);
        assert_eq!(look(Cause::Cpu, Some("Video Editor"), false).0, "Chatter");
        assert_eq!(
            look(Cause::Cpu, Some("Video Editor"), true).0,
            "Video Editor"
        );

        set("Memory Compression", A_MEM, 20 << 20);
        set("Video Editor", A_MEM, 12 << 20);
        let (name, does, _) = look(Cause::Memory, None, false);
        assert_eq!((&*name, &*does), ("Video Editor", "uses 12 GB of memory"));
        set("Backup", A_DISK_R, 90 << 20);
        let (name, does, _) = look(Cause::Disk, None, false);
        assert_eq!(name, "Backup");
        assert!(
            does.starts_with("reads and writes") && does.ends_with("/s"),
            "{does}"
        );
    }

    #[test]
    #[ignore = "writes pictures to the temp folder"]
    fn overload_visual() {
        use crate::ui::gallery::{frame, themes, DEFAULT, SMALLEST};
        use crate::ui::monitor::Monitor;
        use crate::ui::screens::Page;
        for (theme, t) in themes() {
            let shared = desk(true);
            shared.steady.set(Some(Cause::Cpu));
            let mut m = Monitor::new(shared.clone());
            m.on_event(&crate::ui::widgets::Event::Tick);
            let name = format!("overload-{theme}");
            frame(&name, Page::Monitor, &mut m, None, DEFAULT, 100, &t);
            shared.steady.set(Some(Cause::Memory));
            let name = format!("overload-small-{theme}");
            frame(&name, Page::Monitor, &mut m, None, SMALLEST, 100, &t);
            m.on_event(&crate::ui::widgets::Event::Action(FULL));
            assert!(shared.steady.overloaded() && !shared.steady.waits());
            let name = format!("overload-full-{theme}");
            frame(&name, Page::Monitor, &mut m, None, DEFAULT, 100, &t);
        }
    }
}
