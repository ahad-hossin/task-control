//! The film and the pictures of the README: the real window, moved by a script, over a painted
//! wallpaper. No window is opened, and nothing of this PC is shown, read or changed: the apps are
//! those of `world`. `tools/film.ps1` runs both and makes the files.

use std::io::Write as _;
use std::os::windows::process::CommandExt as _;
use std::process::{Child, Command, Stdio};

use super::*;
use crate::alerts::Cause;
use crate::recorder::NewAlert;
use crate::ui::monitor::Monitor;
use crate::ui::motion::Spring;
use crate::ui::{installed, system};
use crate::uninstall::{Notes, Step};
use stage::{logo, words, Pane, Shot, Sprite, Stage};
use world::World;

mod stage;
mod world;

/// The window, in DIPs.
const SIZE: (f32, f32) = (960.0, 620.0);
const WHITE: Color = Color(0xFFFF_FFFF);
const SOFT: Color = Color(0xFFBF_E3E6);
const CLAIM: &str = "Light. Permanent history. Open source.";
const CAMERA: Spring = Spring {
    omega: 6.4,
    zeta: 1.0,
};
const HAND: Spring = Spring {
    omega: 9.5,
    zeta: 1.0,
};
const FADE: Spring = Spring {
    omega: 9.0,
    zeta: 1.0,
};

/// The real page, which the film can ask where a moment is on its graph.
struct Seen(Rc<RefCell<Monitor>>);

impl Screen for Seen {
    fn draw(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
        self.0.borrow_mut().draw(g, ui, r, t);
    }

    fn draw_over(&mut self, g: &mut Gfx, ui: &mut Ui, r: Rect, t: &Theme) {
        self.0.borrow_mut().draw_over(g, ui, r, t);
    }

    fn over(&self, r: Rect) -> Option<Rect> {
        self.0.borrow().over(r)
    }

    fn floats(&self) -> bool {
        self.0.borrow().floats()
    }

    fn on_event(&mut self, ev: &Event) -> bool {
        self.0.borrow_mut().on_event(ev)
    }

    fn on_reply(&mut self, id: u64, reply: Reply) -> bool {
        self.0.borrow_mut().on_reply(id, reply)
    }

    fn commands(&mut self) -> Vec<Cmd> {
        take(&mut self.0.borrow_mut().commands)
    }
}

/// The real window over the made-up PC.
struct Set {
    world: World,
    win: Window,
    monitor: Rc<RefCell<Monitor>>,
    g: Gfx,
    scale: f32,
    /// What shows through it in the light and in the dark theme.
    glass: [Vec<u8>; 2],
}

impl Set {
    fn new(scale: f32, stage: &Stage) -> Set {
        let world = World::new();
        let (apps, alerts) = (world.installed(), world.alerts());
        let monitor = Rc::new(RefCell::new(Monitor::open(world.shared.clone())));
        let mine = monitor.clone();
        let make = Make {
            page: Box::new(move |p, shared| match p {
                Page::Monitor => Some(Box::new(Seen(mine.clone()))),
                // The real ones read what this PC has.
                Page::System => Some(system::tests::played(shared, &STARTUP)),
                Page::Apps => Some(installed::tests::played(shared, apps.clone())),
                Page::Notifications => Some(notifications::tests::played(shared, alerts.clone())),
                p => screens::page(p, shared),
            }),
            ..Make::all()
        };
        let mut win = Window::new(world.shared.clone(), make, Some((96.0 * scale) as u32));
        (win.active, win.glass, win.clear) = (true, true, true);
        let (w, h) = ((SIZE.0 * scale) as u32, (SIZE.1 * scale) as u32);
        let g = Gfx::offscreen_clear(w, h, 96.0 * scale).expect("gfx");
        world::icons(&mut win.ui, scale);
        let px = (20.0 * scale).round() as u32;
        for (i, a) in world.installed().iter().enumerate() {
            let icon = world::icon_of(&a.name, scale);
            win.ui.icons.fill(0xA000_0000 + i as u32, px, Some(icon));
        }
        for (i, a) in STARTUP.iter().enumerate() {
            let icon = world::icon_of(a.0, scale);
            win.ui.icons.fill(0x8000_0000 + i as u32, px, Some(icon));
        }
        let size = (w as usize, h as usize);
        let glass = [false, true].map(|dark| stage.glass(size, scale, dark));
        let mut set = Set {
            world,
            win,
            monitor,
            g,
            scale,
            glass,
        };
        set.theme(true);
        set
    }

