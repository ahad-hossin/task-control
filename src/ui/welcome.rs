//! The setup at the first start: five short steps in front of the window, and again from "About".
//!
//! Here is what is chosen and where the user is; `draw.rs` draws it and `work.rs` does it. Until
//! "Start" on the last step nothing is changed but theme and accent, which are only ours.
//!
//! Widget IDs and actions from `0xE000_0000`, requests with `OWNER`.

mod draw;
#[cfg(test)]
pub(super) mod tests;
mod work;

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

use windows::Win32::UI::Input::KeyboardAndMouse::{VIRTUAL_KEY, VK_ESCAPE, VK_RETURN};

use crate::db;
use crate::model::{S_E_CPU, S_E_EST, S_E_GPU, S_E_LOSS};
use crate::place::{self, Plan};
use crate::recorder::{lock, Reply, Shared, WriterMsg, SETUP, SETUP_NEW};
use crate::sensors::pawnio;
use crate::setup::taskmgr::{self, Redirect};
use crate::setup::{self, EXE};
use crate::ui::choices::{self, check, Takes};
use crate::ui::cost::{self, Price};
use crate::ui::motion::{self, Animated};
use crate::ui::notifications::NOTIFY;
use crate::ui::scroll::Scroll;
use crate::ui::widgets::{Event, TextBox};
use crate::update;
use work::{Jobs, Run, Task};

pub const OWNER: u8 = 14;
const IDS: u32 = (OWNER as u32) << 28;

const NEXT: u32 = IDS + 1;
const BACK: u32 = IDS + 2;
const SKIP: u32 = IDS + 3;
const INSTALL: u32 = IDS + 0x10;
const TRY: u32 = IDS + 0x11;
const REPLACE: u32 = IDS + 0x12;
const FOLDER: u32 = IDS + 0x13;
const TEMP: u32 = IDS + 0x14;
const ALERTS: u32 = IDS + 0x15;
const PRICE: u32 = IDS + 0x16;
const CURRENCY: u32 = IDS + 0x17;
/// Of a move of the history on its way.
const CANCEL: u32 = IDS + 0x18;
const KEEP: u32 = IDS + 0x19;
const UPDATES: u32 = IDS + 0x1A;
/// What `KEEP` takes.
const KEEPS: Takes = Takes::Whole(1, 999);
/// Plus the place in `choices::SPANS`.
const SPAN: u32 = IDS + 0x20;
/// Plus the place in the list: a line of the last step, and its two buttons after a failure.
const LINE: u32 = IDS + 0x100;
const AGAIN: u32 = IDS + 0x200;
const LATER: u32 = IDS + 0x300;
/// What is only read: see `draw.rs`.
const TEXTS: u32 = IDS + 0x1000;

/// Values of the setting `SETUP` besides `SETUP_NEW`: seen once and closed in the middle, or not to
/// come by itself any more.
const ONCE: &str = "once";
const DONE: &str = "done";

// The steps.
const LOOK: usize = 0;
const WAY: usize = 1;
const WATCH: usize = 2;
const COST: usize = 3;
const READY: usize = 4;
const STEPS: usize = 5;

thread_local! {
    /// It was in front in this run of the program.
    static SEEN: Cell<bool> = const { Cell::new(false) };
    /// What "Start" has begun, until the user has seen how it ended. It outlives the window, which
    /// closes for a moment when the history moves.
    static LAST: RefCell<Option<Arc<Run>>> = const { RefCell::new(None) };
}

/// Everything that is chosen here, as it is or as it shall be.
#[derive(Clone, PartialEq, Debug, Default)]
struct Choice {
    install: bool,
    /// Ctrl+Shift+Esc opens Task Control.
    replace: bool,
    /// Look for new versions. Only an installed copy does.
    updates: bool,
    temp: bool,
    notify: bool,
    price: String,
    currency: String,
    /// Where the history goes. `None`: it stays.
    folder: Option<Plan>,
    /// How long it is kept, as in `db::KEEP`.
    keep: String,
}

pub struct Welcome {
    shared: Arc<Shared>,
    jobs: Arc<dyn Jobs>,
    /// From "About": it begins with what is set, and says what is changed.
    again: bool,
    /// This is the installed copy.
    installed: bool,
    /// The temperature of this processor can be read.
    readable: bool,
    redirect: Option<Redirect>,
    /// The sign of Windows' currency.
    sign: String,
    was: Choice,
    want: Choice,
    price: TextBox,
    currency: TextBox,
    /// The number of days or months that history is kept.
    keep: TextBox,
    unit: char,
    step: usize,
    /// What is wrong with the price or the folder.
    note: Option<String>,
    /// The request of the open folder window.
    choosing: Option<u64>,
    reading: Option<u64>,
    plans: (Sender<Folder>, Receiver<Folder>),
    states: (Sender<Redirect>, Receiver<Redirect>),
    run: Option<Arc<Run>>,
    over: bool,
    /// How far the step is from its place, and from which side it comes.
    turn: Animated,
    side: f32,
    scroll: Scroll,
    focused: Option<u32>,
    /// Gets the focus with the next frame.
    focus: Option<u32>,
}

