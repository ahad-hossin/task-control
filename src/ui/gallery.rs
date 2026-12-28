//! Pictures of whole screens with made-up but believable data, for people to look at. Run by
//! hand: `gallery_visual` writes them to the temp folder.

use std::sync::Arc;

pub(crate) mod tests;

use crate::control::{Job, Look, ProcLook, Report};
use crate::dump;
use crate::facts::{Facts, Sign};
use crate::model::*;
use crate::pack;
use crate::recorder::{lock, Reply, Shared};
use crate::ui::appicons::ICON;
use crate::ui::dialog::Dialog;
use crate::ui::gfx::testutil::out_dir;
use crate::ui::gfx::{Align, Gfx};
use crate::ui::kit::{font, rect};
use crate::ui::monitor::tests::{busy_rows, entry, shared, T0};
use crate::ui::screens::{Page, Screen, TitleIcon};
use crate::ui::theme::{resolve, Accent, Mode, Theme};
use crate::ui::widgets::{Event, Menu, Ui};
use crate::ui::window::{RAIL_EDGE, RAIL_W};

/// Name, signer, exe in the Windows folder for its icon, CPU in 0.01%, memory in MB, disk KB/s,
/// GPU in 0.01%, network KB/s, processes.
type App = (
    &'static str,
    &'static str,
    &'static str,
    u64,
    u64,
    u64,
    u64,
    u64,
    u64,
);
#[rustfmt::skip]
pub const APPS: [App; 34] = [
    ("Harbor Browser", "Harbor Labs LLC", "", 640, 3400, 820, 310, 410, 27),
    ("Video Editor", "Northwind Traders", "", 5230, 6100, 42_000, 4200, 0, 3),
    ("Windows Explorer", "Microsoft Windows", "explorer.exe", 90, 310, 12, 40, 0, 1),
    ("Desktop Window Manager", "Microsoft Windows", "", 120, 190, 0, 260, 0, 1),
    ("Chatter", "Contoso Audio", "", 210, 780, 30, 60, 85, 6),
    ("Field Notes", "", "hh.exe", 30, 140, 4, 0, 0, 1),
    ("Notepad", "Microsoft Windows", "notepad.exe", 0, 45, 0, 0, 0, 1),
    ("Registry Editor", "Microsoft Windows", "regedit.exe", 0, 22, 0, 0, 0, 1),
    ("Sound Mixer", "Contoso Audio", "", 45, 96, 0, 0, 0, 1),
    ("Cloud Drive", "Fabrikam", "", 160, 420, 2100, 0, 1900, 4),
    ("Security Agent", "Tailspin Security", "", 340, 510, 3900, 0, 6, 5),
    ("Quick Assist and Remote Support Session Host for Enterprise Desktops", "Wide World Importers", "", 20, 130, 0, 0, 2, 2),
    ("Search Indexer", "Microsoft Windows", "", 75, 88, 510, 0, 0, 3),
    ("Service Host", "Microsoft Windows", "", 110, 1220, 90, 0, 24, 71),
    ("System", "", "", 95, 12, 640, 0, 11, 1),
    ("Memory Compression", "", "", 0, 1510, 0, 0, 0, 1),
    ("Terminal", "Microsoft Windows", "", 12, 74, 0, 0, 0, 2),
    ("Update Helper", "Harbor Labs LLC", "", 0, 9, 0, 0, 0, 1),
    ("Printer Monitor", "Litware", "", 0, 14, 0, 0, 0, 1),
    ("Keyboard Lights", "Litware", "", 8, 61, 0, 0, 0, 1),
    ("Clipboard Service", "Microsoft Windows", "", 0, 31, 0, 0, 0, 1),
    ("Start", "Microsoft Windows", "", 0, 110, 0, 0, 0, 1),
    ("Widgets", "Microsoft Windows", "", 5, 160, 0, 0, 1, 3),
    ("Photo Viewer", "Microsoft Windows", "", 0, 88, 0, 0, 0, 1),
    ("Backup", "Northwind Traders", "", 0, 41, 0, 0, 0, 2),
    ("Game Bar", "Microsoft Windows", "", 0, 57, 0, 0, 0, 1),
    ("Old Tool", "", "", 0, 6, 0, 0, 0, 1),
    ("Bluetooth Support", "Microsoft Windows", "", 0, 12, 0, 0, 0, 1),
    ("Font Cache", "Microsoft Windows", "", 0, 9, 0, 0, 0, 1),
    ("Audio Engine", "Microsoft Windows", "", 40, 28, 0, 0, 0, 1),
    ("Camera Frame Server", "Microsoft Windows", "", 0, 11, 0, 0, 0, 1),
    ("Text Input Host", "Microsoft Windows", "", 0, 52, 0, 0, 0, 1),
    ("Runtime Broker", "Microsoft Windows", "", 0, 38, 0, 0, 0, 5),
    ("Task Host", "Microsoft Windows", "", 0, 17, 0, 0, 0, 2),
];