    fn theme(&mut self, dark: bool) {
        let mode = if dark { Mode::Dark } else { Mode::Light };
        self.win.mode = mode;
        update_saved(|s| s.mode = Some(mode)); // for Settings
        self.win.theme = theme::resolve(mode, Accent::Teal).on_glass();
    }

    /// Hands around what the threads have answered.
    fn answers(&mut self, now: i64) {
        if self.world.obey(now) {
            self.world.now(now);
            self.win.handle(WM_TICK, WPARAM(0), LPARAM(0));
        }
        self.world.settle();
        self.win.take_replies();
        self.win.obey();
    }

    fn draw(&mut self) {
        self.win.dirty = true;
        self.win.draw(&mut self.g, SIZE, false);
        assert!(!self.g.end());
        self.win.tell_focus();
        self.win.obey();
        self.g
            .lay_over(&self.glass[usize::from(self.win.theme.dark)]);
    }

    /// Draws until every question of the pages is answered.
    fn rest(&mut self, now: i64) {
        self.win.handle(WM_TICK, WPARAM(0), LPARAM(0));
        for _ in 0..5 {
            self.draw();
            self.answers(now);
        }
        self.draw();
    }

    fn pane(&self) -> Pane<'_> {
        Pane {
            px: self.g.drawn(),
            wide: (SIZE.0 * self.scale) as usize,
            scale: self.scale,
            size: SIZE,
            low: 0.0,
            alpha: 1.0,
        }
    }

    /// The middle of the widget with this name, or whose name begins like this. The control of a
    /// row comes after the row.
    fn find(&self, name: &str) -> (f32, f32) {
        let all = self.win.ui.active().iter();
        let seen = |w: &&Widget| w.rect.h > 0.0 && w.name.starts_with(name);
        let exact = all.clone().rfind(|w| seen(w) && w.name == name);
        let Some(w) = exact.or_else(|| all.clone().find(seen)) else {
            let names: Vec<_> = all.map(|w| w.name.as_str()).collect();
            panic!("no {name} in {names:#?}");
        };
        (w.rect.x + w.rect.w / 2.0, w.rect.y + w.rect.h / 2.0)
    }

    fn press(&mut self, name: &str) {
        let (x, y) = self.find(name);
        self.win.mouse_move(x, y);
        self.win.mouse_down(x, y);
        self.win.mouse_up(x, y);
        self.win.obey();
        self.draw(); // what is pressed next may be new
    }
}

/// What starts with that PC: name, maker, and whether it is on.
const STARTUP: [(&str, &str, bool); 6] = [
    ("Chat Room", "Fieldstone", true),
    ("Cloud Drive", "Driftwood", true),
    ("Keyboard Lights", "Tidewater Audio", true),
    ("Mail Room", "Fieldstone", true),
    ("Music Room", "Tidewater Audio", true),
    ("Update Helper", "Harbor Labs", true),
];

// --- The film ---

/// The size of the picture. The files are made from it.
const PICTURE: (usize, usize) = (1920, 1080);

/// All of the window, with room for the caption.
const WIDE: Shot = Shot {
    z: 1.4,
    x: SIZE.0 / 2.0,
    y: (540.0 - 42.0) / 1.4,
};

/// For the website: the window alone, from edge to edge.
const BARE: (usize, usize) = (1920, 1240);
const ALONE: Shot = Shot {
    z: 2.0,
    x: SIZE.0 / 2.0,
    y: SIZE.1 / 2.0,
};

struct Film {
    set: Set,
    stage: Stage,
    /// Seconds shown so far.
    t: f64,
    fps: f64,
    begin: Instant,
    /// The last second whose values the window has.
    second: i64,
    /// Logarithm of the zoom, and the point in the middle.
    camera: [Animated; 3],
    /// The tip of the pointer, in the window, and how far it is seen.
    hand: [Animated; 3],
    press: Animated,
    /// Where and when something was clicked.
    clicked: ((f32, f32), f64),
    /// Captions, with when each comes and when it goes.
    captions: Vec<(Sprite, f64, f64)>,
    /// What the window showed when the scene changed, and when that was.
    before: Option<(Vec<u8>, f64)>,
    shown: Vec<u8>,
    /// How much of the window is in the light theme, from the left.
    light: Animated,
    /// How dark it is behind the caption.
    shade: Animated,
    /// How far the window has gone away for the last picture, and when that began.
    away: Animated,
    last: f64,
    /// The window as it is in the first picture, and whether that is shown again.
    first: Vec<u8>,
    again: bool,
    title: Vec<(Sprite, f32)>,
    /// What the camera sees when it stands still.
    wide: Shot,
    out: Child,
}

