use std::collections::HashMap;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;

use windows::Win32::UI::Input::KeyboardAndMouse::{VK_RETURN, VK_UP};

use super::draw::{tint, TINT};
use super::*;
use crate::apps::Shown;
use crate::facts::{Facts, Sign};
use crate::ui::gallery::{self, DEFAULT, SMALLEST};
use crate::ui::gfx::Gfx;
use crate::ui::graph::tests::contrast;
use crate::ui::kit::mix;
use crate::ui::list::WINDOWS;
use crate::ui::monitor::tests::{open, LARGE};
use crate::ui::parts::MARGIN;
use crate::ui::screens::Screen;
use crate::ui::theme::{resolve, Accent, Mode, Theme};
use crate::ui::widgets::{MenuItem, Ui, Widget};

/// `gallery::desk`: Explorer is app 3 there, and the first of these is 35.
const CLAUDE: u32 = 35;
const NODE: u32 = 36;
const BASH: u32 = 37;
const CMD: u32 = 38;
const SHOP: u32 = 39;
const GAME: u32 = 40;

pub fn proc_of(pid: u32, parent: u32, app: u32, cpu: u64, mb: u64) -> ProcNow {
    ProcNow {
        key: ProcKey {
            pid,
            start: i64::from(pid) + 134_113_000_000_000_000,
        },
        parent,
        app,
        cpu: cpu as u16,
        mem_kb: mb << 10,
        more: Some(ProcMore {
            cpu: cpu * 1000,
            threads: 12 + pid % 7,
            handles: 200 + pid % 300,
            prio: 8,
            ..ProcMore::default()
        }),
    }
}

fn learn(shared: &Shared, path: &str, name: &str, signer: &str) -> u32 {
    let mut reg = lock(&shared.apps);
    let id = reg.intern(path);
    let facts = Facts {
        name: name.into(),
        company: signer.into(),
        signer: signer.into(),
        sign: if signer.is_empty() {
            Sign::None
        } else {
            Sign::Valid
        },
        ..Facts::default()
    };
    reg.set_facts(id, &facts);
    id
}

/// A PC with about so many processes: that of the gallery, with an app that has started many
/// programs, and a shop with a game.
fn crowd(n: usize) -> Arc<Shared> {
    let shared = gallery::desk(true);
    for (id, path, name, signer) in [
        (CLAUDE, r"C:\Apps\Claude\claude.exe", "Claude", "Anthropic"),
        (NODE, r"C:\Apps\node\node.exe", "Node.js", "Node"),
        (BASH, r"C:\Apps\Git\bash.exe", "Git Bash", ""),
        (
            CMD,
            r"C:\Windows\System32\cmd.exe",
            "Command Processor",
            "Microsoft Windows",
        ),
        (SHOP, r"C:\Apps\Shop\shop.exe", "Game Shop", "Shop Ltd"),
        (GAME, r"C:\Games\Rally\rally.exe", "Rally", "Fast Games"),
    ] {
        assert_eq!(learn(&shared, path, name, signer), id);
    }
    let explorer = lock(&shared.live)
        .proc_now
        .iter()
        .find(|p| p.app == 3)
        .unwrap()
        .key
        .pid;
    let mut new = Vec::new();
    for k in 0..9 {
        let parent = if k == 0 { explorer } else { 20_000 };
        new.push(proc_of(
            20_000 + k * 4,
            parent,
            CLAUDE,
            210 / (k as u64 + 1),
            420 / (k as u64 + 1),
        ));
    }
    for k in 0..9 {
        new.push(proc_of(20_100 + k * 4, 20_004, BASH, 2, 9));
        new.push(proc_of(
            20_200 + k * 4,
            20_100 + k * 4,
            NODE,
            30 + 11 * k as u64,
            96 + 20 * k as u64,
        ));
    }
    for k in 0..3 {
        new.push(proc_of(20_300 + k * 4, 20_200, CMD, 0, 4));
        new.push(proc_of(20_400 + k * 4, 20_300 + k * 4, NODE, 6, 44));
    }
    new.push(proc_of(21_000, explorer, SHOP, 25, 310));
    new.push(proc_of(21_004, 21_000, SHOP, 5, 120));
    new.push(proc_of(21_008, 21_000, GAME, 900, 2600));
    let mut live = lock(&shared.live);
    let used: HashMap<u32, Entry> = live.now.iter().map(|e| (e.id, *e)).collect();
    let sums = live.proc_now.iter().fold(HashMap::new(), |mut all, p| {
        *all.entry(p.app).or_insert(0u64) += p.mem_kb.max(1);
        all
    });
    for (i, p) in live.proc_now.iter_mut().enumerate() {
        p.key.start = 134_113_000_000_000_000 + i as i64;
        let Some(e) = used.get(&p.app) else { continue };
        let part = |i: usize| e.v[i] * p.mem_kb.max(1) / sums[&p.app];
        p.more = Some(ProcMore {
            cpu: part(A_CPU) * 1000,
            read: part(A_DISK_R),
            write: part(A_DISK_R) / 4,
            rx: part(A_NET_RX),
            tx: part(A_NET_RX) / 9,
            gpu: part(A_GPU),
            vram_kb: part(A_GPU) * 400,
            threads: 4 + p.key.pid % 40,
            handles: 90 + p.key.pid % 900,
            prio: if [18, 28].contains(&p.app) { 4 } else { 8 },
        });
        p.cpu = part(A_CPU) as u16;
    }
    live.proc_now.extend(new);
    let more = n.saturating_sub(live.proc_now.len());
    drop(live);
    for k in 0..more as u32 {
        let app = 41 + k / 3;
        if k % 3 == 0 {
            let path = format!(r"C:\Apps\Tool {app}\tool.exe");
            assert_eq!(learn(&shared, &path, &format!("Tool {app}"), "Tools"), app);
        }
        let parent = if k % 3 == 0 {
            explorer
        } else {
            30_000 + k / 3 * 12
        };
        let p = proc_of(
            30_000 + k * 4,
            parent,
            app,
            (k % 5).into(),
            u64::from(k % 90) + 3,
        );
        lock(&shared.live).proc_now.push(p);
    }
    let mut live = lock(&shared.live);
    live.proc_now.truncate(n.max(5));
    live.procs = live.proc_now.iter().map(|p| (p.key, p.app)).collect();
    let sum = |f: &dyn Fn(&ProcNow) -> u64| live.proc_now.iter().map(f).sum::<u64>();
    let threads = sum(&|p| p.more.unwrap().threads.into());
    let handles = sum(&|p| p.more.unwrap().handles.into());
    let mut energy: Vec<Entry> = live.now.clone();
    energy.push(Entry {
        id: GAME,
        ..Entry::default()
    });
    energy.last_mut().unwrap().v[A_ENERGY] = 410;
    live.now = energy;
    for (i, row) in live.ring.iter_mut().enumerate() {
        row.sys.v[S_PROCS] = Some(n as u64 - ((299 - i as u64) / 40 % 3));
        row.sys.v[S_THREADS] = Some(threads);
        row.sys.v[S_HANDLES] = Some(handles);
    }
    let titled = |pid: u32, title: &str, hung: bool| {
        let title = title.into();
        (pid, Shown { title, hung })
    };
    *lock(&shared.windows) = HashMap::from([
        titled(explorer, "Downloads", false),
        titled(1000, "Harbour map - Harbor Browser", false),
        titled(1400, "Summer - Video Editor", false),
        titled(20_000, "Claude", false),
        titled(21_000, "Shop", false),
        titled(21_008, "Rally", false),
        titled(1000 + 9 * 400, "Cloud Drive", true),
    ]);
    drop(live);
    // The backup is suspended.
    let state = crate::control::State {
        paused: true,
        ..Default::default()
    };
    lock(&shared.rules).apps.insert(25, state);
    shared
}