fn path(i: usize) -> String {
    let (name, signer, exe, ..) = APPS[i];
    match (exe, signer) {
        _ if signer.is_empty() && ["System", "Memory Compression"].contains(&name) => name.into(),
        ("", "Microsoft Windows") => format!(r"C:\Windows\System32\{}.exe", name.replace(' ', "")),
        ("", _) => format!(r"C:\Program Files\{name}\{name}.exe"),
        (exe, _) => format!(r"C:\Windows\{exe}"),
    }
}

/// A PC on which somebody exports a video. `busy`: else it stands idle.
pub fn desk(busy: bool) -> Arc<Shared> {
    let mut rows = busy_rows(300);
    let part = |v: u64, i: usize, id: usize| {
        let wave = 80 + (i * (id + 3) * 7919 % 41) as u64;
        let load = match (busy, id) {
            (false, _) => 4,
            (true, 1) if i < 170 => 0,
            _ => 100,
        };
        v * wave / 100 * load / 100
    };
    for (i, row) in rows.iter_mut().enumerate() {
        let apps: Vec<Entry> = APPS
            .iter()
            .enumerate()
            .map(|(id, a)| {
                entry(
                    id as u32 + 1,
                    &[
                        (A_CPU, part(a.3, i, id)),
                        (A_MEM, a.4 * 1024),
                        (A_DISK_R, part(a.5 * 1024, i, id)),
                        (A_GPU, part(a.6, i, id)),
                        (A_NET_RX, part(a.7 * 1024, i, id)),
                        (A_PROCS, a.8),
                        (A_ENERGY, part(a.3 / 4 + a.6 / 5, i, id)),
                    ],
                )
            })
            .collect();
        let sum = |f: usize| apps.iter().map(|e| e.v[f]).sum::<u64>();
        let v = &mut row.sys.v;
        v[S_CPU] = Some((sum(A_CPU) + 60).min(10_000));
        v[S_MEM] = Some(sum(A_MEM) + (1 << 20));
        v[S_MEM_TOTAL] = Some(32 << 20);
        (v[S_DISK_R], v[S_DISK_W]) = (Some(sum(A_DISK_R)), Some(sum(A_DISK_R) / 9));
        v[S_GPU] = Some(sum(A_GPU).min(10_000));
        (v[S_NET_RX], v[S_NET_TX]) = (Some(sum(A_NET_RX)), Some(sum(A_NET_RX) / 14));
        v[S_CPU_TEMP] = Some(410 + sum(A_CPU) / 25);
        v[S_E_CPU] = Some(180 + sum(A_CPU) / 9);
        v[S_E_GPU] = Some(150 + sum(A_GPU) / 4);
        v[S_E_EST] = Some(310);
        v[S_E_LOSS] = Some(90 + sum(A_CPU) / 60);
        row.apps = pack::encode(&apps, true);
    }
    let now = pack::decode(&rows.last().unwrap().apps).unwrap().1;
    let shared = shared(rows);
    {
        let mut reg = lock(&shared.apps);
        for (i, a) in APPS.iter().enumerate() {
            let id = reg.intern(&path(i));
            assert_eq!(id as usize, i + 1);
            reg.set_facts(
                id,
                &Facts {
                    name: a.0.into(),
                    company: a.1.into(),
                    signer: a.1.into(),
                    sign: match a.1 {
                        "" if !path(i).contains(':') => Sign::default(),
                        "" => Sign::None,
                        _ => Sign::Valid,
                    },
                    version: "12.4.1".into(),
                    ..Facts::default()
                },
            );
        }
    }
    let mut live = lock(&shared.live);
    live.now = now;
    for (i, a) in APPS.iter().enumerate() {
        for k in 0..a.8 as u32 {
            let pid = |i: usize, k: u32| 1000 + i as u32 * 400 + k * 4;
            let key = ProcKey {
                pid: pid(i, k),
                start: 1,
            };
            live.procs.insert(key, i as u32 + 1);
            // The first one has started the others, some of them over another one. Explorer has
            // started the apps, and the browser its update helper.
            let parent = match (a.0, k) {
                ("Update Helper", _) => pid(0, 0),
                (_, 0) if a.1 == "Microsoft Windows" => 4,
                (_, 0) => pid(2, 0),
                (_, 6 | 7) => pid(i, 2),
                _ => pid(i, 0),
            };
            let part = [30, 22, 13, 9, 6, 4, 3]
                .get(k as usize)
                .copied()
                .unwrap_or(1);
            live.proc_now.push(ProcNow {
                key,
                parent,
                app: i as u32 + 1,
                cpu: if a.8 == 1 { a.3 } else { a.3 * part / 100 } as u16,
                mem_kb: a.4 * 1024 / if a.8 == 1 { 1 } else { 100 / part },
                more: None,
            });
        }
    }
    drop(live);
    let window = |name| 1 + APPS.iter().position(|a| a.0 == name).unwrap() as u32;
    let windows = [
        "Harbor Browser",
        "Video Editor",
        "Windows Explorer",
        "Notepad",
    ];
    *lock(&shared.windowed) = Some(windows.map(window).into());
    lock(&shared.activity).insert(5, [i64::MAX, i64::MAX, 0, 0]);
    lock(&shared.activity).insert(1, [i64::MAX, 0, 0, 0]);
    shared
}