/// Springs come to rest a thousandth away from the end, which must not be seen either.
const FINE: f32 = 1000.0;

/// The same for the camera: it stands still as soon as a quarter of a pixel is left, because each
/// picture in which everything moves makes the file larger.
const NEAR: f32 = 3.0;

impl Film {
    fn new(name: &str, picture: (usize, usize), wide: Shot) -> Film {
        let fps = std::env::var("TASKCONTROL_FPS").map_or(60.0, |v| v.parse().unwrap());
        let stage = Stage::new(picture, wide);
        let mut set = Set::new(2.5, &stage);
        let begin = Instant::now();
        motion::set_clock(begin);
        set.rest(set.world.plot.start);
        set.press("CPU");
        set.rest(set.world.plot.start);
        motion::set_on(true);
        let new = |v: f32| Animated::new(v);
        let mut mark = logo(168, &set.win.theme);
        mark.px.shrink_to_fit();
        let title = vec![
            (mark, 250.0),
            (words("Task Control", 124.0, 700, WHITE), 452.0),
            (words(CLAIM, 50.0, 500, SOFT), 650.0),
        ];
        let file = folder().join(format!("{name}.mkv"));
        let size = format!("{}x{}", picture.0, picture.1);
        let out = Command::new("ffmpeg")
            .args(["-y", "-v", "error", "-f", "rawvideo", "-pix_fmt", "bgr24"])
            .args(["-s", &size, "-r", &fps.to_string(), "-i", "-"])
            // Without any loss: what does not move is then the same in each picture, and costs nothing
            // in the files made from this one.
            .args(["-c:v", "libx264rgb", "-preset", "ultrafast", "-qp", "0"])
            .arg(file)
            .stdin(Stdio::piped())
            .creation_flags(windows::Win32::System::Threading::CREATE_NO_WINDOW.0)
            .spawn()
            .expect("ffmpeg has to be on the PATH");
        Film {
            set,
            stage,
            t: 0.0,
            fps,
            begin,
            second: 0,
            camera: [new(0.0), new(0.0), new(0.0)],
            hand: [new(700.0), new(540.0), new(0.0)],
            press: new(0.0),
            clicked: ((0.0, 0.0), -9.0),
            captions: Vec::new(),
            before: None,
            shown: Vec::new(),
            light: new(0.0),
            shade: new(FINE),
            away: new(0.0),
            last: f64::MAX / 2.0,
            first: Vec::new(),
            again: false,
            title,
            wide,
            out,
        }
    }

    fn now(&self) -> i64 {
        self.set.world.plot.start + self.t as i64
    }

    // --- What the script says ---

    /// Moves the camera to `x`, `y` of the window, `zoom` times as near as in `WIDE`.
    fn look(&mut self, zoom: f32, x: f32, y: f32) {
        let to = [zoom.ln(), (x - WIDE.x) / 400.0, (y - WIDE.y) / 400.0];
        for (a, to) in self.camera.iter_mut().zip(to) {
            a.go(to * NEAR, CAMERA);
        }
    }

    /// Says it once the caption before it has gone.
    fn say(&mut self, text: &str) {
        assert!(text.split(' ').count() <= 6, "{text}");
        self.hush();
        let from = match self.captions.last() {
            Some(last) => last.2 + 0.1,
            None if self.t == 0.0 => -1.0, // the first picture has it
            None => self.t,
        };
        self.captions
            .push((words(text, 60.0, 700, WHITE), from, f64::MAX));
    }

    /// The caption goes.
    fn hush(&mut self) {
        if let Some(last) = self.captions.last_mut() {
            last.2 = last.2.min(self.t + 0.15);
        }
    }

    fn point(&mut self, (x, y): (f32, f32)) {
        self.hand[0].go(x, HAND);
        self.hand[1].go(y, HAND);
        self.hand[2].go(FINE, FADE);
    }

    fn point_at(&mut self, name: &str) {
        let at = self.set.find(name);
        self.point(at);
    }

    fn hide_hand(&mut self) {
        self.hand[2].go(0.0, FADE);
    }

