//! The real window in a web page: the page hands over the mouse, the keys and the time, and the
//! window draws itself. The build puts this file into the app as `ui::window::web`.

use super::*;
use crate::ui::cost::unix_now;
use crate::ui::installed;
use world::World;

pub(crate) mod world;

struct App {
    world: World,
    win: Window,
    /// In pixels.
    px: (u32, u32),
    /// The last second whose values it has.
    second: i64,
    /// Theme and accent as the page has them.
    look: (bool, Accent),
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

fn with<T: Default>(f: impl FnOnce(&mut App) -> T) -> T {
    APP.with_borrow_mut(|app| app.as_mut().map(f).unwrap_or_default())
}

fn accent(n: u32) -> Accent {
    ACCENTS.get(n as usize).map_or(Accent::Teal, |a| a.2)
}

fn chosen_mode(dark: bool) -> Mode {
    if dark {
        Mode::Dark
    } else {
        Mode::Light
    }
}

impl App {
    /// Hands around what the threads would have answered meanwhile.
    fn answers(&mut self) {
        // An answer can lead to the next question.
        for _ in 0..6 {
            let was = lock(&self.world.shared.replies).len();
            if self.world.obey(self.second) {
                self.world.now(self.second);
                self.win.handle(WM_TICK, WPARAM(0), LPARAM(0));
            }
            crate::recorder::pump();
            if was == 0 && lock(&self.world.shared.replies).is_empty() {
                break;
            }
            self.win.take_replies();
            self.win.send_all(&Event::QueryDone);
            self.win.obey();
        }
    }

    /// Draws if anything has changed. True when it moves, so that another frame is wanted.
    fn frame(&mut self) -> bool {
        let now = unix_now();
        if now > self.second {
            // After the page was hidden for a while the seconds in between are made up for.
            for t in (self.second + 1).max(now - 5)..=now {
                self.world.next(t);
            }
            self.second = now;
            self.win.handle(WM_TICK, WPARAM(0), LPARAM(0));
        }
        self.answers();
        if !self.win.dirty && !self.win.moved {
            return false;
        }
        self.win.drawn = Some(Instant::now());
        let scale = self.win.scale();
        let Some(mut g) = self.win.gfx.take() else {
            return false;
        };
        let size = (self.px.0 as f32 / scale, self.px.1 as f32 / scale);
        self.win.draw(&mut g, size, false);
        g.end();
        self.win.gfx = Some(g);
        self.win.tell_focus();
        self.win.ui.icons.load(&self.world.shared);
        self.win.dirty |= self.win.ui.icons.take();
        self.win.obey();
        if motion::moving() {
            self.win.dirty = true;
        }
        self.win.dirty || self.win.moved
    }

    fn named(&self, len: usize) -> Option<u32> {
        ROOM.with_borrow(|r| {
            let name = String::from_utf8_lossy(&r[..len.min(r.len())]);
            let all = self.win.ui.active().iter();
            all.filter(|w| w.name.starts_with(&*name)).map(|w| w.id).next()
        })
    }