/// What a look at the first app finds.
fn look(shared: &Shared) -> Look {
    let live = lock(&shared.live);
    let mine = live.proc_now.iter().filter(|p| p.app == 1);
    let proc = |(i, p): (usize, &ProcNow)| ProcLook {
        key: p.key,
        user: if i == 3 { "SYSTEM" } else { r"PC\Somebody" }.into(),
        elevated: Some(i == 3),
    };
    Look {
        procs: mine.enumerate().map(proc).collect(),
        cores: Some((0x000F, 0xFFFF)),
        ..Look::default()
    }
}

/// Plain colored icons for the apps that Windows has none for, and for `more`.
fn icons(ui: &mut Ui, zoom: u32, more: &[u32]) {
    let px = (ICON * zoom as f32 / 100.0).round() as u32;
    for (i, id) in more.iter().enumerate() {
        ui.icons.fill(*id, px, Some(plain_icon(i, px)));
    }
    for (i, a) in APPS.iter().enumerate() {
        let real = match a.2 {
            "" => None,
            exe => crate::apps::icon_bgra(&format!(r"C:\Windows\{exe}"), px),
        };
        let made = || plain_icon(i, px);
        let plain = a.1 == "Microsoft Windows" || a.1.is_empty();
        ui.icons
            .fill(i as u32 + 1, px, real.or((!plain).then(made)));
    }
}

/// A square with round corners in the color with the number `i`.
fn plain_icon(i: usize, px: u32) -> Vec<u8> {
    let c = [i * 90 % 170 + 50, i * 50 % 150 + 60, i * 140 % 180 + 40];
    let edge = px as i32 / 10;
    let mut out = Vec::new();
    for y in 0..px as i32 {
        for x in 0..px as i32 {
            let round = |v: i32| (v - edge * 3).min(px as i32 - 1 - v - edge * 3).min(0);
            let on = round(x).pow(2) + round(y).pow(2) <= (edge * 3).pow(2);
            let a = if on { 255 } else { 0 };
            out.extend([
                c[0] as u8 * on as u8,
                c[1] as u8 * on as u8,
                c[2] as u8 * on as u8,
                a,
            ]);
        }
    }
    out
}

/// What is under the pointer or in front of the rest.
#[derive(Default)]
pub struct Front {
    /// Icons that get a plain picture.
    pub icons: Vec<u32>,
    pub hot: Option<u32>,
    pub menu: Option<Menu>,
    pub dialog: Option<Dialog>,
    /// What the keyboard is on.
    pub focus: Option<u32>,
}