    fn click(&mut self) {
        let (x, y) = (self.hand[0].target(), self.hand[1].target());
        self.set.win.mouse_move(x, y);
        self.set.win.mouse_down(x, y);
        self.press.go(FINE, motion::FEEDBACK);
        self.clicked = ((x, y), self.t);
        self.run(0.1);
        self.set.win.mouse_up(x, y);
        self.set.win.obey();
        self.press.go(0.0, motion::FEEDBACK);
    }

    /// Goes to a widget and clicks it.
    fn use_it(&mut self, name: &str, way: f64) {
        self.point_at(name);
        self.run(way);
        self.click();
    }

    /// The scene changes: what the window shows now fades into what comes.
    fn cut(&mut self) {
        self.before = Some((self.shown.clone(), self.t));
    }

    /// The values of this second.
    fn tick(&mut self) {
        self.second = self.now();
        self.set.world.now(self.second);
        self.set.win.handle(WM_TICK, WPARAM(0), LPARAM(0));
    }

    fn run(&mut self, secs: f64) {
        let end = self.t + secs;
        while self.t + 0.5 / self.fps < end {
            self.frame();
        }
    }

    // --- Pictures ---

    fn frame(&mut self) {
        motion::set_clock(self.begin + Duration::from_secs_f64(self.t));
        let now = self.now();
        if now > self.second {
            self.tick();
        }
        self.set.answers(now);
        let [x, y, seen] = self.hand.each_mut().map(|a| a.value());
        if seen > 0.0 {
            self.set.win.mouse_move(x, y);
        }
        let light = self.light.value() / FINE;
        self.set.draw();
        let wide = (SIZE.0 * self.set.scale) as usize;
        self.shown.clear();
        self.shown.extend_from_slice(self.set.g.drawn());
        if light > 0.0 {
            self.set.theme(false);
            self.set.draw();
            let to = ((light * 1.04 * wide as f32) as usize).min(wide);
            let rows = self.shown.chunks_exact_mut(wide * 4);
            for (row, bright) in rows.zip(self.set.g.drawn().chunks_exact(wide * 4)) {
                row[..to * 4].copy_from_slice(&bright[..to * 4]);
                // The edge between the two.
                for p in row[to * 4..].chunks_exact_mut(4).take(5) {
                    p.copy_from_slice(&[0xD6, 0xD4, 0x5A, 255]);
                }
            }
            self.set.theme(true);
        }
        if self.first.is_empty() {
            self.first.clone_from(&self.shown);
        }
        let mut px = match self.again {
            true => self.first.clone(),
            false => self.shown.clone(),
        };
        const CUT: f64 = 0.32;
        if let Some((old, at)) = self.before.take_if(|b| self.t - b.1 < CUT) {
            let part = ((self.t - at) / CUT) as f32;
            let part = (part * part * (3.0 - 2.0 * part) * 256.0) as u32;
            for (p, o) in px.iter_mut().zip(&old) {
                *p = ((u32::from(*p) * part + u32::from(*o) * (256 - part)) >> 8) as u8;
            }
            self.before = Some((old, at));
        } else {
            self.before = None;
        }
        self.paint(&px, wide, (x, y), seen / FINE);
        let to = self.out.stdin.as_mut().unwrap();
        to.write_all(&self.stage.px).expect("ffmpeg has ended");
        self.t += 1.0 / self.fps;
    }