/// A monitor on this tab that is drawn and used as the window does.
struct Desk {
    m: Monitor,
    g: Gfx,
    ui: Ui,
    size: (f32, f32),
    t: Theme,
}

impl Desk {
    fn new(shared: &Arc<Shared>, size: (f32, f32)) -> Desk {
        let mut d = Desk {
            m: Monitor::open(shared.clone()),
            g: Gfx::offscreen(size.0 as u32, size.1 as u32, 96.0).unwrap(),
            ui: Ui::default(),
            size,
            t: resolve(Mode::Dark, Accent::Teal),
        };
        // The real windows of this PC have no place here.
        d.m.list.looker = crate::ui::list::Looker(Some(std::sync::mpsc::sync_channel(1).0));
        d.m.on_event(&Event::Tick);
        d.draw();
        d
    }

    fn draw(&mut self) {
        let (w, h) = self.size;
        self.g.begin(self.t.bg_bottom);
        self.ui.begin();
        self.m.draw(
            &mut self.g,
            &mut self.ui,
            rect(68.0, 44.0, w - 68.0, h - 44.0),
            &self.t,
        );
        self.g.end();
        // As `Window::draw` does with the focus.
        if self.ui.focus != self.m.focus {
            self.event(Event::Focus(self.ui.focus));
        }
    }

    fn event(&mut self, ev: Event) -> bool {
        let used = self.m.on_event(&ev);
        self.draw();
        used
    }

    fn focus(&mut self, id: u32) {
        self.ui.focus = Some(id);
        self.event(Event::Focus(Some(id)));
    }

    fn key(&mut self, vk: VIRTUAL_KEY) -> bool {
        self.event(Event::Key {
            vk: vk.0,
            ctrl: false,
            shift: false,
        })
    }

    fn tick(&mut self) {
        self.event(Event::Tick);
    }

    fn widget(&self, id: u32) -> Option<Widget> {
        self.ui.widgets.iter().find(|w| w.id == id).cloned()
    }

    /// What the window makes of a click.
    fn click(&mut self, id: u32) {
        let r = self.widget(id).unwrap_or_else(|| panic!("no {id:#x}")).rect;
        let (x, y) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
        self.m.on_event(&Event::MouseDown { x, y });
        self.focus(id);
        self.m.on_event(&Event::MouseUp { x, y });
        let action = self.widget(id).map_or(0, |w| w.action);
        if action != 0 {
            self.event(Event::Action(action));
        }
    }

    /// The rows, by app.
    fn rows(&self) -> Vec<u32> {
        let row = |l: &Line| match l {
            Line::Row(i) => Some(self.m.list.rows[*i].app),
            _ => None,
        };
        self.m.list.lines.iter().filter_map(row).collect()
    }

    /// The processes of the open row.
    fn open(&self) -> Vec<u32> {
        let one = |l: &Line| match l {
            Line::Proc(i, _) => Some(self.m.list.procs.lines[*i].key.pid),
            _ => None,
        };
        self.m.list.lines.iter().filter_map(one).collect()
    }

    fn table(&self) -> &State {
        &self.m.list.table
    }

    fn set(&mut self, key: &str, value: &str) {
        lock(&self.m.shared.settings).insert(key.into(), value.into());
        (self.m.list.old, self.m.list.resort) = (true, true);
        self.draw();
    }

    fn cols(&self) -> Vec<Col> {
        self.table().places_x.iter().map(|c| c.0).collect()
    }

    /// All of Windows is shown, so every process has a row.
    fn all(&mut self) {
        self.m.list.hide = false;
        self.set("hide_windows", "0");
    }
}

/// Which row each process is in, for processes without anything else.
fn tops(procs: &[ProcNow], gone: &[ProcNow], windows: &[u32]) -> Vec<u32> {
    places(procs, gone, windows, &[])
        .iter()
        .map(|p| p.top)
        .collect()
}

/// App 3 starts everything. `known`: number, path, maker, and whether it shows windows.
fn places(
    procs: &[ProcNow],
    gone: &[ProcNow],
    windows: &[u32],
    known: &[(u32, &str, &str, bool)],
) -> Vec<group::Place> {
    let explorer = format!(r"{}\explorer.exe", crate::apps::windows_dir());
    let explorer = (3, explorer.as_str(), "Microsoft Corporation", true);
    let known = known
        .iter()
        .chain([&explorer])
        .map(|&(app, path, maker, gui)| {
            let meta = crate::apps::AppMeta {
                path: path.into(),
                publisher: maker.into(),
                gui,
                ..Default::default()
            };
            (app, group::Kin::of(&meta))
        });
    let kin: HashMap<u32, group::Kin> = known.collect();
    let rule = group::Rule {
        grouped: true,
        windows: &windows.iter().copied().collect(),
        kin: &|app| kin.get(&app),
    };
    group::places(procs, gone, &rule)
}