/// A screen, and a panel beside it, in a window as `window.rs` draws it.
#[allow(clippy::too_many_arguments)]
pub fn frame(
    name: &str,
    page: Page,
    screen: &mut dyn Screen,
    panel: Option<&mut Box<dyn Screen>>,
    size: (f32, f32),
    zoom: u32,
    t: &Theme,
) {
    let front = Front::default();
    frame_with(name, page, screen, panel, size, zoom, t, front);
}

#[allow(clippy::too_many_arguments)]
pub fn frame_with(
    name: &str,
    page: Page,
    screen: &mut dyn Screen,
    mut panel: Option<&mut Box<dyn Screen>>,
    (w, h): (f32, f32),
    zoom: u32,
    t: &Theme,
    front: Front,
) -> Ui {
    let s = zoom as f32 / 100.0;
    let mut g = Gfx::offscreen((w * s) as u32, (h * s) as u32, 96.0 * s).expect("gfx");
    let mut ui = Ui::default();
    icons(&mut ui, zoom, &front.icons);
    (ui.hot, ui.menu) = (front.hot, front.menu);
    let r = rect(RAIL_W, 44.0, w - RAIL_W, h - 44.0);
    for _ in 0..3 {
        g.begin(t.bg_bottom);
        let all = [(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)];
        g.gradient_fill(&all, t.bg_top, t.bg_bottom);
        g.rrect(rect(0.0, 44.0, RAIL_W, h - 44.0), 0.0, Some(t.nav), None);
        g.text(
            "Task Control",
            rect(RAIL_W, 0.0, 200.0, 44.0),
            font(14, 600),
            t.text,
            Align::Left,
        );
        let ready = Page::ALL
            .into_iter()
            .filter(|p| crate::ui::screens::ready(*p));
        for (i, p) in ready.enumerate() {
            let at = rect(
                RAIL_EDGE,
                if p == Page::Notifications {
                    h - 172.0
                } else {
                    52.0 + i as f32 * 56.0
                },
                RAIL_W - 2.0 * RAIL_EDGE,
                52.0,
            );
            if p == page {
                g.rrect(at, 8.0, Some(t.nav_pill), None);
            }
            g.icon(
                p.icon(),
                rect(RAIL_W / 2.0 - 10.0, at.y + 8.0, 20.0, 20.0),
                t.text,
            );
            g.text(
                p.name(),
                rect(0.0, at.y + 30.0, RAIL_W, 16.0),
                font(11, 500),
                t.text,
                Align::Center,
            );
        }
        for (name, icon, up) in [("Run", "play", 116.0), ("Settings", "settings", 60.0)] {
            let y = h - up;
            g.icon(icon, rect(RAIL_W / 2.0 - 10.0, y + 8.0, 20.0, 20.0), t.text);
            let at = rect(0.0, y + 30.0, RAIL_W, 16.0);
            g.text(name, at, font(11, 400), t.text_secondary, Align::Center);
        }
        ui.begin();
        g.push_clip(r);
        screen.draw(&mut g, &mut ui, r, t);
        screen.draw_over(&mut g, &mut ui, r, t);
        g.pop_clip();
        if let Some(panel) = &mut panel {
            // As `window::panel_area` and `draw_panel`.
            let wide = (r.w - 140.0).clamp(0.0, 500.0);
            let at = rect(w - wide, 44.0, wide, h - 44.0);
            crate::ui::widgets::popup(&mut g, rect(at.x, at.y, wide + 20.0, at.h + 20.0), 12.0, t);
            let title = panel.title();
            let icon = rect(at.x + 16.0, at.y + 20.0, 20.0, 20.0);
            match &title.icon {
                TitleIcon::Icon(name) => g.icon(name, icon, t.text),
                TitleIcon::Back(_) => g.icon("alt_arrow_left", icon, t.text),
                TitleIcon::App { app, path } => ui.icons.draw(&mut g, *app, path, icon, t),
                TitleIcon::None => {}
            }
            let line = rect(at.x + 46.0, at.y, wide - 100.0, 60.0);
            g.text(&title.text, line, font(16, 700), t.text, Align::Left);
            g.icon(
                "close",
                rect(at.x + wide - 41.0, at.y + 21.0, 18.0, 18.0),
                t.text,
            );
            let y = at.y + 59.5;
            g.line((at.x, y), (w, y), crate::ui::widgets::rule(t), 1.0, false);
            let body = rect(at.x + 16.0, at.y + 60.0, wide - 32.0, at.h - 60.0);
            g.push_clip(rect(at.x, body.y, wide, body.h));
            panel.draw(&mut g, &mut ui, body, t);
            g.pop_clip();
        }
        if let Some(menu) = ui.menu.take() {
            menu.draw(&mut g, &mut ui, (w, h), t);
            ui.menu = Some(menu);
        }
        let focus = ui.widgets.iter().find(|w| Some(w.id) == front.focus);
        if let Some(at) = focus {
            crate::ui::window::focus_ring(&mut g, at, (w, h), t);
        }
        if let Some(dialog) = &front.dialog {
            dialog.draw(&mut g, &mut ui, (w, h), false, t);
        }
        assert!(!g.end(), "{name}: lost target");
    }
    let path = out_dir().join(format!("gallery-{name}.bmp"));
    g.save_bmp(&path);
    println!("{}", path.display());
    ui
}