    fn paint(&mut self, px: &[u8], wide: usize, hand: (f32, f32), seen: f32) {
        let [z, x, y] = self.camera.each_mut().map(|a| a.value() / NEAR);
        let shot = Shot {
            z: self.wide.z * z.exp(),
            x: self.wide.x + x * 400.0,
            y: self.wide.y + y * 400.0,
        };
        let away = self.away.value() / FINE;
        let pane = Pane {
            px,
            wide,
            scale: self.set.scale,
            size: SIZE,
            low: away * 260.0,
            alpha: (1.0 - away * 1.15).clamp(0.0, 1.0),
        };
        let (w, h) = (self.stage.size.0 as f32, self.stage.size.1 as f32);
        let t = self.t;
        self.captions.retain(|c| c.2 > t);
        let ease = |from: f64, to: f64| {
            let x = ((t - from) / (to - from)).clamp(0.0, 1.0) as f32;
            x * x * (3.0 - 2.0 * x)
        };
        // The shade stays while one takes the place of another.
        self.shade
            .go(if self.captions.is_empty() { 0.0 } else { FINE }, FADE);
        let under = self.shade.value() / FINE;
        // Little where only the wallpaper is, much where the window goes on behind the caption.
        let need = 0.42 + 0.5 * (z / 0.25).clamp(0.0, 1.0);
        let pane = (pane.alpha > 0.0).then_some(&pane);
        self.stage.paint(shot, pane, under * need);
        let on = |(x, y): (f32, f32)| {
            let (x, y) = (x - shot.x, y - shot.y);
            (x * shot.z + w / 2.0, y * shot.z + h / 2.0)
        };
        let ring = ((self.t - self.clicked.1) / 0.45) as f32;
        if ring < 1.0 {
            self.stage.ring(on(self.clicked.0), ring);
        }
        if seen > 0.0 {
            let press = self.press.value() / FINE;
            self.stage.pointer(on(hand), press, seen);
        }
        for (text, from, to) in &self.captions {
            let come = ease(*from, from + 0.3);
            let x = (w - text.wide as f32) / 2.0;
            let y = 950.0 + 14.0 * (1.0 - come);
            self.stage
                .lay(text, (x, y), come * (1.0 - ease(to - 0.15, *to)));
        }
        for (i, (s, y)) in self.title.iter().enumerate() {
            // Not before the window has gone, one after the other.
            let part = ease(
                self.last + 0.5 + i as f64 * 0.14,
                self.last + 0.95 + i as f64 * 0.14,
            );
            let part = part * (1.0 - ease(self.last + 2.25, self.last + 2.5));
            let x = (w - s.wide as f32) / 2.0;
            self.stage.lay(s, (x, y + 24.0 * (1.0 - part)), part);
        }
    }
}

#[test]
#[ignore = "writes the film of the README; run tools/film.ps1"]
fn film() {
    let mut f = Film::new("film", PICTURE, WIDE);
    let mark = |f: &Film, scene: &str| println!("{:5.1} s  {scene}", f.t);
    // As near as the whole width of the window can be seen.
    let near = |f: &mut Film| f.look(1.36, 480.0, 262.0);

    mark(&f, "the PC is slow, and Monitor names the app");
    f.say("PC slow? See what causes it.");
    f.run(0.8);
    near(&mut f);
    f.run(2.3);

    mark(&f, "back to the moment it began");
    f.say("Go back to any moment.");
    let began = f.set.world.plot.slow.0 + 6;
    let x = f.set.monitor.borrow().x_at(began);
    f.point((x - 170.0, 214.0));
    f.run(0.7);
    f.point((x, 200.0));
    f.run(0.7);
    f.click();
    f.run(0.8);
    f.use_it("1 day", 0.6);
    f.run(0.6);
    let x = f
        .set
        .monitor
        .borrow()
        .x_at(f.set.world.plot.start - 138 * 60);
    f.point((x, 200.0));
    f.run(0.7);
    f.click();
    f.run(0.8);

    mark(&f, "the list of processes, and one is ended");
    f.cut();
    f.set.press("5 min");
    f.set.press("Return to live");
    f.set.press("Processes");
    f.set.rest(f.now());
    f.say("End what slows it down.");
    f.use_it("Update Helper", 0.9);
    f.run(0.1);
    f.use_it("End", 0.6);
    f.run(0.4);
    f.use_it("End", 0.5);
    f.run(1.4);

    mark(&f, "a game, its frames, and why it stutters");
    f.cut();
    f.set.world.play();
    f.tick();
    f.set.press("GPU");
    f.set.press("1 hour");
    f.set.rest(f.now());
    f.say("Find out why games stutter.");
    f.look(1.36, 480.0, 385.0); // from the graph to the note at the bottom
    f.run(1.4);
    f.set.world.leave_game();
    f.set.world.stuttered();
    f.set.win.tell(&Notice::Alert(Box::new(NewAlert {
        id: 9,
        cause: Cause::Stutter,
        title: "Comet Courier stuttered".into(),
        text: String::new(),
        app: Some(world::GAME),
        act: None,
        more: 0,
    })));
    f.run(0.5);
    f.use_it("Show in Alerts", 0.7);
    f.look(1.36, 480.0, 235.0);
    f.run(2.0);

    mark(&f, "heat, power and what it costs");
    f.cut();
    f.set.press("Monitor");
    f.set.press("1 day");
    f.set.press("Temp");
    f.set.rest(f.now());
    f.say("Heat, watts and what they cost.");
    near(&mut f);
    f.run(0.9);
    f.use_it("Power", 0.5);
    f.run(0.6);
    f.use_it("Cost", 0.6);
    f.run(1.5);

    mark(&f, "something new starts with Windows, and is switched off");
    f.cut();
    f.set.win.close_panel(false);
    f.set.press("Events");
    f.set.rest(f.now());
    f.say("Something new? Switch it off.");
    near(&mut f);
    f.point((420.0, 143.0)); // the newest one
    f.run(1.3);
    f.use_it("System", 0.5);
    f.run(0.2);
    f.use_it("Update Helper", 0.7);
    f.run(0.8);

    mark(&f, "an app is uninstalled, with what it left");
    f.cut();
    f.set.press("Apps");
    let found = Step::Finds(world::leftovers(), Notes::default());
    f.set.world.step(found);
    f.set.win.send_all(&Event::QueryDone);
    f.set.rest(f.now());
    f.say("Uninstall apps, and their leftovers.");
    f.run(1.2);
    f.look(1.2, 480.0, 450.0);
    f.use_it("Remove 8", 0.7);
    f.run(0.3);
    f.use_it("Remove", 0.5);
    f.set.world.step(Step::Done(world::removed()));
    f.set.win.send_all(&Event::QueryDone);
    f.look(1.36, 480.0, 262.0);
    f.run(1.0);

    mark(&f, "both themes");
    f.cut();
    f.hide_hand();
    f.set.press("Monitor");
    f.set.press("CPU");
    f.set.rest(f.now());
    f.say("Dark or light, as you like.");
    f.look(1.0, WIDE.x, WIDE.y);
    f.run(0.5);
    f.light.go(FINE, CAMERA);
    f.run(1.5);

    mark(&f, "name and claim");
    f.hush();
    f.away.go(FINE, CAMERA);
    f.last = f.t;
    f.run(2.5);
    // It ends as it begins.
    f.light.set(0.0);
    f.again = true;
    f.say("PC slow? See what causes it.");
    f.away.go(0.0, HAND); // quick enough to stand still at the end, where the film begins again
    f.run(1.1);

    mark(&f, "end");
    wrap(f);
}