/// A launcher that starts a shop in the tray and a game, as on the PC of the user.
#[test]
fn an_app_in_the_tray_is_not_what_has_started_it() {
    const LAUNCHER: u32 = 50;
    let known = [
        (
            LAUNCHER,
            r"Z:\smooth\smooth.exe",
            "Smooth contributors",
            true,
        ),
        (51, r"C:\Steam\steam.exe", "Valve Corporation", true),
        (
            52,
            r"C:\Steam\bin\steamwebhelper.exe",
            "Valve Corporation",
            true,
        ),
        (53, r"D:\Library\PUBG\ExecPubg.exe", "KRAFTON, Inc.", true),
        (54, r"D:\Library\PUBG\Win64\TslGame.exe", "", true),
        (55, r"C:\nodejs\node.exe", "Node.js", false),
        (
            56,
            r"C:\WebView\msedgewebview2.exe",
            "Microsoft Corporation",
            true,
        ),
        (57, r"D:\Smooth tools\bar.exe", "smooth Contributors", true),
        (58, r"C:\Java\javaw.exe", "Oracle", true),
        (59, r"C:\Office\excel.exe", "Microsoft Corporation", true),
        (
            60,
            &format!(r"{}\System32\cmd.exe", crate::apps::windows_dir()),
            "Microsoft Corporation",
            false,
        ),
        (61, "Bare.exe", "", true),
        (
            62,
            r"C:\Steam\steamapps\common\dota\dota2.exe",
            "Valve Corporation",
            true,
        ),
    ];
    let all = [
        at(1, 1, 0, 3),
        at(2, 2, 1, LAUNCHER),
        at(3, 3, 2, 51),
        at(4, 4, 3, 52),
        at(5, 5, 3, 53),
        // The game starts itself once more, and only that one has the window.
        at(6, 6, 5, 54),
        at(7, 7, 6, 54),
        // These stay: for a console, a part of the window, the same maker, a runtime.
        at(8, 8, 2, 55),
        at(9, 9, 2, 56),
        at(10, 10, 8, 57),
        at(11, 11, 2, 58),
        // Through a tool of Windows, from the same maker as that.
        at(12, 12, 2, 60),
        at(13, 13, 12, 59),
        at(14, 14, 2, 61),
        at(15, 15, 3, 62),
    ];
    let tops = |windows: &[u32]| -> Vec<u32> {
        let places = places(&all, &[], windows, &known);
        places.iter().map(|p| p.top).collect()
    };
    let l = LAUNCHER;
    assert_eq!(
        tops(&[]),
        [3, l, 51, 51, 53, 53, 53, l, l, l, l, l, 59, l, 51]
    );
    // With their windows: that of Steam is Steam, its games are not.
    assert_eq!(
        tops(&[2, 4, 7, 15]),
        [3, l, 51, 51, 53, 54, 54, l, l, l, l, l, 59, l, 62]
    );
}

fn at(pid: u32, start: i64, parent: u32, app: u32) -> ProcNow {
    ProcNow {
        key: ProcKey { pid, start },
        ..proc_of(pid, parent, app, 0, 1)
    }
}

#[test]
fn what_an_app_started_is_in_its_row() {
    // Explorer starts Claude, which starts bash, node and cmd, and Claude again below them.
    let tree = [
        at(1, 1, 0, 3),
        at(2, 2, 1, CLAUDE),
        at(3, 3, 2, BASH),
        at(4, 4, 3, NODE),
        at(5, 5, 4, CMD),
        at(6, 6, 5, CLAUDE),
        // Another bash, from Explorer.
        at(7, 7, 1, BASH),
    ];
    assert_eq!(
        tops(&tree, &[], &[]),
        [3, CLAUDE, CLAUDE, CLAUDE, CLAUDE, CLAUDE, BASH]
    );
    // The middle has ended: those below stay. When it was never seen, they are on their own.
    let left = [tree[0], tree[1], tree[4], tree[5]];
    let gone = [tree[2], tree[3]];
    assert_eq!(tops(&left, &gone, &[]), [3, CLAUDE, CLAUDE, CLAUDE]);
    assert_eq!(tops(&left, &[], &[]), [3, CLAUDE, CMD, CMD]);
    let places = places(&left, &gone, &[], &[]);
    assert_eq!(places[2].above, Some(1), "the next one that runs");
    // The top itself has ended: its row goes on.
    assert_eq!(tops(&tree[2..4], &tree[1..2], &[]), [CLAUDE, CLAUDE]);
    // The ID of the parent belongs to a newer process now.
    let newer = [at(3, 90, 1, GAME), tree[3]];
    assert_eq!(tops(&newer, &[], &[]), [GAME, NODE]);
    assert_eq!(tops(&newer, &tree[1..3], &[]), [GAME, CLAUDE]);
}

#[test]
fn a_program_with_a_window_has_its_own_row() {
    let all = [
        at(1, 1, 0, SHOP),
        at(2, 2, 1, SHOP),
        at(3, 3, 2, GAME),
        at(4, 4, 3, NODE),
    ];
    assert_eq!(tops(&all, &[], &[1, 2, 3]), [SHOP, SHOP, GAME, GAME]);
    assert_eq!(tops(&all, &[], &[1, 2]), [SHOP; 4]);
    // Two with the same start that name each other: no endless way.
    let ring = [at(1, 5, 2, SHOP), at(2, 5, 1, GAME)];
    let places = places(&ring, &[], &[], &[]);
    assert_eq!(group::tree(&[0, 1], &places).len(), 2);
    // What we have started is not a part of us.
    let own = at(std::process::id(), 1, 0, NODE);
    assert_eq!(
        tops(&[own, at(2, 2, own.key.pid, GAME)], &[], &[]),
        [NODE, GAME]
    );
}

#[test]
fn only_programs_of_windows_start_everything() {
    let meta = |path: &str| crate::apps::AppMeta {
        path: path.into(),
        ..Default::default()
    };
    let dir = crate::apps::windows_dir();
    for file in [
        r"explorer.exe",
        r"System32\svchost.exe",
        r"System32\services.exe",
    ] {
        assert!(
            group::starts_all(&meta(&format!(r"{dir}\{file}"))),
            "{file}"
        );
    }
    assert!(group::starts_all(&meta("System")));
    assert!(!group::starts_all(&meta(r"C:\Bad\explorer.exe")));
    assert!(!group::starts_all(&meta(&format!(
        r"{dir}\System32\cmd.exe"
    ))));
}