pub const DEFAULT: (f32, f32) = (853.0, 959.0);
pub const SMALLEST: (f32, f32) = (640.0, 600.0);

pub fn themes() -> [(&'static str, Theme); 2] {
    [("light", Mode::Light), ("dark", Mode::Dark)].map(|(n, m)| (n, resolve(m, Accent::Teal)))
}

#[test]
#[ignore = "writes pictures to the temp folder"]
fn gallery_monitor_visual() {
    use crate::ui::actions::{Flow, Verb};
    use crate::ui::list::ALL_PROCS;
    use crate::ui::monitor::tests::open;
    use crate::ui::monitor::{Monitor, LIST_PROCS, LIST_ROWS};
    use crate::ui::screens::Cmd;
    use crate::ui::timebar::Range;
    for (theme, t) in themes() {
        let shot = |name: &str, m: &mut Monitor, size, zoom| {
            m.on_event(&Event::Tick);
            frame(
                &format!("{name}-{theme}"),
                Page::Monitor,
                m,
                None,
                size,
                zoom,
                &t,
            );
        };
        let shared = desk(true);
        let mut m = Monitor::new(shared.clone());
        shot("busy", &mut m, DEFAULT, 100);
        shot("busy-small", &mut m, SMALLEST, 150);
        // The row of the browser is open, and one of its processes is suspended.
        let frozen = lock(&shared.live).proc_now[4].key;
        let state = crate::control::State {
            paused: true,
            partly: true,
            frozen: vec![frozen],
            ..Default::default()
        };
        lock(&shared.rules).apps.insert(1, state);
        shared
            .rules_gen
            .fetch_add(1, std::sync::atomic::Ordering::Release);
        m.on_event(&Event::Action(LIST_ROWS.start + 1));
        shot("open", &mut m, DEFAULT, 100);
        shot("open-small", &mut m, SMALLEST, 150);
        m.on_event(&Event::Action(ALL_PROCS));
        shot("open-all", &mut m, DEFAULT, 100);
        dump::pretend(Some(dump::Status {
            pid: lock(&shared.live).proc_now[2].key.pid,
            written: 850 << 20,
            expected: 2150 << 20,
        }));
        m.on_event(&Event::Action(ALL_PROCS));
        m.on_event(&Event::Tick);
        shot("open-dump", &mut m, SMALLEST, 100);
        dump::pretend(None);
        m.on_event(&Event::Tick);
        m.on_event(&Event::Action(ALL_PROCS));
        shot("open-all", &mut m, DEFAULT, 100);
        // The menu of its second process, and the question that comes from it.
        let key = lock(&shared.live).proc_now[2].key;
        let owner = LIST_PROCS.start + key.pid;
        let anchor = rect(601.0, 492.0, 28.0, 24.0);
        let mut flow = Flow::new(&shared);
        let front = Front {
            hot: Some(owner),
            menu: flow.process_menu(1, key, owner, anchor),
            ..Front::default()
        };
        let name = format!("open-menu-{theme}");
        frame_with(&name, Page::Monitor, &mut m, None, DEFAULT, 100, &t, front);
        flow.act(1, Verb::KillTree(key));
        let mut dialogs = vec![("tree", flow.commands().pop())];
        // What the control thread says about a dump and a command line.
        let (tx, jobs) = std::sync::mpsc::channel();
        shared.control.set(tx).unwrap();
        let line = r#""C:\Program Files\Harbor Browser\Harbor Browser.exe" --type=renderer --lang=en-US --device-scale-factor=1.5 --field-trial-handle=1928,i,9012331,262144 --enable-features=PictureInPicture,VideoToolbox --mojo-platform-channel-handle=5120"#;
        let file = r"C:\ProgramData\Task Control\dumps\Harbor Browser-1008-2026-12-28-141502.dmp";
        for (name, verb, note) in [
            ("size", Verb::Dump(key), "2254857830|193273528320"),
            ("saved", Verb::SaveDump(key), file),
            ("line", Verb::CommandLine(key), line),
        ] {
            flow.act(1, verb);
            let Ok(Job::Asked(id, _)) = jobs.try_recv() else {
                panic!("{name}: nothing asked");
            };
            let report = Report {
                done: 1,
                note: Some(note.into()),
                ..Report::default()
            };
            flow.on_reply(id, Reply::Action(report));
            dialogs.push((name, flow.commands().pop()));
        }
        for (name, dialog) in dialogs {
            let Some(Cmd::Ask(dialog)) = dialog else {
                panic!("{name}: no dialog");
            };
            let front = Front {
                dialog: Some(dialog),
                ..Front::default()
            };
            let name = format!("open-{name}-{theme}");
            let page = Page::Monitor;
            frame_with(&name, page, &mut m, None, SMALLEST, 100, &t, front);
        }
        m.on_event(&Event::Action(LIST_ROWS.start + 1));
        lock(&shared.rules).apps.clear();
        m.set_view(crate::ui::monitor::View {
            pinned: Some(T0 + 200),
            ..m.view
        });
        shot("pinned", &mut m, DEFAULT, 100);
        m.set_view(crate::ui::monitor::View {
            range: Range::Fixed(T0 + 100, T0 + 220),
            pinned: None,
            ..m.view
        });
        shot("part", &mut m, SMALLEST, 150);
        for (measure, name) in [
            (Measure::Mem, "memory"),
            (Measure::Disk, "disk"),
            (Measure::Power, "power"),
            (Measure::Temp, "temp"),
            (Measure::Net, "net"),
        ] {
            let mut m = Monitor::new(shared.clone());
            open(&mut m, measure);
            shot(name, &mut m, DEFAULT, 100);
            shot(&format!("{name}-small"), &mut m, SMALLEST, 150);
        }
        let mut m = Monitor::new(desk(false));
        shot("idle", &mut m, DEFAULT, 100);
    }
    crate::ui::game::tests::pictures();
}

/// The programs of Windows, left out and shown, on both pages.
#[test]
#[ignore = "writes pictures to the temp folder"]
fn gallery_windows_visual() {
    use crate::ui::actions::{Flow, Verb};
    use crate::ui::apps;
    use crate::ui::list::hide_windows;
    use crate::ui::monitor::{Monitor, View, LIST_ROWS};
    use crate::ui::screens::Cmd;
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_CONTROL, VK_END, VK_LEFT, VK_RIGHT};
    let id_of = |name| 1 + APPS.iter().position(|a| a.0 == name).unwrap() as u32;
    let mut all = themes().to_vec();
    all.push(("contrast", apps::tests::contrast()));
    for (theme, t) in all {
        let shot = |name: &str, m: &mut Monitor, size, zoom| {
            m.on_event(&Event::Tick);
            let name = format!("windows-{name}-{theme}");
            frame(&name, Page::Monitor, m, None, size, zoom, &t);
        };
        // The action of a widget, found by its name.
        let press = |m: &mut Monitor, name: &str| {
            let mut g = Gfx::offscreen(853, 959, 96.0).expect("gfx");
            let mut ui = Ui::default();
            g.begin(t.bg_bottom);
            ui.begin();
            m.draw(&mut g, &mut ui, rect(68.0, 44.0, 785.0, 2000.0), &t);
            g.end();
            let found = ui.widgets.iter().find(|w| w.name.starts_with(name));
            m.on_event(&Event::Action(found.expect(name).action));
        };
        let new = |shared: &Arc<Shared>| {
            let mut m = Monitor::new(shared.clone());
            m.on_event(&Event::QueryDone);
            m
        };
        let shared = desk(true);
        let windowed = lock(&shared.windowed).clone();
        let mut m = new(&shared);
        shot("out", &mut m, DEFAULT, 100);
        shot("out-small", &mut m, SMALLEST, 150);
        press(&mut m, "Windows, ");
        shot("in", &mut m, DEFAULT, 100);
        press(&mut m, "Windows, ");
        for c in "host".chars() {
            m.on_event(&Event::Focus(Some(crate::ui::widgets::SEARCH_ID)));
            m.on_event(&Event::Char(c));
        }
        shot("search", &mut m, SMALLEST, 100);
        m.on_event(&Event::Filter(id_of("Search Indexer")));
        shot("led", &mut m, DEFAULT, 100);
        m.on_event(&Event::Action(LIST_ROWS.start + id_of("Search Indexer")));
        m.set_view(View {
            pinned: Some(T0 + 200),
            ..m.view
        });
        shot("past", &mut m, DEFAULT, 100);
        let mut m = new(&shared);
        m.set_view(View {
            measure: Measure::Mem,
            ..m.view
        });
        shot("memory", &mut m, DEFAULT, 100);
        hide_windows(&shared, false);
        shot("all", &mut new(&shared), DEFAULT, 100);
        hide_windows(&shared, true);

        // Ending one that is not protected.
        let mut flow = Flow::new(&shared);
        flow.act(id_of("Search Indexer"), Verb::Kill);
        let Some(Cmd::Ask(dialog)) = flow.commands().pop() else {
            panic!("no question");
        };
        let front = Front {
            dialog: Some(dialog),
            ..Front::default()
        };
        let name = format!("windows-ask-{theme}");
        let page = Page::Monitor;
        frame_with(&name, page, &mut m, None, SMALLEST, 100, &t, front);

        // The search has less room while Ctrl is held.
        let ctrl = Event::Key {
            vk: VK_CONTROL.0,
            ctrl: true,
            shift: false,
        };
        let mut m = new(&shared);
        m.set_view(View {
            measure: Measure::Procs,
            ..m.view
        });
        m.on_event(&ctrl);
        shot("paused", &mut m, SMALLEST, 100);

        // What the thread has found on this desktop is not what this PC has.
        *lock(&shared.windowed) = windowed;
        let mut page = apps::open(&shared).unwrap();
        let shot_apps = |name: &str, page: &mut dyn Screen, size, zoom| {
            let name = format!("windows-apps-{name}-{theme}");
            frame(&name, Page::Apps, page, None, size, zoom, &t);
        };
        shot_apps("out", &mut *page, DEFAULT, 100);
        shot_apps("out-small", &mut *page, SMALLEST, 150);
        for vk in [VK_END, VK_RIGHT] {
            page.on_event(&Event::Key {
                vk: vk.0,
                ctrl: false,
                shift: false,
            });
        }
        shot_apps("end", &mut *page, SMALLEST, 100);
        page.on_event(&Event::Key {
            vk: VK_LEFT.0,
            ctrl: false,
            shift: false,
        });
        shot_apps("closed", &mut *page, DEFAULT, 100);

        // Windows itself is busy, and little else.
        let shared = desk(false);
        {
            let mut live = lock(&shared.live);
            let system = id_of("System");
            live.now.iter_mut().for_each(|e| {
                if e.id == system {
                    e.v[A_CPU] = 4000;
                }
            });
            let apps = pack::encode(&live.now, true);
            let row = live.ring.back_mut().unwrap();
            row.apps = apps;
            row.sys.v[S_CPU] = Some(4120);
        }
        let mut m = new(&shared);
        shot("first", &mut m, DEFAULT, 100);
        shot("first-small", &mut m, SMALLEST, 150);
        press(&mut m, "Windows, ");
        shot("first-in", &mut m, DEFAULT, 100);
    }
}