/// One clip of the website. It ends with the picture it began with, so that it can go round.
fn clip(f: &mut Film, name: &str, script: impl FnOnce(&mut Film)) {
    (f.before, f.again) = (None, false);
    f.first.clear();
    f.hand[2].set(0.0);
    f.shade.set(0.0);
    let from = f.t;
    script(f);
    f.hide_hand();
    f.cut();
    f.again = true;
    f.run(0.5);
    println!("CLIP {name} {from:.3} {:.3}", f.t);
}

/// Until the page shows what `world` says now. These pictures are in no clip.
fn ready(f: &mut Film) {
    f.tick();
    f.set.rest(f.now());
    f.run(1.1);
}

/// Turns the wheel under the pointer, a little in each picture.
fn scroll(f: &mut Film, notches: f32, secs: f64) {
    let count = (secs * f.fps).max(1.0) as usize;
    let (x, y) = (f.hand[0].target(), f.hand[1].target());
    for _ in 0..count {
        if let Some(place) = f.set.win.place(x, y) {
            let delta = notches / count as f32;
            f.set.win.send(place, &Event::Wheel { x, y, delta });
        }
        f.frame();
    }
}

fn wrap(mut f: Film) {
    drop(f.out.stdin.take());
    assert!(f.out.wait().unwrap().success());
}