#[test]
fn rows_are_the_sum_of_their_processes_and_all_rows_the_total() {
    let shared = crowd(300);
    let mut d = Desk::new(&shared, DEFAULT);
    d.all();
    let live = lock(&shared.live).proc_now.clone();
    let sum = |f: &dyn Fn(&ProcNow) -> u64| live.iter().map(f).sum::<u64>();
    let t = d.table();
    let of = |f: &dyn Fn(&Vals) -> u64| t.rows.values().map(|r| f(&r.vals)).sum::<u64>();
    let more = |f: fn(&ProcMore) -> u64| sum(&|p| f(p.more.as_ref().unwrap()));
    assert_eq!(of(&|v| v.cpu), more(|m| m.cpu));
    assert_eq!(of(&|v| v.mem_kb), sum(&|p| p.mem_kb));
    assert_eq!(of(&|v| v.read + v.write), more(|m| m.read + m.write));
    assert_eq!(of(&|v| v.rx + v.tx), more(|m| m.rx + m.tx));
    assert_eq!(of(&|v| v.gpu), more(|m| m.gpu));
    assert_eq!(of(&|v| v.threads), more(|m| m.threads.into()));
    let count: usize = t.rows.values().map(|r| r.procs.len()).sum();
    assert_eq!(count, 300, "each process is in one row");
    // Energy is that of the apps which have a process.
    let runs: HashSet<u32> = live.iter().map(|p| p.app).collect();
    let now = lock(&shared.live).now.clone();
    let used = now.iter().filter(|e| runs.contains(&e.id));
    let energy: u64 = used.map(|e| e.v[A_ENERGY] * 100).sum();
    assert_eq!(of(&|v| v.power), energy);
    // Claude with 24 programs of others, and the game apart from the shop.
    let row = &t.rows[&CLAUDE];
    assert_eq!((row.procs.len(), row.others), (33, 24));
    assert_eq!(t.rows[&GAME].procs.len(), 1);
    assert_eq!(t.rows[&SHOP].procs.len(), 2);
    assert!(!t.rows.contains_key(&NODE));
    // Without grouping each app is a row, and nothing is lost.
    d.event(Event::Action(GROUP));
    let t = d.table();
    assert_eq!(t.rows[&CLAUDE].procs.len(), 9);
    assert_eq!(t.rows[&NODE].procs.len(), 12);
    let count: usize = t.rows.values().map(|r| r.procs.len()).sum();
    assert_eq!(count, 300);
}

#[test]
fn every_column_orders_both_ways_and_equal_ones_stay() {
    let shared = crowd(300);
    let mut d = Desk::new(&shared, (4000.0, 959.0));
    d.all();
    let all: Vec<&str> = ALL.iter().map(|c| c.key()).collect();
    d.set(COLUMNS_KEY, &all.join(" "));
    assert_eq!(d.cols().len(), ALL.len() - 1);
    for col in ALL {
        d.click(HEAD + col as u32);
        let first = d.rows();
        let sort = d.table().sort;
        assert_eq!((sort.col, sort.down), (col, true));
        for _ in 0..3 {
            d.m.list.resort = true;
            d.tick();
            assert_eq!(d.rows(), first, "{col:?} is not at rest");
        }
        if col.is_value() {
            let v = |app: &u32| d.table().value(col, &d.table().rows[app].vals, *app);
            let values: Vec<_> = first.iter().map(|a| v(a).map(|v| v / col.step())).collect();
            let sorted = values
                .windows(2)
                .all(|w| w[0] >= w[1].map(|v| v.saturating_sub(1)));
            assert!(sorted, "{col:?} {values:?}");
        }
        d.click(HEAD + col as u32);
        assert!(!d.table().sort.down);
        if col.asks() {
            continue; // nobody knows it of processes that are made up
        }
        assert_ne!(d.rows(), first, "{col:?} the other way");
        let head = d.widget(HEAD + col as u32).unwrap();
        assert!(head.selected && head.value.contains("first") | head.value.contains("from"));
    }
}

#[test]
fn nothing_moves_under_the_pointer() {
    let shared = crowd(300);
    let mut d = Desk::new(&shared, DEFAULT);
    d.click(TWISTS.start + CLAUDE);
    let (rows, open) = (d.rows(), d.open());
    let list = d.m.layout.list;
    d.event(Event::MouseMove {
        x: list.x + 40.0,
        y: list.y + 60.0,
    });
    let change = |shared: &Shared| {
        for p in &mut lock(&shared.live).proc_now {
            let more = p.more.as_mut().unwrap();
            more.cpu = 999_000 - more.cpu.min(999_000);
        }
    };
    change(&shared);
    // One of the open row ends, another one starts.
    lock(&shared.live).proc_now.retain(|p| p.key.pid != 20_208);
    let new = proc_of(26_000, 20_000, NODE, 4000, 1);
    lock(&shared.live).proc_now.push(new);
    d.tick();
    assert_eq!((d.rows(), d.open()), (rows.clone(), open.clone()));
    let ended = |p: &crate::ui::procs::Proc| p.key.pid == 20_208 && p.ended();
    assert!(d.m.list.procs.lines.iter().any(ended));
    // Once the pointer is away.
    d.event(Event::MouseLeave);
    d.m.list.used = None;
    d.tick();
    assert_ne!(d.rows(), rows);
    assert!(d.open().contains(&26_000) && !d.open().contains(&20_208));
}