#[test]
#[ignore = "writes pictures to the temp folder"]
fn gallery_apps_visual() {
    use crate::ui::{details, installed, settings};
    for (theme, t) in themes() {
        let shared = desk(true);
        let mut page = installed::open(&shared).unwrap();
        page.on_event(&Event::Tick);
        let mut shot = |name: &str, panel: Option<&mut Box<dyn Screen>>, size, zoom| {
            let name = format!("{name}-{theme}");
            frame(&name, Page::Apps, &mut *page, panel, size, zoom, &t);
        };
        shot("apps", None, DEFAULT, 100);
        shot("apps-small", None, SMALLEST, 150);
        let (tx, jobs) = std::sync::mpsc::channel();
        shared.control.set(tx).unwrap();
        let mut panel = details::open(&shared, 1).unwrap();
        let Ok(Job::Asked(id, _)) = jobs.try_recv() else {
            panic!("no look");
        };
        panel.on_reply(id, Reply::App(Box::new(look(&shared))));
        shot("details", Some(&mut panel), DEFAULT, 100);
        shot("details-small", Some(&mut panel), SMALLEST, 150);
        for a in [details::CHANGE, details::CORE + 6, details::KEEP] {
            panel.on_event(&Event::Action(a));
        }
        shot("details-cores", Some(&mut panel), DEFAULT, 100);
        shot("details-cores-small", Some(&mut panel), SMALLEST, 150);
        for core in [0, 1, 2, 3, 6] {
            panel.on_event(&Event::Action(details::CORE + core));
        }
        shot("details-no-core", Some(&mut panel), DEFAULT, 100);
        panel.on_event(&Event::Action(details::CANCEL));
        panel.on_event(&Event::Action(details::SEE_ALL));
        shot("details-all", Some(&mut panel), DEFAULT, 100);
        let mut panel = settings::open(&shared, None).unwrap();
        shot("settings", Some(&mut panel), DEFAULT, 100);
        shot("settings-small", Some(&mut panel), SMALLEST, 150);
    }
}