#[test]
#[ignore = "writes clips of the website; run tools/film.ps1 -Site"]
fn site_monitor() {
    let mut f = Film::new("site-monitor", BARE, ALONE);
    let slow_from = |f: &mut Film, t: i64| {
        f.set.world.plot.slow = (t, i64::MAX);
        f.set.world.fill(f.set.world.plot.start - 1800);
        f.tick();
        // The page keeps what it has read until another range is chosen.
        f.set.press("1 hour");
        f.set.rest(f.now());
        f.set.press("5 min");
        ready(f);
    };
    let t = f.now() + 4;
    slow_from(&mut f, t);
    clip(&mut f, "live", |f| {
        f.run(6.2);
        f.point_at("Update Helper");
        f.run(2.4);
    });

    let t = f.set.world.plot.start - 74;
    slow_from(&mut f, t);
    clip(&mut f, "back", |f| {
        f.run(0.5);
        let x = f.set.monitor.borrow().x_at(f.set.world.plot.slow.0 + 6);
        f.point((x - 170.0, 214.0));
        f.run(1.0);
        f.point((x, 200.0));
        f.run(0.9);
        f.click();
        f.run(1.3);
        f.use_it("1 day", 0.8);
        f.run(0.9);
        let ago = f.set.world.plot.start - 138 * 60;
        let x = f.set.monitor.borrow().x_at(ago);
        f.point((x, 200.0));
        f.run(1.0);
        f.click();
        f.run(1.9);
    });

    f.set.press("5 min");
    f.set.press("Return to live");
    f.set.press("Processes");
    f.set.rest(f.now());
    clip(&mut f, "end", |f| {
        f.run(0.6);
        f.use_it("Update Helper", 1.0);
        f.run(0.4);
        f.use_it("End", 0.8);
        f.run(0.9);
        f.use_it("End", 0.7);
        f.run(2.2);
    });

    f.set.press("Memory");
    f.set.rest(f.now());
    clip(&mut f, "tabs", |f| {
        f.run(0.9);
        for tab in ["Disk", "GPU", "Net", "Temp"] {
            f.use_it(tab, 0.5);
            f.run(0.9);
        }
    });
    wrap(f);
}

#[test]
#[ignore = "writes clips of the website; run tools/film.ps1 -Site"]
fn site_game() {
    let mut f = Film::new("site-game", BARE, ALONE);
    f.set.world.plot.slow = (0, 0);
    f.set.world.play();
    f.set.press("GPU");
    f.set.press("1 hour");
    ready(&mut f);
    clip(&mut f, "game", |f| {
        f.run(1.8);
        f.set.world.leave_game();
        f.set.world.stuttered();
        f.set.win.tell(&Notice::Alert(Box::new(NewAlert {
            id: 9,
            cause: Cause::Stutter,
            title: "Comet Courier stuttered".into(),
            text: String::new(),
            app: Some(world::GAME),
            act: None,
            more: 0,
        })));
        f.run(0.7);
        f.use_it("Show in Alerts", 0.9);
        f.run(3.0);
    });

    f.set.press("Monitor");
    f.set.press("1 day");
    f.set.press("Temp");
    f.set.rest(f.now());
    clip(&mut f, "power", |f| {
        f.run(1.3);
        f.use_it("Power", 0.7);
        f.run(1.2);
        f.use_it("Cost", 0.8);
        f.run(2.6);
    });

    f.set.win.close_panel(false);
    f.set.press("CPU");
    f.set.win.open_panel(Panel::App(world::GAME));
    f.set.rest(f.now());
    clip(&mut f, "details", |f| {
        f.run(0.9);
        f.point((780.0, 420.0));
        f.run(0.8);
        scroll(f, -2.6, 1.6);
        f.run(1.8);
        scroll(f, 2.6, 1.2);
        f.run(0.5);
    });
    wrap(f);
}

#[test]
#[ignore = "writes clips of the website; run tools/film.ps1 -Site"]
fn site_pages() {
    let mut f = Film::new("site-pages", BARE, ALONE);
    f.set.world.plot.slow = (0, 0);
    f.tick();
    f.set.press("Events");
    f.set.rest(f.now());
    clip(&mut f, "events", |f| {
        f.run(0.6);
        f.point((420.0, 143.0));
        f.run(1.0);
        f.point((420.0, 260.0));
        f.run(1.0);
        f.click();
        f.run(2.6);
    });

    f.set.press("System");
    f.set.rest(f.now());
    clip(&mut f, "startup", |f| {
        f.run(0.8);
        f.use_it("Update Helper", 1.0);
        f.run(1.0);
        f.use_it("Keyboard Lights", 0.8);
        f.run(1.6);
    });

    f.set.press("Apps");
    let found = Step::Finds(world::leftovers(), Notes::default());
    f.set.world.step(found);
    f.set.win.send_all(&Event::QueryDone);
    f.set.rest(f.now());
    clip(&mut f, "uninstall", |f| {
        f.run(1.4);
        f.point((600.0, 420.0));
        f.run(0.7);
        scroll(f, -3.0, 0.8);
        f.use_it("Remove 8", 0.9);
        f.run(0.7);
        f.use_it("Remove", 0.7);
        f.set.world.step(Step::Done(world::removed()));
        f.set.win.send_all(&Event::QueryDone);
        f.run(2.4);
    });

    f.set.press("Monitor");
    f.set.press("CPU");
    f.set.press("1 day");
    f.set.rest(f.now());
    clip(&mut f, "themes", |f| {
        f.run(1.2);
        f.light.go(FINE, CAMERA);
        f.run(2.4);
        f.light.go(0.0, CAMERA);
        f.run(1.6);
    });

    f.light.set(0.0);
    f.set.press("Settings");
    f.set.rest(f.now());
    f.set.press("Look");
    f.set.rest(f.now());
    clip(&mut f, "look", |f| {
        f.run(0.8);
        for color in ["Purple", "Orange", "Pink", "Teal"] {
            f.use_it(&format!("Accent color: {color}"), 0.7);
            f.run(0.8);
        }
    });
    wrap(f);
}