type Folder = Result<Option<Plan>, String>;

/// The setup, if a window that opens now shall show it.
pub fn at_opening(shared: &Arc<Shared>) -> Option<Welcome> {
    if let Some(run) = LAST
        .with_borrow(Clone::clone)
        .filter(|r| !r.only_settings())
    {
        let mut it = Welcome::new(shared, false);
        it.follow(run);
        return Some(it);
    }
    let mark = lock(&shared.settings).get(SETUP).cloned()?;
    let next = match mark.as_str() {
        SETUP_NEW => ONCE,
        ONCE => DONE,
        _ => return None,
    };
    // Whoever has it installed, or has had a history somewhere, knows it.
    if setup::installed() || Path::new(EXE).exists() || (mark == SETUP_NEW && place::is_noted()) {
        store(shared, SETUP, DONE);
        return None;
    }
    // Settings opens to say something.
    if SEEN.get() || place::has_news() {
        return None;
    }
    SEEN.set(true);
    store(shared, SETUP, next);
    Some(Welcome::new(shared, false))
}

/// The same because the user wants it.
pub fn again(shared: &Arc<Shared>) -> Welcome {
    Welcome::new(shared, true)
}

fn store(shared: &Shared, key: &str, value: &str) {
    lock(&shared.settings).insert(key.into(), value.into());
    if let Some(writer) = shared.writer.get() {
        let _ = writer.send(WriterMsg::Setting(key.into(), value.into()));
    }
}

impl Welcome {
    fn new(shared: &Arc<Shared>, again: bool) -> Welcome {
        let installed = setup::installed();
        let all = lock(&shared.settings).clone();
        let of = |key: &str| all.get(key).cloned().unwrap_or_default();
        let was = Choice {
            install: installed,
            replace: false, // until it is read
            updates: of(update::ON) == "1",
            temp: of("cpu_temp") == "1",
            notify: of(NOTIFY) != "0",
            price: of("price_kwh"),
            currency: of("currency"),
            folder: None,
            keep: of(db::KEEP),
        };
        let mut currency = TextBox::default();
        currency.text.clone_from(&was.currency);
        currency.caret = currency.text.chars().count();
        let mut it = Welcome {
            shared: shared.clone(),
            jobs: work::jobs(),
            again,
            installed,
            readable: pawnio::cpu_known(),
            redirect: None,
            sign: cost::system_sign(),
            want: Choice {
                // What we recommend; again, what is.
                install: installed || !again,
                updates: was.updates || (!again && of(update::ON).is_empty()),
                ..was.clone()
            },
            price: TextBox::numbers(was.price.clone()),
            currency,
            keep: TextBox::numbers(choices::split_keep(&was.keep).0),
            unit: choices::split_keep(&was.keep).1,
            was,
            step: LOOK,
            note: None,
            choosing: None,
            reading: None,
            plans: channel(),
            states: channel(),
            run: None,
            over: false,
            turn: Animated::new(0.0),
            side: 1.0,
            scroll: Scroll::default(),
            focused: None,
            focus: Some(NEXT),
        };
        it.read();
        it
    }

    /// Asks Windows what opens for Task Manager now.
    fn read(&mut self) {
        let id = Shared::new_id(OWNER);
        self.reading = Some(id);
        if cfg!(test) {
            return; // tests say it themselves
        }
        let to = self.states.0.clone();
        self.shared.work(id, move || {
            let _ = to.send(taskmgr::state()); // the setup may be closed by now
            Reply::Done
        });
    }

    fn know(&mut self, state: Redirect) {
        let on = state == Redirect::On;
        // What the user has chosen meanwhile stays.
        if self.want.replace == self.was.replace {
            self.want.replace = on;
        }
        self.was.replace = on;
        self.redirect = Some(state);
    }

    /// Shows what "Start" has begun.
    fn follow(&mut self, run: Arc<Run>) {
        (self.step, self.run) = (READY, Some(run));
        SEEN.set(true);
    }

    /// There is nothing left to do or to see here.
    pub fn over(&self) -> bool {
        self.over
    }

    /// "Start" has begun something that is not finished.
    fn working(&self) -> bool {
        self.run.as_ref().is_some_and(|r| r.working())
    }

    // --- What is chosen ---