#[test]
fn columns_leave_and_come_back() {
    let shared = crowd(60);
    let mut d = Desk::new(&shared, DEFAULT);
    assert_eq!(d.cols(), FIRST[1..], "all of them at the first size");
    assert!(d.table().name_w >= NAME_MIN);
    let mut last = d.cols().len();
    let w = |d: &mut Desk, w: f32| {
        d.size.0 = w;
        d.draw();
        d.cols()
    };
    for width in (500..853).rev().step_by(20) {
        let cols = w(&mut d, width as f32);
        assert!(cols.len() <= last && d.table().name_w >= NAME_MIN);
        assert!(cols.contains(&Cpu) && cols.contains(&Mem), "{width}");
        assert_eq!(d.table().side_most, 0.0);
        let left = LEAVE.iter().take_while(|c| !cols.contains(c)).count();
        assert_eq!(left, FIRST.len() - 1 - cols.len(), "in their order");
        last = cols.len();
    }
    assert!(last < FIRST.len() - 1);
    assert_eq!(w(&mut d, 853.0), FIRST[1..]);
    // Those the user has chosen stay, and are scrolled.
    d.event(Event::Action(SHOW + Path as u32));
    d.event(Event::Action(SHOW + Status as u32));
    assert!(d.cols().contains(&Path) && !d.cols().contains(&Status));
    assert!(w(&mut d, 640.0).contains(&Pid));
    let most = d.table().side_most;
    assert!(most > 100.0);
    d.focus(HEAD + Path as u32);
    assert_eq!(d.table().side, most, "scrolled into view");
    assert!(d.widget(HEAD + Path as u32).unwrap().rect.w > 40.0);
    let name = d.widget(HEAD).unwrap().rect;
    assert_eq!(name.x, 68.0 + MARGIN, "the name stands still");
    let bar = d.table().bar;
    d.event(Event::MouseDown {
        x: bar.x + 2.0,
        y: bar.y + 4.0,
    });
    assert_eq!(d.table().side, 0.0);
    d.event(Event::MouseMove { x: 900.0, y: bar.y });
    assert_eq!(d.table().side, most);
    d.event(Event::MouseUp { x: 900.0, y: bar.y });
    // Back to the first ones.
    d.event(Event::Action(STANDARD));
    assert_eq!(w(&mut d, 853.0), FIRST[1..]);
}

#[test]
fn a_name_gets_the_room_that_no_status_needs() {
    let shared = crowd(300);
    let mut d = Desk::new(&shared, DEFAULT);
    d.m.list.table_turn(&shared, CLAUDE, true);
    d.draw();
    let (wide, cpu) = (d.table().name_w, d.widget(HEAD + Cpu as u32).unwrap().rect);
    // One of the row is unsigned nine times: it is said once.
    let said = |d: &Desk| {
        let t = d.table();
        let lines = d.m.list.procs.lines.iter();
        lines
            .filter(|p| t.line_text(Status, p, t.at(p.key)).contains("Unsigned"))
            .count()
    };
    assert_eq!(said(&d), 1);
    lock(&shared.windows).clear();
    lock(&shared.rules).apps.clear();
    shared
        .rules_gen
        .fetch_add(1, std::sync::atomic::Ordering::Release);
    d.m.list.resort = true;
    d.tick();
    d.tick();
    assert!(d.table().name_w > wide + 10.0);
    let now = d.widget(HEAD + Cpu as u32).unwrap().rect;
    assert_eq!(now, cpu, "the values stay where they are");
}

#[test]
fn columns_and_widths_are_remembered() {
    let shared = crowd(60);
    let mut d = Desk::new(&shared, DEFAULT);
    let edge = d.widget(GRIP + Cpu as u32).unwrap().rect;
    let (x, y, was) = (edge.x + 5.0, edge.y + 8.0, d.table().width_of(Cpu));
    d.event(Event::MouseDown { x, y });
    d.event(Event::MouseMove { x: x + 31.0, y });
    assert!(d.m.list.dragged(), "no other work meanwhile");
    d.event(Event::MouseUp { x: x + 31.0, y });
    assert_eq!(d.table().width_of(Cpu), was + 31.0);
    d.focus(GRIP + Name as u32);
    d.key(VK_LEFT);
    d.event(Event::Action(SHOW + Threads as u32));
    let saved = lock(&shared.settings)[COLUMNS_KEY].clone();
    assert!(saved.contains(&format!("cpu:{}", was + 31.0)), "{saved}");
    let again = Desk::new(&shared, DEFAULT);
    assert_eq!(again.table().cols, d.table().cols);
    assert_eq!(again.table().width_of(Cpu), was + 31.0);
    // A double click makes it fit again.
    let edge = d.widget(GRIP + Cpu as u32).unwrap().rect;
    let (x, y) = (edge.x + 5.0, edge.y + 8.0);
    for _ in 0..2 {
        d.event(Event::MouseDown { x, y });
        d.event(Event::MouseUp { x, y });
    }
    assert!(d.table().width_of(Cpu) < was + 31.0);
    // A right click beside the names of the columns lets choose them, too.
    lock(&shared.settings).insert(COLUMNS_KEY.into(), "name:200 cpu memory".into());
    d.draw();
    let head = d.table().head;
    let (x, y) = (head.x + head.w - 20.0, head.y + 20.0);
    assert_eq!(d.ui.hit(x, y), None, "there is nothing");
    d.event(Event::Context { id: 0, x, y });
    let menu = d.ui.menu.take().expect("a menu");
    assert_eq!((menu.anchor.x, menu.anchor.y), (x, y));
    let gpu = MenuItem::new(Gpu.title(), SHOW + Gpu as u32).checked(false);
    assert!(menu.items.contains(&gpu));
    let below = head.y + head.h + 400.0;
    d.event(Event::Context { id: 0, x, y: below });
    assert!(d.ui.menu.is_none(), "only in the head");
    // The name takes the free room again.
    d.event(Event::Action(SHOW + Threads as u32));
    lock(&shared.settings).insert(COLUMNS_KEY.into(), "name:200 cpu memory".into());
    d.draw();
    assert_eq!(d.table().name_w, 200.0);
    let edge = d.widget(GRIP + Name as u32).unwrap().rect;
    let (x, y) = (edge.x + 5.0, edge.y + 8.0);
    for _ in 0..2 {
        d.event(Event::MouseDown { x, y });
        d.event(Event::MouseUp { x, y });
    }
    d.draw();
    assert!(d.table().name_w > 400.0);
    assert!(!lock(&shared.settings)[COLUMNS_KEY].contains("name:"));

    let load = |text: &str| Cols::load(text);
    for bad in [
        "",
        "   ",
        "x:y",
        "name",
        "name:9999",
        "\u{fffd}:1 ::: 7",
        "CPU",
    ] {
        assert!(load(bad).standard(), "{bad:?}");
    }
    let odd = load("pid:-5 cpu:999999 cpu memory:1 net:70000 what disk:4e3 user:799");
    assert_eq!(odd.on, [Name, Cpu, Mem, Disk, Net, Pid, User]);
    assert_eq!(odd.widths, HashMap::from([(Mem, WIDTHS.0), (User, 799.0)]));
    assert_eq!(load(&odd.save()), odd);
    // Every column has a name of its own.
    let keys: HashSet<&str> = ALL.iter().map(|c| c.key()).collect();
    assert_eq!(keys.len(), ALL.len());
    assert!(ALL.iter().enumerate().all(|(i, c)| *c as usize == i));
    assert!(ALL.len() <= 32, "their widgets have 32 IDs each");
}