/// Where the files go: `TASKCONTROL_FILM`, else with the other pictures.
fn folder() -> std::path::PathBuf {
    std::env::var_os("TASKCONTROL_FILM").map_or_else(out_dir, Into::into)
}

/// As PPM, which ffmpeg reads. Red first there. All of this file is only for tests; the attribute
/// says so to the test that lists every place the program writes to.
#[cfg(test)]
fn save(stage: &Stage, name: &str) {
    let mut out = format!("P6 {} {} 255\n", stage.size.0, stage.size.1).into_bytes();
    out.extend(stage.px.chunks_exact(3).flat_map(|p| [p[2], p[1], p[0]]));
    let path = folder().join(format!("{name}.ppm"));
    std::fs::write(&path, out).unwrap();
    println!("{}", path.display());
}

#[test]
#[ignore = "writes the pictures of the README; run tools/film.ps1"]
fn readme_pictures() {
    let shot = Shot {
        z: 2.0,
        x: SIZE.0 / 2.0,
        y: SIZE.1 / 2.0 + 6.0,
    };
    let mut stage = Stage::new((2160, 1460), shot);
    let mut set = Set::new(2.0, &stage);
    let now = set.world.plot.start;
    let mut take = |set: &mut Set, name: &str| {
        set.win.mouse_leave();
        set.rest(now);
        stage.paint(shot, Some(&set.pane()), 0.0);
        save(&stage, name);
    };
    set.rest(now);
    set.press("CPU");
    take(&mut set, "monitor-dark");
    banner(&set);
    set.theme(false);
    take(&mut set, "monitor-light");
    set.theme(true);
    set.press("Processes");
    take(&mut set, "processes");
    set.press("Events");
    take(&mut set, "events");
    // From here on nothing slows it, and the game runs.
    set.world.plot.slow = (0, 0);
    set.world.play();
    let now = now + 2;
    set.world.now(now);
    set.press("Monitor");
    set.win.open_panel(Panel::App(world::GAME));
    take(&mut set, "details");
    set.win.close_panel(false);
    set.world.stuttered();
    set.press("Alerts");
    take(&mut set, "alerts");
    set.press("Apps");
    set.world
        .step(Step::Finds(world::leftovers(), Notes::default()));
    set.win.send_all(&Event::QueryDone);
    take(&mut set, "uninstaller");
    set.press("Monitor");
    set.rest(now);
    set.press("Power");
    set.rest(now);
    set.press("Cost");
    take(&mut set, "power");
    set.win.close_panel(false);
    set.press("CPU");
    set.press("Settings");
    set.rest(now);
    set.press("Look");
    take(&mut set, "settings");
}

fn banner(set: &Set) {
    let shot = Shot {
        z: 1.6,
        x: 187.0,
        y: 235.0,
    };
    let mut stage = Stage::new((2560, 880), shot);
    stage.paint(shot, Some(&set.pane()), 0.0);
    let left = 150.0;
    stage.lay(&logo(132, &set.win.theme), (left, 196.0), 1.0);
    stage.lay(
        &words("Task Control", 118.0, 700, WHITE),
        (left - 6.0, 352.0),
        1.0,
    );
    for (i, line) in ["See what slows your PC. Stop it.", CLAIM]
        .iter()
        .enumerate()
    {
        let (size, ink) = [(50.0, WHITE), (36.0, SOFT)][i];
        let line = words(line, size, 500, ink);
        stage.lay(&line, (left, 546.0 + 84.0 * i as f32), 1.0);
    }
    save(&stage, "banner");
}
