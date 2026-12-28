//! The list while one disk or one graphics card is chosen: only the apps that used it in the shown
//! time, with their use of it. The rows, the search and the open row are those of `list.rs`.
//!
//! In the 5 minutes of the live view the values are those of now, and an app stays for as long as
//! those 5 minutes have use of it. For a longer time the values are its sums, or the average for a
//! graphics card. For a pinned moment they are those of the moment.

use std::collections::{HashMap, HashSet};

use crate::lang;
use crate::model::*;
use crate::pack;
use crate::recorder::lock;
use crate::ui::fmt;
use crate::ui::gfx::{Align, Gfx, Rect};
use crate::ui::kit::rect;
use crate::ui::monitor::{without_middle, Monitor, View};
use crate::ui::parts::{self, LABEL, SMALL};
use crate::ui::theme::Theme;
use crate::ui::timebar::{app_value, Range};
use crate::ui::widgets::{Role, Ui, Widget};

use super::{is_sum, HEADLINE, RING_SECS, SHOW_ALL};

/// Height of the line above the list, with the gap below it.
const ROOM: f32 = 32.0;

/// The device the list is about. `None` also on the Temp tab: an app has no temperature.
pub fn device(view: &View) -> Option<u32> {
    let has = matches!(view.measure, Measure::Disk | Measure::Gpu);
    view.device.filter(|_| has)
}

/// What the list needs above it.
pub fn room(view: &View) -> f32 {
    device(view).map_or(0.0, |_| ROOM)
}

/// What apps did with the chosen device, from `Row::by_dev`, as entries for `app_value`, and the
/// seconds that is over. App 0 is what could not be assigned. `None`: not known.
pub fn apps(by_dev: &[u8], view: &View) -> Option<(Vec<Entry>, u32)> {
    let d = pack::use_of(by_dev, device(view)?)?;
    let entry = |&(id, a, b): &(u32, u64, u64)| match view.measure {
        Measure::Gpu => entry(id, &[(A_GPU, a / u64::from(d.secs))]),
        _ => entry(id, &[(A_DISK_R, a), (A_DISK_W, b)]),
    };
    Some((d.apps.iter().map(entry).collect(), d.secs))
}

fn entry(id: u32, fields: &[(usize, u64)]) -> Entry {
    let mut e = Entry {
        id,
        ..Entry::default()
    };
    for &(i, v) in fields {
        (e.v[i], e.mask) = (v, e.mask | 1 << i);
    }
    e
}

/// What there is to say about the values.
#[derive(Default)]
pub struct Own {
    /// Something is known of the shown time.
    known: bool,
    /// The values of now are missing.
    pub no_now: bool,
    /// The values are sums of the shown time: for a disk bytes, not bytes per second.
    pub sums: bool,
    /// What could not be assigned to an app, in the unit of the rows.
    pub lost: u64,
    busy: bool,
}

/// Takes `lost` out of the list, and adds how many processes each app has now.
fn split(mut all: Vec<Entry>, measure: Measure, secs: u32, procs: &[Entry]) -> (Vec<Entry>, u64) {
    let lost = all.iter().find(|e| e.id == 0);
    let lost = lost.map_or(0, |e| app_value(e, measure, secs));
    all.retain(|e| e.id != 0);
    let procs: HashMap<u32, u64> = procs.iter().map(|e| (e.id, e.v[A_PROCS])).collect();
    for e in &mut all {
        e.v[A_PROCS] = procs.get(&e.id).copied().unwrap_or(0);
        e.mask |= 1 << A_PROCS;
    }
    (all, lost)
}

/// The apps of a pinned moment, from its row and its complete app list.
pub(super) fn of_moment(view: &View, row: &Row, all: &[Entry]) -> (Vec<Entry>, u32, Own) {
    let found = apps(&row.by_dev, view);
    let known = found.is_some();
    let (mine, secs) = found.unwrap_or_default();
    let (mine, lost) = split(mine, view.measure, secs, all);
    let own = Own {
        known,
        lost,
        ..Own::default()
    };
    (mine, secs, own)
}