#[test]
fn search_finds_programs_and_ids() {
    let shared = crowd(300);
    let mut d = Desk::new(&shared, DEFAULT);
    let typed = |d: &mut Desk, text: &str| {
        d.m.list.clear_search();
        d.focus(SEARCH_ID);
        for c in text.chars() {
            d.event(Event::Char(c));
        }
    };
    typed(&mut d, "node.js");
    assert_eq!(d.rows(), [CLAUDE]);
    let said = d.widget(LIST_ROWS.start + CLAUDE).unwrap().value;
    assert!(said.contains("with Node.js (12)"), "{said}");
    typed(&mut d, "20208");
    assert_eq!(d.rows(), [CLAUDE]);
    assert_eq!(d.table().picked.unwrap().pid, 20_208);
    assert!(d.open().contains(&20_208));
    assert!(
        d.widget(LIST_PROCS.start + 20_208).is_some(),
        "it is in view"
    );
    typed(&mut d, "2100");
    assert_eq!(d.rows(), [GAME, SHOP], "IDs that begin with it");
    typed(&mut d, "no such thing");
    assert!(d.rows().is_empty());
}

#[test]
fn works_with_the_keyboard_alone() {
    let shared = crowd(60);
    lock(&shared.live).proc_now.extend([
        proc_of(20_000, 0, CLAUDE, 9000, 90),
        proc_of(20_004, 20_000, NODE, 100, 9),
        proc_of(20_008, 20_000, BASH, 50, 9),
    ]);
    let mut d = Desk::new(&shared, DEFAULT);
    d.focus(SEARCH_ID);
    assert!(d.key(VK_DOWN));
    assert_eq!(d.ui.focus, Some(LIST_ROWS.start + CLAUDE));
    assert!(d.key(VK_RIGHT));
    assert_eq!(d.open(), [20_000, 20_004, 20_008]);
    for pid in [20_000, 20_004] {
        d.key(VK_DOWN);
        assert_eq!(d.ui.focus, Some(LIST_PROCS.start + pid));
        assert_eq!(d.table().picked.unwrap().pid, pid);
    }
    let key = d.table().picked.unwrap();
    d.key(VK_DELETE);
    assert_eq!(d.m.commands(), [Cmd::Act(NODE, Verb::KillOne(key))]);
    // Enter, as the window sends it.
    d.key(VK_RETURN);
    let row = d.widget(LIST_PROCS.start + 20_004).unwrap();
    d.event(Event::Action(row.action));
    assert_eq!(d.m.commands(), [Cmd::Open(Panel::App(NODE))]);
    d.key(VK_LEFT);
    assert_eq!(d.ui.focus, Some(LIST_ROWS.start + CLAUDE));
    assert_eq!((d.table().picked, d.open()), (None, vec![]));
    d.key(VK_DELETE);
    assert_eq!(d.m.commands(), [Cmd::Act(CLAUDE, Verb::EndRow)]);
    assert!(d.key(VK_DOWN) && d.key(VK_UP));
    assert_eq!(d.ui.focus, Some(LIST_ROWS.start + CLAUDE));
    // The menu key opens the menu of the row.
    let r = d.widget(LIST_ROWS.start + CLAUDE).unwrap().rect;
    d.event(Event::Context {
        id: LIST_ROWS.start + CLAUDE,
        x: r.x,
        y: r.y,
    });
    assert!(matches!(
        d.m.commands()[..],
        [Cmd::RowMenu { app: CLAUDE, .. }]
    ));
}

#[test]
fn a_click_selects_and_a_second_one_opens_the_details() {
    let shared = crowd(300);
    let mut d = Desk::new(&shared, DEFAULT);
    let end = d.widget(super::super::END).unwrap();
    assert!(!end.enabled && end.name == "End", "nothing is selected");
    d.click(LIST_ROWS.start + GAME);
    assert_eq!(d.m.list.selected, Some(GAME));
    assert_eq!(d.m.commands(), []);
    let at = d.widget(super::super::END).unwrap().rect;
    assert_eq!(at, end.rect);
    d.click(LIST_ROWS.start + CLAUDE);
    assert_eq!(d.m.commands(), [], "a click on another one");
    assert_eq!(
        d.widget(super::super::END).unwrap().rect,
        at,
        "it does not move"
    );
    let note = d.widget(super::super::SUSPEND).unwrap();
    assert_eq!(note.value, "Only Claude, not what it started");
    d.click(LIST_ROWS.start + CLAUDE);
    assert_eq!(d.m.commands(), [Cmd::Open(Panel::App(CLAUDE))]);
    d.click(super::super::END);
    assert_eq!(d.m.commands(), [Cmd::Act(CLAUDE, Verb::EndRow)]);
    d.click(super::super::SUSPEND);
    assert_eq!(d.m.commands(), [Cmd::Act(CLAUDE, Verb::Suspend)]);
}

#[test]
fn what_is_selected_is_never_a_newer_process() {
    let shared = crowd(300);
    let mut d = Desk::new(&shared, DEFAULT);
    d.click(TWISTS.start + CLAUDE);
    d.click(LIST_PROCS.start + 20_004);
    let key = d.table().picked.unwrap();
    // It ends, and Windows gives its ID to another one at once.
    {
        let mut live = lock(&shared.live);
        live.proc_now.retain(|p| p.key != key);
        let mut new = proc_of(20_004, 20_000, NODE, 0, 1);
        new.key.start += 5;
        live.proc_now.push(new);
    }
    // While it is held it is shown as ended, and nothing can be done with it.
    d.tick();
    assert_eq!(d.table().picked, Some(key));
    assert!(!d.widget(super::super::END).unwrap().enabled);
    d.key(VK_DELETE);
    assert_eq!(d.m.commands(), []);
    d.event(Event::MouseLeave);
    (d.m.list.used, d.m.list.resort) = (None, true);
    d.tick();
    assert_eq!((d.table().picked, d.m.list.selected), (None, Some(CLAUDE)));
    assert_eq!(d.ui.focus, Some(LIST_ROWS.start + CLAUDE));
}