    /// Another program stands in for Task Manager.
    fn taken(&self) -> bool {
        self.redirect == Some(Redirect::Other)
    }

    /// In the order in which it is done. What an installed copy takes over is there before it
    /// starts, so the installation comes last.
    fn tasks(&self) -> Vec<Task> {
        let (was, want) = (&self.was, &self.want);
        let mut all = Vec::new();
        if (&was.price, &was.currency) != (&want.price, &want.currency) {
            all.push(Task::Price(want.price.clone(), want.currency.clone()));
        }
        // At first it is said also where it stays as it is: the user has just chosen it.
        if was.notify != want.notify || (!self.again && want.notify) {
            all.push(Task::Notify(want.notify));
        }
        if was.keep != want.keep {
            all.push(Task::Keep(want.keep.clone()));
        }
        if want.install && was.updates != want.updates {
            all.push(Task::Updates(want.updates));
        }
        all.extend(want.folder.clone().map(Task::Folder));
        if was.temp != want.temp {
            all.push(Task::Temp(want.temp));
        }
        let replace = want.replace && want.install && !self.taken();
        if was.replace != replace && !self.taken() {
            all.push(Task::Replace(replace));
        }
        if want.install && !was.install {
            all.push(Task::Install);
        }
        all
    }

    /// As it is in the boxes now.
    fn typed_price(&self) -> Option<Price> {
        Price::new(&self.price.text, &self.currency.text, || self.sign.clone())
    }

    /// What this PC has used since the start, in 0.1 J, and in how many seconds.
    fn used(&self) -> Option<(u64, u32)> {
        let live = lock(&self.shared.live);
        let of = |v: &[Option<u64>]| {
            let rest = [S_E_GPU, S_E_EST, S_E_LOSS];
            Some(v[S_E_CPU]? + rest.into_iter().filter_map(|i| v[i]).sum::<u64>())
        };
        let known = live.ring.iter().filter_map(|r| of(&r.sys.v));
        let all = known.fold((0, 0), |(sum, n), v| (sum + v, n + 1));
        Some(all).filter(|a| a.1 >= 30 && a.0 > 0)
    }

    // --- Where the user is ---

    fn go(&mut self, step: usize) {
        self.side = if step > self.step { 1.0 } else { -1.0 };
        self.turn.set(1.0);
        self.turn.go(0.0, motion::PANEL);
        self.step = step;
        self.scroll = Scroll::default();
        self.note = None;
        // There, what is typed goes into the box at once, and Enter goes on.
        self.focus = Some(if step == COST { PRICE } else { NEXT });
    }

    /// Takes what is in the boxes. False when that is no price.
    fn take_price(&mut self) -> bool {
        let price = check(Takes::Decimal(1_000_000), &self.price.text);
        let sign = check(Takes::Text(8), &self.currency.text);
        match (price, sign) {
            (Ok(price), Ok(sign)) => {
                (self.want.price, self.want.currency) = (price, sign);
                true
            }
            (Err(why), _) | (_, Err(why)) => {
                self.note = Some(why);
                false
            }
        }
    }

    /// Takes how long history is kept. False when that is no number.
    fn take_keep(&mut self, unit: char) -> bool {
        match check(KEEPS, &self.keep.text) {
            Ok(n) => {
                // Without a number the unit says nothing, and is not kept.
                self.want.keep = choices::join_keep(&(n, unit));
                self.unit = unit;
                true
            }
            Err(why) => {
                self.note = Some(why);
                false
            }
        }
    }

    fn next(&mut self) {
        if self.step == COST && !self.take_price() || self.step == WAY && !self.take_keep(self.unit)
        {
            return;
        }
        match &self.run {
            _ if self.step < READY => self.go(self.step + 1),
            Some(run) if run.working() => {}
            Some(_) => self.finish(),
            None => self.start(),
        }
    }

    fn back(&mut self) {
        if self.run.is_some() || self.step == LOOK {
            return;
        }
        if self.step == COST && !self.take_price() {
            // What cannot be used does not hold anybody up on the way back.
            self.price = TextBox::numbers(self.want.price.clone());
        }
        if self.step == WAY && !self.take_keep(self.unit) {
            self.keep = TextBox::numbers(choices::split_keep(&self.want.keep).0);
        }
        self.go(self.step - 1);
    }

    /// Does not come by itself again.
    fn finish(&mut self) {
        store(&self.shared, SETUP, DONE);
        LAST.set(None);
        self.over = true;
    }

    fn start(&mut self) {
        let tasks = self.tasks();
        if tasks.is_empty() {
            return self.finish();
        }
        // First: an installed copy must find it.
        store(&self.shared, SETUP, DONE);
        let run = Run::new(tasks);
        LAST.set(Some(run.clone()));
        self.run = Some(run);
        self.work();
    }