/// Makes the list about the chosen device, if there is one and no moment is pinned.
pub(super) fn take_now(m: &mut Monitor) {
    let view = m.view;
    if device(&view).is_none() {
        m.list.own = None;
        return;
    }
    if view.pinned.is_some() {
        return;
    }
    let short = matches!(view.range, Range::Live(secs) if secs <= RING_SECS);
    let (now, procs, busy) = {
        let live = lock(&m.shared.live);
        let now = live.ring.back().and_then(|r| apps(&r.by_dev, &view));
        (now, live.now.clone(), live.unknown.disks_busy)
    };
    let s = &mut m.list;
    let secs: u32 = s.minis.columns.iter().map(|c| c.1).sum();
    let sums = s.minis.apps.iter().map(|(id, a)| (*id, a.sums.iter()));
    let sums = sums.map(|(id, a)| (id, a.map(|v| f64::from(*v)).sum::<f64>()));
    let used: HashMap<u32, f64> = sums.filter(|a| a.1 > 0.0).collect();
    let no_now = short && now.is_none();
    let (all, over) = if short {
        let (mut all, over) = now.unwrap_or_default();
        let there: HashSet<u32> = all.iter().map(|e| e.id).collect();
        let rest = used.keys().filter(|id| !there.contains(id));
        all.extend(rest.map(|id| entry(*id, &[])));
        (all, over.max(1))
    } else {
        let one = |(&id, &sum): (&u32, &f64)| match view.measure {
            Measure::Gpu => entry(id, &[(A_GPU, (sum / f64::from(secs.max(1))) as u64)]),
            _ => entry(id, &[(A_DISK_R, sum as u64)]),
        };
        (used.iter().map(one).collect(), 1)
    };
    let (all, lost) = split(all, view.measure, over, &procs);
    s.snap.at = None;
    s.snap.apps = all;
    s.snap.secs = over;
    s.snap.running = procs.iter().map(|e| e.id).collect();
    s.own = Some(Own {
        known: secs > 0,
        no_now,
        sums: !short && is_sum(view.measure),
        lost,
        busy: busy && view.measure == Measure::Disk,
    });
}

/// Why there are no rows.
pub(super) fn nothing(own: &Own, view: &View) -> (&'static str, &'static str) {
    let disk = view.measure == Measure::Disk;
    let past = view.pinned.is_some() || matches!(view.range, Range::Fixed(..));
    match (own.known, disk) {
        (true, true) => (t!("No app used this disk in this time"), ""),
        (true, false) => (t!("No app used this graphics card in this time"), ""),
        _ if own.busy && !past => (lang::get(BUSY), t!("This is tried again every minute.")),
        (_, true) if past => (
            t!("Which app used this disk is not known for this time"),
            "",
        ),
        (_, true) => (
            t!("Which app uses this disk is not known now"),
            t!("Windows has not said it yet. This is tried again by itself."),
        ),
        (_, false) if past => (
            t!("Which app used this graphics card is not known for this time"),
            "",
        ),
        (_, false) => (t!("Which app uses this graphics card is not known now"), ""),
    }
}

const BUSY: &str = n!("Too much disk activity to tell the apps apart");