#[test]
fn nothing_is_done_while_the_tab_is_not_seen() {
    let shared = crowd(300);
    let mut d = Desk::new(&shared, DEFAULT);
    assert!(shared.want_procs.load(Relaxed));
    assert!(!d.table().procs.is_empty());
    open(&mut d.m, Measure::Cpu);
    d.tick();
    assert!(!shared.want_procs.load(Relaxed));
    assert!(d.table().procs.is_empty() && d.table().rows.is_empty());
    assert!(d.widget(HEAD).is_none());
    open(&mut d.m, Measure::Procs);
    d.tick();
    assert!(shared.want_procs.load(Relaxed) && d.rows().contains(&CLAUDE));
    drop(d);
    assert!(!shared.want_procs.load(Relaxed));
}

#[test]
fn the_graph_opens_and_the_other_tabs_keep_their_time() {
    let shared = crowd(60);
    let mut d = Desk::new(&shared, DEFAULT);
    assert_eq!(d.m.layout.graph.h, 0.0);
    let line = d.widget(crate::ui::monitor::HEADLINE).unwrap();
    assert_eq!(line.name.split(',').next(), Some("60 processes"));
    open(&mut d.m, Measure::Cpu);
    let hour = View {
        range: Range::Live(3600),
        ..d.m.view
    };
    d.m.set_view(hour);
    open(&mut d.m, Measure::Procs);
    d.draw();
    assert_eq!(d.m.view.range, LIVE);
    open(&mut d.m, Measure::Cpu);
    assert_eq!(d.m.view.range, hour.range);
    open(&mut d.m, Measure::Procs);
    d.draw();
    d.event(Event::Action(FOLD));
    assert!(d.m.layout.graph.h > 100.0);
    assert_eq!(lock(&shared.settings)[GRAPH_KEY], "1");
    let again = Desk::new(&shared, DEFAULT);
    assert!(again.m.layout.graph.h > 100.0);
    d.event(Event::Action(FOLD));
    assert_eq!(d.m.layout.graph.h, 0.0);
    // A moment of this tab is on its graph.
    let t = lock(&shared.live).ring[200].t;
    d.event(Event::Moment {
        t,
        measure: Measure::Procs,
    });
    assert!(d.m.layout.graph.h > 100.0);
}

#[test]
fn values_can_be_read_on_every_tint() {
    for mode in [Mode::Light, Mode::Dark] {
        for accent in Accent::ALL {
            let t = resolve(mode, accent);
            for ground in [t.bg_top, t.bg_bottom] {
                for chosen in [0.0, 0.1] {
                    let ground = mix(ground, t.text, chosen);
                    let full = mix(ground, t.accent, TINT);
                    let c = contrast(t.text, full);
                    assert!(c >= 4.5, "{mode:?} {accent:?} {c}");
                }
            }
        }
    }
    let mut sys = SysVals::default();
    sys.v[S_MEM_TOTAL] = Some(1000);
    assert_eq!(tint(Cpu, 0, &sys), 0.0);
    assert_eq!(tint(Mem, 1000, &sys), 1.0);
    assert_eq!(tint(Vram, 5, &sys), 0.0, "of an unknown whole");
    assert!(tint(Cpu, 2500, &sys) < tint(Cpu, 5000, &sys));
}

/// Pictures of what the plan asks for.
#[test]
#[ignore = "writes pictures to the temp folder"]
fn table_visual() {
    let dark = resolve(Mode::Dark, Accent::Teal);
    let light = resolve(Mode::Light, Accent::Teal);
    let high = crate::ui::monitor::tests::contrast();
    let shot = |name: &str, n: usize, size, zoom, t: &Theme, open: &[u32], sort: Option<Col>| {
        let shared = crowd(n);
        let mut d = Desk::new(&shared, size);
        if let Some(col) = sort {
            d.event(Event::Action(HEAD + col as u32));
        }
        for app in open {
            d.m.list.table_turn(&shared, *app, true);
        }
        d.draw();
        gallery::frame(
            &format!("table-{name}"),
            crate::ui::screens::Page::Monitor,
            &mut d.m,
            None,
            size,
            zoom,
            t,
        );
    };
    let large = (1400.0, 900.0);
    shot("5", 5, DEFAULT, 100, &dark, &[], None);
    shot("60", 60, DEFAULT, 100, &dark, &[], None);
    shot("300", 300, DEFAULT, 100, &dark, &[], None);
    shot("open", 300, DEFAULT, 100, &dark, &[CLAUDE], None);
    shot("name-60", 60, DEFAULT, 100, &dark, &[], Some(Name));
    shot("name-light", 60, DEFAULT, 100, &light, &[3], Some(Name));
    shot("name-high", 60, DEFAULT, 150, &high, &[], Some(Name));
    shot("open-150", 300, DEFAULT, 150, &dark, &[CLAUDE], None);
    shot("light", 300, DEFAULT, 100, &light, &[CLAUDE], None);
    shot("high", 300, DEFAULT, 100, &high, &[CLAUDE], None);
    shot("small", 300, SMALLEST, 100, &dark, &[], None);
    shot("small-150", 300, SMALLEST, 150, &light, &[CLAUDE], None);
    shot("large", 300, large, 100, &dark, &[CLAUDE], None);
    for col in FIRST {
        shot(col.key(), 300, DEFAULT, 100, &dark, &[], Some(col));
    }
    let shared = crowd(300);
    let more = "name status cpu memory disk net gpu vram power threads handles priority pid user publisher";
    lock(&shared.settings).insert(COLUMNS_KEY.into(), more.into());
    let mut d = Desk::new(&shared, large);
    d.m.list.table_turn(&shared, CLAUDE, true);
    let page = crate::ui::screens::Page::Monitor;
    gallery::frame("table-more", page, &mut d.m, None, large, 100, &dark);
    // Names longer than their column, and the keyboard on an open row.
    lock(&shared.settings).insert(
        COLUMNS_KEY.into(),
        "name:190 status cpu memory disk pid".into(),
    );
    for (name, zoom, t) in [
        ("focus", 100, &dark),
        ("focus-150", 150, &dark),
        ("focus-light", 100, &light),
    ] {
        let mut d = Desk::new(&shared, DEFAULT);
        d.m.list.table_turn(&shared, CLAUDE, true);
        d.click(LIST_ROWS.start + CLAUDE);
        let front = gallery::Front {
            focus: Some(LIST_ROWS.start + CLAUDE),
            ..gallery::Front::default()
        };
        let name = format!("table-{name}");
        gallery::frame_with(&name, page, &mut d.m, None, DEFAULT, zoom, t, front);
    }
    let mut d = Desk::new(&shared, DEFAULT);
    d.focus(LIST_ROWS.start + CLAUDE);
    d.m.on_event(&Event::Context {
        id: HEAD + 2,
        x: 500.0,
        y: 210.0,
    });
    gallery::frame("table-side", page, &mut d.m, None, DEFAULT, 100, &light);
    lock(&shared.settings).insert(COLUMNS_KEY.into(), "x".into());
    lock(&shared.settings).insert(GRAPH_KEY.into(), "1".into());
    let mut d = Desk::new(&shared, DEFAULT);
    gallery::frame("table-graph", page, &mut d.m, None, DEFAULT, 100, &dark);
}