    fn set_look(&mut self, dark: bool, accent: Accent) {
        self.look = (dark, accent);
        update_saved(|s| {
            s.mode = Some(chosen_mode(dark));
            s.accents = [Some(accent); 2];
        });
        self.win.retheme();
        self.win.dirty = true;
    }
}

/// Opens the window with `w` by `h` pixels, `scale` for each DIP.
#[no_mangle]
extern "C" fn open(w: u32, h: u32, scale: f32, dark: bool, color: u32, animated: bool) {
    std::panic::set_hook(Box::new(|why| {
        let text = why.to_string();
        // SAFETY: the text outlives the call.
        unsafe { fail(text.as_ptr(), text.len()) };
    }));
    let mut world = World::new();
    crate::recorder::pump();
    motion::set_on(animated);
    let second = world.plot.start;
    world.now(second);
    let mut win = Window::new(world.shared.clone(), Make::all(), Some((96.0 * scale) as u32));
    (win.active, win.glass, win.clear) = (true, true, true);
    let mut g = Gfx::new(HWND::default(), 96.0 * scale).expect("it cannot fail");
    g.resize(w, h);
    win.gfx = Some(g);
    let mut app = App {
        world,
        win,
        px: (w, h),
        second,
        look: (dark, accent(color)),
    };
    app.set_look(dark, accent(color));
    app.answers();
    APP.set(Some(app));
}

#[no_mangle]
extern "C" fn size(w: u32, h: u32, scale: f32) {
    with(|a| {
        a.px = (w, h);
        let new = (96.0 * scale) as u32;
        let zoomed = a.win.dpi_override != Some(new);
        a.win.dpi_override = Some(new);
        if let Some(g) = &mut a.win.gfx {
            g.resize(w, h);
            if zoomed {
                g.set_dpi(new as f32);
            }
            g.forget();
        }
        a.win.dirty = true;
    });
}

#[no_mangle]
extern "C" fn frame() -> bool {
    with(App::frame)
}

/// The page has another theme or accent now.
#[no_mangle]
extern "C" fn set_look(dark: bool, color: u32) {
    with(|a| {
        if a.look != (dark, accent(color)) {
            a.set_look(dark, accent(color));
        }
    });
}

/// What was chosen in its Settings: the number of the accent, and 16 more when it is dark.
#[no_mangle]
extern "C" fn look() -> u32 {
    with(|a| {
        let (dark, mine) = (a.win.theme.dark, a.win.accents[usize::from(a.win.theme.dark)]);
        a.look = (dark, mine);
        let n = ACCENTS.iter().position(|c| c.2 == mine).unwrap_or(0);
        n as u32 + if dark { 16 } else { 0 }
    })
}

/// 0 moves, 1 presses, 2 lets go, 3 leaves, 4 asks for the menu.
#[no_mangle]
extern "C" fn pointer(what: u32, x: f32, y: f32) {
    with(|a| {
        match what {
            0 => a.win.mouse_move(x, y),
            1 => a.win.mouse_down(x, y),
            2 => a.win.mouse_up(x, y),
            3 => a.win.mouse_leave(),
            _ => {
                a.win.mouse_move(x, y);
                a.win.context(Some((x, y)));
            }
        }
        a.win.obey();
    });
}

thread_local! {
    /// Whether the wheel has moved something.
    pub static SCROLLED: Cell<bool> = const { Cell::new(false) };
}

/// False when nothing there can be scrolled any further, so that the page scrolls.
#[no_mangle]
extern "C" fn wheel(x: f32, y: f32, delta: f32) -> bool {
    with(|a| {
        let Some(place) = a.win.place(x, y).filter(|_| !a.win.popup_open()) else {
            return false;
        };
        SCROLLED.set(false);
        a.win.dirty |= a.win.send(place, &Event::Wheel { x, y, delta });
        a.win.obey();
        SCROLLED.get()
    })
}

/// False when the key is not for the window: Tab after its last control, or before its first.
#[no_mangle]
extern "C" fn key(vk: u32, ctrl: bool, shift: bool, again: bool) -> bool {
    with(|a| {
        const TAB: u32 = 9;
        let place = |a: &App| {
            let all = a.win.ui.active().iter().filter(|w| w.focusable() && w.tab);
            let all: Vec<u32> = all.map(|w| w.id).collect();
            a.win.ui.focus.and_then(|id| all.iter().position(|w| *w == id))
        };
        let before = place(a);
        a.win.key(vk as u16, ctrl, shift, again);
        a.win.obey();
        if vk != TAB || a.win.popup_open() {
            return true;
        }
        // It would begin again at the other end.
        match (before, place(a)) {
            (Some(from), Some(to)) if (to < from) != shift => {
                a.win.ui.focus = None;
                a.win.dirty = true;
                false
            }
            _ => true,
        }
    })
}

#[no_mangle]
extern "C" fn key_up(vk: u32) {
    with(|a| a.win.key_up(vk as u16));
}

#[no_mangle]
extern "C" fn char(unit: u32) {
    with(|a| a.win.char(unit as u16));
}

/// What lies under the pointer: 0 nothing, 1 something to click, 2 text to edit.
#[no_mangle]
extern "C" fn cursor() -> u32 {
    with(|a| {
        let hot = a.win.ui.hot.and_then(|id| a.win.ui.get(id));
        match hot {
            Some(w) if is_edit(w) => 2,
            Some(_) => 1,
            None => 0,
        }
    })
}

#[link(wasm_import_module = "web")]
extern "C" {
    /// For screen readers: what has the focus.
    fn say(text: *const u8, len: usize);
    /// The last words before it stops for good.
    fn fail(text: *const u8, len: usize);
}

/// Tells what has the focus: its name and its value.
#[no_mangle]
extern "C" fn speak() {
    let text = with(|a| {
        let w = a.win.ui.focused();
        w.map_or(String::new(), |w| format!("{} {}", w.name, w.value))
    });
    // SAFETY: the text outlives the call.
    unsafe { say(text.as_ptr(), text.len()) };
}

/// German or Spanish, as in `lang`, from memory that `malloc` gave.
#[no_mangle]
unsafe extern "C" fn language(spanish: bool, text: *const u8, len: usize) {
    // SAFETY: the page has just written it there.
    let text = String::from_utf8_lossy(std::slice::from_raw_parts(text, len)).into_owned();
    crate::lang::load(spanish, text);
    with(|a| a.win.dirty = true);
}

/// Whether something on the screen has a name that begins like the text in `room`.
#[no_mangle]
extern "C" fn has(len: usize) -> bool {
    with(|a| a.named(len).is_some())
}

/// Presses the control whose name begins like the text the page has written to `room`.
#[no_mangle]
extern "C" fn press(len: usize) -> bool {
    with(|a| {
        let Some(id) = a.named(len) else { return false };
        a.win.activate(id);
        a.win.obey();
        a.answers();
        true
    })
}

thread_local! {
    static ROOM: RefCell<Vec<u8>> = RefCell::new(vec![0; 256]);
}

#[no_mangle]
extern "C" fn room() -> *mut u8 {
    ROOM.with_borrow_mut(|r| r.as_mut_ptr())
}

// --- For SQLite, which is written in C ---

const HEAD: usize = 16;

fn layout(size: usize) -> std::alloc::Layout {
    std::alloc::Layout::from_size_align(size + HEAD, HEAD).expect("a size C can ask for")
}

#[no_mangle]
unsafe extern "C" fn malloc(size: usize) -> *mut u8 {
    let p = std::alloc::alloc(layout(size));
    if p.is_null() {
        return p;
    }
    p.cast::<usize>().write(size);
    p.add(HEAD)
}

#[no_mangle]
unsafe extern "C" fn free(p: *mut u8) {
    if !p.is_null() {
        let p = p.sub(HEAD);
        std::alloc::dealloc(p, layout(p.cast::<usize>().read()));
    }
}

#[no_mangle]
unsafe extern "C" fn realloc(p: *mut u8, size: usize) -> *mut u8 {
    if p.is_null() {
        return malloc(size);
    }
    let old = p.sub(HEAD);
    let new = std::alloc::realloc(old, layout(old.cast::<usize>().read()), size + HEAD);
    if new.is_null() {
        return new;
    }
    new.cast::<usize>().write(size);
    new.add(HEAD)
}