/// The main control of each tab, at the right end of the headline.
#[test]
#[ignore = "writes pictures to the temp folder"]
fn gallery_parts_visual() {
    use crate::ui::details::SampleParts;
    for (theme, t) in themes() {
        for (size, zoom, how) in [(DEFAULT, 100, "normal"), (SMALLEST, 150, "small")] {
            let name = format!("parts-{how}-{theme}");
            frame(&name, Page::Monitor, &mut SampleParts, None, size, zoom, &t);
        }
    }
}

#[test]
#[ignore = "writes pictures to the temp folder"]
fn gallery_control_visual() {
    use crate::ui::monitor::tests::{open, warm_disks};
    use crate::ui::monitor::{Monitor, View, DEVICE};
    use crate::ui::timebar::Range;
    const ALL: [Measure; 8] = [
        Measure::Cpu,
        Measure::Mem,
        Measure::Disk,
        Measure::Gpu,
        Measure::Net,
        Measure::Procs,
        Measure::Temp,
        Measure::Power,
    ];
    let shared = desk(true);
    warm_disks(&shared);
    for (theme, t) in themes() {
        for (size, zoom, how) in [(DEFAULT, 100, "normal"), (SMALLEST, 150, "small")] {
            let mut m = Monitor::new(shared.clone());
            let shot = |m: &mut Monitor, what: &str, hot| {
                let name = format!("control-{what}-{how}-{theme}");
                let front = Front {
                    hot,
                    ..Front::default()
                };
                frame_with(&name, Page::Monitor, m, None, size, zoom, &t, front);
            };
            m.on_event(&Event::Tick);
            for (i, measure) in ALL.into_iter().enumerate() {
                open(&mut m, measure);
                shot(&mut m, &i.to_string(), None);
            }
            for (measure, device) in [(Measure::Disk, 1), (Measure::Gpu, 3), (Measure::Temp, 1)] {
                open(&mut m, measure);
                let device = Some(device);
                m.set_view(View { device, ..m.view });
                shot(&mut m, &format!("one-{measure:?}"), Some(DEVICE));
                m.on_event(&Event::Action(DEVICE));
                shot(&mut m, &format!("menu-{measure:?}"), None);
            }
            m.set_view(View {
                range: Range::Fixed(T0 + 60, T0 + 200),
                ..m.view
            });
            shot(&mut m, "past", None);
        }
    }
}