/// The menu of a row and the question before it ends.
#[test]
#[ignore = "writes pictures to the temp folder"]
fn table_menu_visual() {
    use crate::ui::actions::Flow;
    use crate::ui::gallery::Front;
    let shared = crowd(300);
    let page = crate::ui::screens::Page::Monitor;
    let t = resolve(Mode::Dark, Accent::Teal);
    let mut flow = Flow::new(&shared);
    let owner = LIST_ROWS.start + CLAUDE;
    let menu = flow.row_menu(CLAUDE, owner, rect(260.0, 270.0, 0.0, 0.0));
    flow.act(CLAUDE, Verb::EndRow);
    let dialog = match flow.commands().pop() {
        Some(Cmd::Ask(d)) => d,
        other => panic!("{other:?}"),
    };
    let fronts = [
        (
            "menu",
            Front {
                menu,
                ..Front::default()
            },
        ),
        (
            "end",
            Front {
                dialog: Some(dialog),
                ..Front::default()
            },
        ),
    ];
    for (name, front) in fronts {
        let mut d = Desk::new(&shared, DEFAULT);
        d.click(owner);
        let name = format!("table-{name}");
        gallery::frame_with(&name, page, &mut d.m, None, DEFAULT, 100, &t, front);
    }
}

/// Time for a second and a frame, and the memory for it.
#[test]
#[ignore = "measures"]
fn table_speed() {
    for (n, size) in [(300, DEFAULT), (1000, DEFAULT), (1000, LARGE)] {
        let shared = crowd(n);
        let mut d = Desk::new(&shared, size);
        d.m.list.table_turn(&shared, CLAUDE, true);
        let (mut ticks, mut frames) = (Vec::new(), Vec::new());
        let us = |from: Instant| from.elapsed().as_secs_f64() * 1e6;
        for _ in 0..200 {
            let start = Instant::now();
            d.m.on_event(&Event::Tick);
            super::super::update(&mut d.m);
            ticks.push(us(start));
            let start = Instant::now();
            d.draw();
            frames.push(us(start));
        }
        let mid = |mut v: Vec<f64>| {
            v.sort_by(f64::total_cmp);
            v[v.len() / 2]
        };
        println!(
            "{n} processes at {size:?}: second {:.0} us, frame {:.0} us",
            mid(ticks),
            mid(frames)
        );
    }
}

#[test]
fn windows_programs_are_left_out_by_the_app_at_the_top() {
    let shared = crowd(300);
    let mut d = Desk::new(&shared, DEFAULT);
    assert!(!d.rows().contains(&14), "Service Host");
    assert!(d.rows().contains(&CLAUDE), "with programs of Windows in it");
    assert!(d.m.list.lines.contains(&Line::Windows));
    d.event(Event::Action(WINDOWS));
    assert!(d.rows().contains(&14));
}

/// As in the Task Manager of Windows. By a value there are no groups.
#[test]
fn by_name_the_rows_are_in_groups() {
    use crate::apps::AppKind::{self, App, Background, Windows};
    let shared = crowd(300);
    let mut d = Desk::new(&shared, (1200.0, 4000.0));
    let heads = |d: &Desk| -> Vec<AppKind> {
        let head = |l: &Line| match l {
            Line::Head(kind) => Some(*kind),
            _ => None,
        };
        d.m.list.lines.iter().filter_map(head).collect()
    };
    let kinds = |d: &Desk| -> Vec<(AppKind, String)> {
        let row = |l: &Line| match l {
            Line::Row(i) => {
                let row = &d.m.list.rows[*i];
                Some((row.kind, row.name.to_lowercase()))
            }
            _ => None,
        };
        d.m.list.lines.iter().filter_map(row).collect()
    };
    assert_eq!(heads(&d), []);
    d.click(HEAD + Name as u32);
    assert_eq!(heads(&d), [App, Background]);
    assert_eq!(d.m.list.lines.last(), Some(&Line::Windows), "its heading");
    let all = kinds(&d);
    assert!(all.is_sorted_by_key(|r| (r.0 as u8, r.1.clone())));
    let apps = all.iter().filter(|r| r.0 == App).count();
    let said = |d: &Desk, kind: AppKind| {
        let id = crate::ui::list::HEAD + kind as u32;
        d.widget(id).unwrap().name
    };
    assert_eq!(said(&d, App), format!("Apps ({apps})"));
    assert!(d
        .widget(WINDOWS)
        .unwrap()
        .name
        .starts_with("Windows processes ("));
    // A row is an app too if only a helper in it has the window.
    let claude = |d: &Desk| kinds(d).into_iter().find(|r| r.1 == "claude").unwrap().0;
    {
        let mut windows = lock(&shared.windows);
        windows.remove(&20_000);
        windows.insert(20_100, Shown::default());
    }
    (d.m.list.old, d.m.list.resort) = (true, true);
    d.draw();
    assert_eq!(claude(&d), Background, "that one is an app of its own then");
    lock(&shared.windows).insert(20_004, Shown::default());
    (d.m.list.old, d.m.list.resort) = (true, true);
    d.draw();
    assert_eq!(claude(&d), App);

    // The other way around the groups stay, and the names in them turn.
    d.click(HEAD + Name as u32);
    let turned = kinds(&d);
    assert!(turned.is_sorted_by_key(|r| r.0 as u8) && turned[0].1 > turned[1].1);
    // The programs of Windows, shown below their heading or with one of their own.
    d.event(Event::Action(WINDOWS));
    assert_eq!(heads(&d), [App, Background]);
    assert_eq!(kinds(&d).last().unwrap().0, Windows);
    d.all();
    assert_eq!(heads(&d), [App, Background, Windows]);
    assert!(said(&d, Windows).starts_with("Windows processes ("));
    d.click(HEAD + Cpu as u32);
    assert_eq!(heads(&d), []);
}