    /// Does what waits in the list, on a thread of its own: it goes on without the window.
    fn work(&mut self) {
        let Some(run) = self.run.clone() else { return };
        run.begin();
        self.focus = Some(NEXT);
        let (shared, jobs) = (self.shared.clone(), self.jobs.clone());
        let installed = self.installed;
        self.shared.work(Shared::new_id(OWNER), move || {
            run.work(&shared, &*jobs, installed);
            Reply::Done
        });
    }

    /// Lets the user choose a folder and looks at it. It is only noted.
    fn choose(&mut self) {
        if self.choosing.is_some() {
            return;
        }
        let id = Shared::new_id(OWNER);
        (self.choosing, self.note) = (Some(id), None);
        if cfg!(test) {
            return;
        }
        let (shared, to) = (self.shared.clone(), self.plans.0.clone());
        self.shared.work(id, move || {
            let place = choices::place(&shared);
            let _ = to.send(choices::pick_folder(&shared, &place));
            Reply::Done
        });
    }

    fn act(&mut self, id: u32) {
        match id {
            NEXT => self.next(),
            BACK => self.back(),
            SKIP if self.run.is_none() => self.finish(),
            _ if self.run.is_some() => {
                let Some(run) = &self.run else { return };
                if id == CANCEL {
                    place::cancel();
                } else if let Some(i) = id.checked_sub(LATER).filter(|i| *i < 0x100) {
                    run.later(i as usize);
                } else if let Some(i) = id.checked_sub(AGAIN).filter(|i| *i < 0x100) {
                    if run.again(i as usize) {
                        self.work();
                    }
                }
            }
            INSTALL => self.want.install = true,
            TRY => self.want.install = self.installed,
            REPLACE => self.want.replace = !self.want.replace,
            UPDATES => self.want.updates = !self.want.updates,
            TEMP => self.want.temp = !self.want.temp,
            ALERTS => self.want.notify = !self.want.notify,
            FOLDER => self.choose(),
            SPAN.. if ((id - SPAN) as usize) < choices::SPANS.len() => {
                self.unit = choices::SPANS[(id - SPAN) as usize].0;
            }
            _ => {}
        }
    }

    fn key(&mut self, vk: u16, ev: &Event) -> bool {
        match VIRTUAL_KEY(vk) {
            VK_ESCAPE if self.run.is_some() => {
                if !self.working() {
                    self.finish();
                }
            }
            // As closing the window: it comes once more.
            VK_ESCAPE if self.step == LOOK => self.over = true,
            VK_ESCAPE => self.back(),
            vk => {
                let text = match self.focused {
                    Some(PRICE) => &mut self.price,
                    Some(CURRENCY) => &mut self.currency,
                    Some(KEEP) => &mut self.keep,
                    _ => return false,
                };
                if vk == VK_RETURN {
                    self.next();
                } else if text.on_event(ev) {
                    self.note = None;
                } else {
                    return false;
                }
            }
        }
        true
    }

    /// True when it has to be drawn again.
    pub fn on_event(&mut self, ev: &Event) -> bool {
        match *ev {
            // What the price means follows what this PC uses, and a move says how far it is.
            Event::Tick => self.step == COST || self.working(),
            Event::Action(id) => {
                self.act(id);
                true
            }
            Event::Focus(id) => {
                self.focused = id;
                false
            }
            Event::Key { vk, .. } => self.key(vk, ev),
            Event::Char(_) => {
                self.note = None;
                match self.focused {
                    Some(PRICE) => self.price.on_event(ev),
                    Some(CURRENCY) => self.currency.on_event(ev),
                    Some(KEEP) => self.keep.on_event(ev),
                    _ => false,
                }
            }
            Event::MouseDown { .. }
            | Event::MouseMove { .. }
            | Event::MouseUp { .. }
            | Event::MouseLeave
            | Event::Wheel { .. } => self.scroll.on_event(ev),
            _ => false,
        }
    }

    pub fn on_reply(&mut self, id: u64, _: Reply) -> bool {
        if self.reading == Some(id) {
            self.reading = None;
            if let Ok(state) = self.states.1.try_recv() {
                self.know(state);
            }
        } else if self.choosing == Some(id) {
            self.choosing = None;
            match self.plans.1.try_recv() {
                Ok(Ok(Some(plan))) => self.want.folder = Some(plan),
                Ok(Err(why)) => self.note = Some(why),
                _ => {} // closed: it stays as it was
            }
        } else if self.run.as_ref().is_some_and(|r| r.only_settings()) {
            // Done in a moment, and nothing to tell about it.
            self.finish();
        }
        true
    }
}