/// The line above the list: what it is about, and the way back.
pub(super) fn draw_head(m: &Monitor, g: &mut Gfx, ui: &mut Ui, list: Rect, t: &Theme) {
    let (view, Some(own)) = (&m.view, &m.list.own) else {
        return;
    };
    let line = rect(list.x, list.y - ROOM, list.w, 28.0);
    let past = view.pinned.is_some() || matches!(view.range, Range::Fixed(..));
    let name = m.device_name().unwrap_or(t!("this device"));
    let about = |name: &str| match past {
        true => tf!("Apps that used {name}", name = name),
        false => tf!("Apps that use {name}", name = name),
    };
    let what = about(name);
    let mut more = match (view.pinned, view.range) {
        (Some(t), _) => tf!("at {time}", time = fmt::axis_time(t, 600)),
        (None, Range::Live(secs)) if secs <= RING_SECS => t!("now or in the last 5 minutes").into(),
        _ if own.sums => t!("in all of the time shown").into(),
        _ => t!("on average in the time shown").into(),
    };
    if own.busy && !past {
        more = lang::get(BUSY).into();
    }
    let whole = m.list.whole.filter(|_| view.measure == Measure::Disk);
    let part = whole.map_or(0, |w| own.lost.saturating_mul(100) / w);
    if part > 0 {
        more = tf!("{more}, {part}% not assigned", more = more, part = part);
    }

    let text = match view.measure {
        Measure::Disk => t!("Show all disks"),
        _ => t!("Show all GPUs"),
    };
    let w = parts::plain_width(g, text);
    // Its text ends where the values do.
    let button = rect(line.x + line.w - w, line.y, w, line.h);
    parts::plain(g, ui, SHOW_ALL, button, text, None, text, t);
    let end = button.x - 8.0;
    let mut more_w = g.text_width(&more, SMALL).ceil() + 1.0;
    let whole_w = g.text_width(&what, LABEL).ceil() + 1.0;
    // Too little would be left of the name.
    let alone = end - line.x - more_w - 8.0 < whole_w.min(200.0);
    if alone {
        more_w = 0.0;
    }
    // The name gives way: it is also in the line above.
    let room = (end - line.x - more_w - 8.0).max(120.0);
    let mut short = what.clone();
    if g.text_width(&what, LABEL).ceil() + 1.0 > room {
        let rest = g.text_width(&what, LABEL) - g.text_width(name, LABEL) + 2.0;
        short = about(&without_middle(g, name, LABEL, (room - rest).max(0.0)));
    }
    let what_w = (g.text_width(&short, LABEL).ceil() + 1.0).min(room);
    let at = rect(line.x, line.y, what_w, line.h);
    g.text(&short, at, LABEL, t.text, Align::Left);
    let x = at.x + what_w + 8.0;
    if !alone {
        let at = rect(x, line.y, (end - x).max(0.0), line.h);
        g.text(&more, at, SMALL, t.text_secondary, Align::Left);
    }
    let all = rect(line.x, line.y, end - line.x, line.h);
    let said = format!("{what} {more}");
    ui.add(Widget::new(HEADLINE, Role::Text, all, said));
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{channel, Receiver};
    use std::sync::Arc;

    use super::super::{update, LIST_ROWS, SEARCH_ID};
    use super::*;
    use crate::recorder::{Query, Reply, Shared, WriterMsg};
    use crate::ui::gallery::{DEFAULT, SMALLEST};
    use crate::ui::gfx::testutil::out_dir;
    use crate::ui::monitor::tests::{open, picture, push, row, shared, T0};
    use crate::ui::theme::{resolve, Accent, Mode};
    use crate::ui::widgets::Event;

    /// The first disk, the second one, and the first card of `monitor::tests::shared`.
    const A: u32 = 1;
    const B: u32 = 2;
    const CARD: u32 = 3;

    type Uses = [(u32, u64, u64)];

    fn by_dev(all: &[(u32, u32, &Uses)]) -> Vec<u8> {
        let one = |&(dev, secs, apps): &(u32, u32, &Uses)| DevUse {
            dev,
            secs,
            apps: apps.to_vec(),
        };
        pack::encode_use(&all.iter().map(one).collect::<Vec<_>>())
    }

    /// A second in which apps 1 to 4 run and did this.
    fn second(t: i64, by_dev: Vec<u8>) -> Row {
        let apps: Vec<Entry> = (1..=4)
            .map(|id| entry(id, &[(A_DISK_R, 100 * u64::from(id)), (A_PROCS, 1)]))
            .collect();
        Row {
            apps: pack::encode(&apps, true),
            by_dev,
            ..row(t, 1000)
        }
    }

    fn pc() -> Arc<Shared> {
        let shared = shared([]);
        let mut reg = lock(&shared.apps);
        let names = ["Blender", "Steam", "System", "Discord", "OneDrive"];
        for (name, id) in names.iter().zip(1..) {
            assert_eq!(reg.intern(&format!(r"C:\Apps\{name}.exe")), id);
            reg.set_info(id, name, "Some Company");
        }
        drop(reg);
        shared
    }

    fn step(m: &mut Monitor, row: Row) {
        lock(&m.shared.live).now = pack::decode(&row.apps).unwrap().1;
        push(&m.shared, row);
        m.on_event(&Event::Tick);
        update(m);
    }

    fn choose(m: &mut Monitor, device: Option<u32>) {
        m.set_view(View { device, ..m.view });
        update(m);
    }

    /// Apps and values, as they are listed.
    fn list(m: &Monitor) -> Vec<(u32, Option<u64>)> {
        let value = |id| m.list.rows.iter().find(|r| r.app == id).unwrap().value;
        m.list.stops().map(|s| (s.1, value(s.1))).collect()
    }

    fn said(m: &mut Monitor) -> Vec<String> {
        let mut g = Gfx::offscreen(853, 900, 96.0).expect("gfx");
        let mut ui = Ui::default();
        g.begin(resolve(Mode::Dark, Accent::Teal).bg_bottom);
        ui.begin();
        let r = rect(0.0, 0.0, 853.0, 900.0);
        m.draw(&mut g, &mut ui, r, &resolve(Mode::Dark, Accent::Teal));
        g.end();
        let one = |w: &Widget| format!("{} {}", w.name, w.value).trim().to_string();
        ui.widgets.iter().map(one).collect()
    }

    fn live() -> Monitor {
        let mut m = Monitor::new(pc());
        step(
            &mut m,
            second(T0, by_dev(&[(A, 1, &[(2, 0, 50)]), (B, 1, &[])])),
        );
        open(&mut m, Measure::Disk);
        step(
            &mut m,
            second(
                T0 + 1,
                by_dev(&[(A, 1, &[(1, 300, 0), (3, 0, 600)]), (B, 1, &[(1, 7, 0)])]),
            ),
        );
        m
    }

    #[test]
    fn a_chosen_disk_has_only_the_apps_that_used_it() {
        let mut m = live();
        let all = vec![
            (4, Some(400)),
            (3, Some(300)),
            (2, Some(200)),
            (1, Some(100)),
        ];
        assert_eq!(list(&m), all);
        assert_eq!(room(&m.view), 0.0);

        choose(&mut m, Some(A));
        // App 2 did nothing in this second, but in these 5 minutes. App 4 used another disk only.
        assert_eq!(list(&m), [(3, Some(600)), (1, Some(300)), (2, Some(0))]);
        assert_eq!(m.list.whole, Some(900));
        assert!(m.list.rows.iter().all(|r| r.running && r.procs == 1));
        choose(&mut m, Some(B));
        assert_eq!(list(&m), [(1, Some(7))]);

        // It stays while nothing happens, and goes when the 5 minutes are over.
        choose(&mut m, Some(A));
        for i in 2..290 {
            step(&mut m, second(T0 + i, by_dev(&[(A, 1, &[]), (B, 1, &[])])));
        }
        m.list.used = None;
        step(&mut m, second(T0 + 290, by_dev(&[(A, 1, &[(1, 5, 0)])])));
        assert_eq!(list(&m), [(1, Some(5)), (2, Some(0)), (3, Some(0))]);
        for i in 291..320 {
            step(&mut m, second(T0 + i, by_dev(&[(A, 1, &[])])));
        }
        assert_eq!(list(&m), [(1, Some(0))]);

        // The way back, by the button above the list.
        assert!(said(&mut m).contains(&"Show all disks".to_string()));
        assert!(m.on_event(&Event::Action(SHOW_ALL)));
        update(&mut m);
        assert_eq!((m.view.device, list(&m)), (None, all));
    }

    #[test]
    fn programs_of_windows_are_counted_for_the_disk_too() {
        let mut m = Monitor::new(pc());
        assert_eq!(lock(&m.shared.apps).intern("System"), 6);
        let used: &Uses = &[(1, 300, 0), (6, 20 << 20, 5)];
        step(&mut m, second(T0, by_dev(&[(A, 1, used), (B, 1, &[])])));
        open(&mut m, Measure::Disk);
        choose(&mut m, Some(A));
        assert_eq!(list(&m), [(1, Some(300))]);
        let own = || "Windows, 1 program Disk 20 MB/s".to_string();
        assert!(m.list.windows_first && said(&mut m).contains(&own()));
        // At a moment that is over.
        step(&mut m, second(T0 + 1, by_dev(&[(A, 1, &[(1, 9, 0)])])));
        m.set_view(View {
            pinned: Some(T0),
            ..m.view
        });
        update(&mut m);
        assert_eq!(list(&m), [(1, Some(300))]);
        assert!(said(&mut m).contains(&own()));
        // Nothing but Windows used it: that is said, and not that nobody did.
        let only: &Uses = &[(6, 100, 0)];
        step(&mut m, second(T0 + 2, by_dev(&[(B, 1, only)])));
        m.set_view(View {
            pinned: None,
            device: Some(B),
            ..m.view
        });
        update(&mut m);
        assert!(list(&m).is_empty());
        let said = said(&mut m);
        assert!(
            said.contains(&"Windows, 1 program Disk 100 B/s".to_string()),
            "{said:?}"
        );
    }

    #[test]
    fn search_and_the_open_row_work_inside() {
        let mut m = live();
        choose(&mut m, Some(A));
        m.focus = Some(SEARCH_ID);
        for c in "b".chars() {
            m.on_event(&Event::Char(c));
        }
        assert_eq!(list(&m), [(1, Some(300))], "Discord has no use of it");
        m.list.clear_search();
        assert_eq!(list(&m).len(), 3);
        m.on_event(&Event::Action(LIST_ROWS.start + 1));
        let points = m.list.minis.points(1);
        let sum: f64 = points.iter().map(|p| p.avg * f64::from(p.n)).sum();
        assert!(sum > 0.0);
    }

    #[test]
    fn unknown_is_said_and_is_no_zero() {
        let mut m = live();
        choose(&mut m, Some(A));
        lock(&m.shared.live).unknown.disks_busy = true;
        step(&mut m, second(T0 + 2, Vec::new()));
        assert_eq!(list(&m), [(1, None), (2, None), (3, None)]);
        assert!(said(&mut m).iter().any(|s| s.contains(BUSY)));

        // Nothing was ever known, as without administrator rights.
        let mut m = Monitor::new(pc());
        step(&mut m, second(T0, Vec::new()));
        open(&mut m, Measure::Disk);
        choose(&mut m, Some(A));
        assert!(list(&m).is_empty());
        let words = said(&mut m);
        let none = "Which app uses this disk is not known now";
        assert!(words.iter().any(|s| s.contains(none)), "{words:?}");
        // Known, and nothing used it.
        step(&mut m, second(T0 + 1, by_dev(&[(A, 1, &[])])));
        let words = said(&mut m);
        let none = "No app used this disk in this time";
        assert!(words.iter().any(|s| s.contains(none)), "{words:?}");
    }

    #[test]
    fn what_is_not_assigned_is_part_of_the_disk_and_no_app() {
        let mut m = live();
        choose(&mut m, Some(A));
        step(
            &mut m,
            second(T0 + 2, by_dev(&[(A, 1, &[(0, 100, 0), (1, 300, 0)])])),
        );
        assert_eq!(list(&m)[0], (1, Some(300)));
        assert!(m.list.rows.iter().all(|r| r.app != 0));
        assert_eq!(m.list.whole, Some(400));
        assert!(said(&mut m).iter().any(|s| s.contains("25% not assigned")));
    }

    #[test]
    fn a_pinned_moment_and_the_pointer_show_the_same() {
        let mut m = live();
        choose(&mut m, Some(A));
        let pin = |m: &mut Monitor, pinned| {
            m.set_view(View { pinned, ..m.view });
            update(m);
        };
        pin(&mut m, Some(T0));
        assert_eq!(list(&m), [(2, Some(50))]);
        let row = lock(&m.shared.live).ring[0].clone();
        let of = apps(&row.by_dev, &m.view).unwrap();
        assert_eq!(
            (of.0[0].id, app_value(&of.0[0], Measure::Disk, of.1)),
            (2, 50)
        );
        // Another disk at the same moment, all disks, and back to now.
        choose(&mut m, Some(B));
        assert!(list(&m).is_empty());
        let words = said(&mut m);
        assert!(words.iter().any(|s| s.contains("No app used this disk")));
        choose(&mut m, None);
        assert_eq!(list(&m).len(), 4);
        choose(&mut m, Some(A));
        pin(&mut m, None);
        assert_eq!(list(&m).len(), 3);
    }

    fn with_writer(shared: &Shared) -> Receiver<WriterMsg> {
        let (tx, rx) = channel();
        let _ = shared.writer.set(tx);
        rx
    }

    fn asked(rx: &Receiver<WriterMsg>) -> Option<(Query, u64)> {
        rx.try_iter().find_map(|msg| match msg {
            WriterMsg::Query(q @ Query::DevRows { .. }, id) => Some((q, id)),
            _ => None,
        })
    }

    #[test]
    fn a_long_time_has_the_sums_of_the_history() {
        let mut m = live();
        let rx = with_writer(&m.shared);
        m.set_view(View {
            range: Range::Live(86_400),
            device: Some(A),
            ..m.view
        });
        let (q, id) = asked(&rx).expect("the history is asked");
        let Query::DevRows {
            level,
            device,
            width,
            ..
        } = q
        else {
            unreachable!()
        };
        assert_eq!((level, device, width), (Level::M1, A, 1440));
        assert!(said(&mut m).iter().any(|s| s.contains("Reading history")));
        let stored = |t, apps: &Uses| Row {
            t,
            by_dev: by_dev(&[(A, 60, apps)]),
            ..Row::default()
        };
        let rows = vec![
            stored(T0 - 40_000, &[(5, 1 << 30, 0), (0, 1 << 20, 0)]),
            stored(T0 - 20_000, &[(5, 1 << 30, 0), (2, 0, 1 << 20)]),
        ];
        assert!(m.on_reply(id, Reply::Rows(rows)));
        update(&mut m);
        // With what the ring has since.
        let want = [
            (5, Some(2 << 30)),
            (2, Some((1 << 20) + 50)),
            (3, Some(600)),
            (1, Some(300)),
        ];
        assert_eq!(list(&m), want);
        let gone = m.list.rows.iter().find(|r| r.app == 5).unwrap();
        assert!(!gone.running);
        let words = said(&mut m);
        assert!(
            words.iter().any(|s| s.starts_with("OneDrive Disk 2.0 GB")),
            "{words:?}"
        );
        assert!(words.iter().any(|s| s.contains("in all of the time shown")));
    }

    #[test]
    fn a_chosen_graphics_card_has_only_its_apps() {
        let mut m = Monitor::new(pc());
        let uses = |v| by_dev(&[(CARD, 1, &[(1, v, 0)]), (4, 1, &[(2, 900, 0)])]);
        step(&mut m, second(T0, uses(4000)));
        open(&mut m, Measure::Gpu);
        step(&mut m, second(T0 + 1, uses(2000)));
        choose(&mut m, Some(CARD));
        assert_eq!(list(&m), [(1, Some(2000))]);
        assert_eq!(m.list.whole, Some(10_000));
        choose(&mut m, Some(4));
        assert_eq!(list(&m), [(2, Some(900))]);
        assert!(said(&mut m).contains(&"Show all GPUs".to_string()));
        // For more than one second it is the average.
        let of = apps(
            &by_dev(&[(CARD, 60, &[(1, 60_000, 0)])]),
            &View {
                device: Some(CARD),
                ..m.view
            },
        );
        assert_eq!(of.unwrap().0[0].v[A_GPU], 1000);
    }

    #[test]
    #[ignore = "writes pictures to the temp folder"]
    fn one_disk_visual() {
        let made = |known: bool| {
            let mut m = Monitor::new(pc());
            assert_eq!(lock(&m.shared.apps).intern("System"), 6);
            for i in 0..300 {
                let (wave, n) = ((i * 7919) % 97, i as u64);
                let busy: &Uses = &[
                    (6, 0, 90_000 * wave as u64),
                    (1, 4_000_000 * (n / 40 % 2), 20_000),
                    (4, 0, 60_000 * (n % 3)),
                    (0, 9_000, 0),
                ];
                let mut r = second(T0 + i, by_dev(&[(A, 1, if known { busy } else { &[] })]));
                let all: u64 = if known {
                    busy.iter().map(|b| b.1 + b.2).sum()
                } else {
                    0
                };
                r.dev = pack::encode(
                    &[
                        entry(A, &[(D_DISK_R, all / 2), (D_DISK_W, all / 2)]),
                        entry(B, &[(D_DISK_R, 1000)]),
                    ],
                    true,
                );
                (r.sys.v[S_DISK_R], r.sys.v[S_DISK_W]) = (Some(all / 2), Some(all / 2 + 1000));
                step(&mut m, r);
            }
            open(&mut m, Measure::Disk);
            m
        };
        for (mode, tone) in [(Mode::Dark, "dark"), (Mode::Light, "light")] {
            let t = resolve(mode, Accent::Teal);
            let mut m = made(true);
            picture(&format!("own-all-{tone}"), &mut m, DEFAULT, 100, &t);
            m.set_view(View {
                device: Some(A),
                ..m.view
            });
            picture(&format!("own-one-{tone}"), &mut m, DEFAULT, 100, &t);
            picture(&format!("own-small-{tone}"), &mut m, SMALLEST, 150, &t);
            let mut m = made(false);
            m.set_view(View {
                device: Some(A),
                ..m.view
            });
            picture(&format!("own-none-{tone}"), &mut m, DEFAULT, 100, &t);
        }
        println!("{}", out_dir().display());
    }
}
