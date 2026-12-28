//! Stutters of a game, and what happened at the same time.
//!
//! A picture that stays much longer than those around it is a stutter. For each second of play we
//! also know what else was busy. What is there far more often when the game stutters than when it
//! runs well can be told to the user. That is no proof, so nothing is ever done about it here.
//!
//! Nothing here asks Windows, waits or locks, and the time comes in as an argument. Everything that
//! is kept has a fixed upper bound, however long the game is played.
//!
//! How it is fed, once a second and in this order, by one `Hitches` for each play:
//!
//! 1. `frames::Watch::tick`: `frames(now, marks, &list)` with what `Chains::drain` returned, each
//!    frame as the time of its end and its length. `Marks::lost` is `trace.lost() != Some(0)`,
//!    `other_chain` that `busiest` has changed or the session is a new one, and `away` that another
//!    program is in front (`Rule::away > 0`), or was just before.
//! 2. The sampler, after `slow.tick`: `second(row.t - 1, Signals::of(&now, game, gpu, hot))`, where
//!    `now` is what `alerts::Watch::tick` gets too. No row: no call, and that second is left out.
//! 3. `summary()` at any time, for the screen, and at the end of the play for `alerts::stutter`.
//!
//! Times are those of the wall clock, also of the frames: see `frames::Clock`. The second `t` lasts
//! from `t` to `t + 1`. A row of the recorder is named after its end, hence the `- 1`.

use std::collections::VecDeque;

use crate::alerts::Now;
use crate::model::{
    A_CPU, A_DISK_R, A_DISK_W, A_GPU, D_TEMP, D_VRAM, D_VRAM_TOTAL, S_CPU_TEMP, S_DISK_ACT, S_MEM,
    S_MEM_TOTAL,
};

// ----- What a stutter is -----

/// Frames a long one is compared with, and those after it that must be as before.
const BEFORE: usize = 64;
const AFTER: usize = 8;
/// A long frame takes 2.5 times as long as is usual, and at least so many us more.
const TIMES: f64 = 2.5;
const MORE: u32 = 25_000;
/// From this many times the usual on, the frames after it are a new pace: a menu, a film, a limit.
const NEW_PACE: f64 = 1.5;
/// With so many long ones among those before, the pace is uneven and nothing counts.
const UNEVEN: usize = 4;
/// In us. What takes longer is loading.
const LONGEST: u32 = 1_000_000;
/// Long frames within this time are one stutter: what happens beside them is not known any finer.
const TOGETHER: i64 = 1000;
/// Nothing counts so long after the start, and around the game not being in front. In ms.
const WARM_UP: i64 = 60_000;
const AROUND: i64 = 3000;
/// Two frames follow each other if no more than this lies between them, which is only rounding.
const ROUNDING: i64 = 2;

// ----- What is told -----

/// A second is judged so many seconds after it: events of a trace come up to one second late.
const WAIT: i64 = 3;
/// Stutters are told from this many on within `STRETCH` ms.
pub const TELL: u32 = 10;
const STRETCH: i64 = 600_000;

/// What a name needs: stutters in all, stutters at which it was there, and more often than in the
/// calm seconds by this factor.
const STUTTERS: u32 = 8;
const MATCHES: u32 = 5;
const OFTENER: f64 = 3.0;
/// The chance that it was there so often by luck, shared by all signals that were seen.
const LUCK: f64 = 0.001;
/// It was there at a stutter in so many separate periods, with so many seconds without it between
/// them. One long backup during a bad quarter of an hour matches by luck.
const PERIODS: u32 = 3;
const APART: i64 = 10;

/// What is there all the time has nothing to be compared with, so it is never blamed. But these are
/// bad for every game, so if nothing is blamed they are told as a fact, the likeliest first: from this
/// share of the seconds on, in %, and only after so many.
const LASTING: [What; 4] = [What::Vram, What::Memory, What::HotGpu, What::HotCpu];
const NEARLY_ALL: u32 = 80;
const LONG_ENOUGH: u32 = 60;

// ----- What is kept at most -----

const MOST_SIGNALS: usize = 64;
/// In one second.
const MOST_AT_ONCE: usize = 32;
const MOST_SLOTS: usize = 16;
const MOST_RECENT: usize = 600;

/// End in ms of Unix time, and length in us.
pub type Frame = (i64, u32);

/// What is to be known of the frames of one second.
#[derive(Clone, Copy, Default, Debug)]
pub struct Marks {
    /// Some of them never arrived, so the others look too long.
    pub lost: bool,
    /// They are not of the same swap chain or session as those before.
    pub other_chain: bool,
    /// The game is not in front.
    pub away: bool,
}

/// What can be busy while a game stutters. The numbers are apps.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum What {
    Cpu(u32),
    Disk(u32),
    Gpu(u32),
    /// The game itself reads a lot.
    GameDisk,
    /// The memory of a graphics card is full.
    Vram,
    Memory,
    HotCpu,
    HotGpu,
}

const KINDS: usize = 8;

impl What {
    pub fn app(self) -> Option<u32> {
        match self {
            What::Cpu(app) | What::Disk(app) | What::Gpu(app) => Some(app),
            _ => None,
        }
    }

    fn kind(self) -> usize {
        match self {
            What::Cpu(_) => 0,
            What::Disk(_) => 1,
            What::Gpu(_) => 2,
            What::GameDisk => 3,
            What::Vram => 4,
            What::Memory => 5,
            What::HotCpu => 6,
            What::HotGpu => 7,
        }
    }
}

/// What was busy in one second, and of which kinds that is known at all.
#[derive(Clone, PartialEq, Eq, Default, Debug)]
pub struct Signals {
    known: [bool; KINDS],
    all: Vec<What>,
}

const MB: u64 = 1 << 20;
/// Bytes in a second.
const MUCH_DISK: u64 = 20 * MB;
/// In 0.01%.
const BUSY_DISK: u64 = 8000;
const MUCH_CPU: u64 = 500;
const MUCH_GPU: u64 = 1000;
/// In 0.1 °C below the limit.
const NEAR: u64 = 20;

impl Signals {
    /// `gpu`: what apps do with the graphics card was read. `hot`: the limits of the processor and
    /// of the graphics card, in 0.1 °C, as the alert about heat has them.
    #[allow(dead_code)] // Until the sampler feeds it.
    pub(crate) fn of(now: &Now, game: u32, gpu: bool, hot: [u64; 2]) -> Signals {
        let mut out = Signals::default();
        let v = &now.sys.v;
        // One busy thread is measured a little below a whole processor.
        let cpu = MUCH_CPU.max(9000 / u64::from(now.cores.max(1)));
        let listed = !now.cur.is_empty();
        let disk = v[S_DISK_ACT].filter(|_| listed);
        for e in now.cur {
            let (read, write) = (e.v[A_DISK_R], e.v[A_DISK_W]);
            if e.id == game {
                out.add(What::GameDisk, read >= MUCH_DISK);
                continue;
            }
            out.add(What::Cpu(e.id), e.v[A_CPU] >= cpu);
            let disk = disk.is_some_and(|d| d >= BUSY_DISK);
            out.add(What::Disk(e.id), disk && read + write >= MUCH_DISK);
            out.add(What::Gpu(e.id), gpu && e.v[A_GPU] >= MUCH_GPU);
        }
        out.known[What::Cpu(0).kind()] = listed;
        out.known[What::Disk(0).kind()] = disk.is_some();
        out.known[What::Gpu(0).kind()] = listed && gpu;
        out.known[What::GameDisk.kind()] = listed;
        if let (Some(used), Some(total)) = (v[S_MEM], v[S_MEM_TOTAL]) {
            out.know(What::Memory, used * 20 > total * 19);
        }
        if let Some(temp) = v[S_CPU_TEMP] {
            out.know(What::HotCpu, temp + NEAR >= hot[0]);
        }
        // Only a graphics card has graphics memory. 0 is unknown.
        let devices = crate::pack::decode(now.dev)
            .map(|d| d.1)
            .unwrap_or_default();
        let cards = devices.iter().filter(|e| e.v[D_VRAM_TOTAL] > 0);
        let (mut full, mut warm) = (None, None);
        for e in cards {
            if e.v[D_VRAM] > 0 {
                let is = e.v[D_VRAM] * 20 >= e.v[D_VRAM_TOTAL] * 19;
                full = Some(full.unwrap_or(false) || is);
            }
            if e.v[D_TEMP] > 0 {
                warm = Some(warm.unwrap_or(false) || e.v[D_TEMP] + NEAR >= hot[1]);
            }
        }
        for (what, is) in [(What::Vram, full), (What::HotGpu, warm)] {
            if let Some(is) = is {
                out.know(what, is);
            }
        }
        out
    }

    fn know(&mut self, what: What, is: bool) {
        self.known[what.kind()] = true;
        self.add(what, is);
    }

    fn add(&mut self, what: What, is: bool) {
        if is && self.all.len() < MOST_AT_ONCE {
            self.all.push(what);
        }
    }
}

// ----- From frames to long ones -----

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Pace {
    /// As before.
    Even,
    Long,
    /// Longer than before, but nobody can say that it is a stutter.
    Odd,
}

/// The last frames, without a gap between them. A frame is judged when `AFTER` more have come.
#[derive(Default)]
struct Row(VecDeque<Frame>);

impl Row {
    fn push(&mut self, (end, us): Frame) -> Option<(Frame, Pace)> {
        let follows = self.0.back().is_none_or(|last| {
            (end - i64::from(us / 1000) - last.0).abs() <= ROUNDING && end >= last.0
        });
        if !follows {
            self.0.clear();
        }
        if us > LONGEST {
            self.0.clear();
            return None;
        }
        self.0.push_back((end, us));
        if self.0.len() <= BEFORE + AFTER {
            return None;
        }
        let out = self.look();
        self.0.pop_front();
        Some(out)
    }

    fn look(&self) -> (Frame, Pace) {
        let frame = self.0[BEFORE];
        let us = |r: std::ops::Range<usize>| self.0.range(r).map(|f| f.1);
        let long = |us: u32, usual: u32| {
            us >= usual.saturating_add(MORE) && f64::from(us) >= TIMES * f64::from(usual)
        };
        // Longer than the median is longer than more than half of them, which needs no order.
        let above = || us(0..BEFORE).filter(|u| long(frame.1, *u)).count() > BEFORE / 2;
        if frame.1 < MORE || !above() {
            return (frame, Pace::Even);
        }
        let median = |r: std::ops::Range<usize>| {
            let mut all: Vec<u32> = us(r).collect();
            let mid = all.len() / 2;
            *all.select_nth_unstable(mid).1
        };
        let usual = median(0..BEFORE);
        let uneven = us(0..BEFORE).filter(|u| long(*u, usual)).count() >= UNEVEN;
        let after = median(BEFORE + 1..BEFORE + 1 + AFTER);
        let new_pace = f64::from(after) > NEW_PACE * f64::from(usual);
        let pace = if uneven || new_pace {
            Pace::Odd
        } else {
            Pace::Long
        };
        (frame, pace)
    }
}

// ----- What was there at the same time -----

struct Count {
    what: What,
    /// Stutters at which it was there, and calm seconds in which it was.
    hits: u32,
    calm: u32,
    /// Those with a stutter in them.
    periods: u32,
    /// The second it was last there, and whether this period has counted.
    last: i64,
    counted: bool,
}

/// What was there at the stutters, more often than in the calm seconds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Blame {
    pub what: What,
    /// Stutters at which it was there, of those at which that is known.
    pub hits: u32,
    pub of: u32,
    /// Share of the calm seconds in which it was there too, in 0.01%.
    pub calm: u32,
}

#[derive(Default)]
struct Tally {
    all: Vec<Count>,
    /// Signals there have been, also those that made room for others.
    seen: u32,
    /// Calm seconds that one which made room may have had. A new one begins with them, so that none
    /// ever looks rarer than it is.
    gone: u32,
    /// Stutters and calm seconds in which each kind is known.
    known: [(u32, u32); KINDS],
}

impl Tally {
    fn second(&mut self, t: i64, signals: &Signals, stutters: u32) {
        let calm = u32::from(stutters == 0);
        for (sum, _) in self.known.iter_mut().zip(signals.known).filter(|k| k.1) {
            *sum = (sum.0 + stutters, sum.1 + calm);
        }
        for &what in &signals.all {
            let at = self.all.iter().position(|c| c.what == what);
            let at = at.unwrap_or_else(|| self.make(what));
            let c = &mut self.all[at];
            if t - c.last > APART {
                c.counted = false;
            }
            c.last = t;
            c.hits += stutters;
            c.calm += calm;
            if stutters > 0 && !c.counted {
                c.counted = true;
                c.periods += 1;
            }
        }
    }

    /// A place for one that was not there yet.
    fn make(&mut self, what: What) -> usize {
        if self.all.len() >= MOST_SIGNALS {
            let least = (0..self.all.len()).min_by_key(|i| (self.all[*i].hits, self.all[*i].calm));
            let least = self.all.swap_remove(least.unwrap_or(0));
            self.gone = self.gone.max(least.calm);
        }
        self.seen += 1;
        self.all.push(Count {
            what,
            hits: 0,
            calm: self.gone,
            periods: 0,
            last: i64::MIN / 2,
            counted: false,
        });
        self.all.len() - 1
    }

    fn blame(&self) -> Option<Blame> {
        let most = (LUCK / f64::from(self.seen.max(1))).ln();
        let named = self.all.iter().filter_map(|c| {
            let (of, calm) = self.known[c.what.kind()];
            if of < STUTTERS || c.hits < MATCHES || c.hits * 2 < of || c.periods < PERIODS {
                return None;
            }
            let share = (f64::from(c.calm + 1) / f64::from(calm + 2)).min(1.0);
            if f64::from(c.hits) < OFTENER * share * f64::from(of) {
                return None;
            }
            let luck = ln_luck(of, c.hits, share);
            let blame = Blame {
                what: c.what,
                hits: c.hits,
                of,
                calm: (u64::from(c.calm) * 10_000 / u64::from(calm.max(1))).min(10_000) as u32,
            };
            (luck <= most).then_some((luck, blame))
        });
        named.min_by(|a, b| a.0.total_cmp(&b.0)).map(|n| n.1)
    }
}

/// Logarithm of the chance of `k` or more out of `n`, if each comes with the chance `p`, which is
/// below `k / n`.
fn ln_luck(n: u32, k: u32, p: f64) -> f64 {
    let first: f64 = (1..=k)
        .map(|i| (f64::from(n - k + i) / f64::from(i) * p).ln())
        .sum::<f64>()
        + f64::from(n - k) * (1.0 - p).ln();
    let (mut sum, mut next) = (1.0, 1.0);
    for i in k..n {
        next *= f64::from(n - i) / f64::from(i + 1) * p / (1.0 - p);
        sum += next;
    }
    first + sum.ln()
}

// ----- A play -----

struct Moment {
    /// End of its first long frame, in ms.
    first: i64,
    /// Its longest one.
    longest: Frame,
}

impl Moment {
    /// The second that holds most of it.
    fn second(&self) -> i64 {
        (self.longest.0 - i64::from(self.longest.1 / 2000)).div_euclid(1000)
    }
}

/// A second that waits for what comes late.
struct Slot {
    t: i64,
    /// A stutter in it would have been found.
    seen: bool,
    odd: bool,
    stutters: u32,
    signals: Option<Signals>,
}

/// The time in which most stutters were, at most ten minutes. In Unix seconds, from the first of
/// them to the last.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Worst {
    pub count: u32,
    pub from: i64,
    pub to: i64,
}

/// What there is to say about a play.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct Summary {
    /// Seconds in which the game was in front.
    pub secs: u32,
    pub count: u32,
    pub longest_ms: u32,
    /// `None` without a stutter.
    pub worst: Option<Worst>,
    pub blame: Option<Blame>,
    /// When nothing is blamed: one of `LASTING` that was there nearly the whole time.
    pub lasting: Option<What>,
}

impl Summary {
    /// Enough of them came close together.
    pub fn tells(&self) -> bool {
        self.worst.is_some_and(|w| w.count >= TELL)
    }
}

/// The stutters of one play.
pub struct Hitches {
    /// In ms.
    began: i64,
    row: Row,
    /// In the order of their time.
    slots: VecDeque<Slot>,
    /// Not judged yet.
    open: VecDeque<Moment>,
    /// When the game was not in front lately, in ms.
    away: VecDeque<i64>,
    last: Option<i64>,
    judged: i64,
    tally: Tally,
    /// Seconds that count, and those of them in which each of `LASTING` was there. Where it is not
    /// known it was not.
    all: u32,
    lasting: [u32; LASTING.len()],
    /// The ends of the stutters of the last ten minutes.
    recent: VecDeque<i64>,
    sum: Summary,
}

/// Adds it, and lets go of the oldest if there are too many.
fn keep<T>(all: &mut VecDeque<T>, new: T, most: usize) {
    if all.len() >= most {
        all.pop_front();
    }
    all.push_back(new);
}

impl Hitches {
    /// `began`: when the play did, in ms of Unix time.
    pub fn new(began: i64) -> Hitches {
        Hitches {
            began,
            row: Row::default(),
            slots: VecDeque::new(),
            open: VecDeque::new(),
            away: VecDeque::new(),
            last: None,
            judged: i64::MIN,
            tally: Tally::default(),
            all: 0,
            lasting: [0; LASTING.len()],
            recent: VecDeque::new(),
            sum: Summary::default(),
        }
    }

    /// Once a second, also without a frame. `now` in ms of Unix time.
    pub fn frames(&mut self, now: i64, marks: Marks, frames: &[Frame]) {
        if marks.away {
            keep(&mut self.away, now, MOST_SLOTS);
        } else {
            self.sum.secs += 1;
        }
        if marks.lost || marks.other_chain {
            self.row.0.clear();
        }
        if marks.lost {
            return;
        }
        for &frame in frames {
            let Some((frame, pace)) = self.row.push(frame) else {
                continue;
            };
            if pace == Pace::Long {
                self.long(frame);
            }
            let second = (frame.0 - 1).div_euclid(1000);
            if let Some(slot) = self.slot(second) {
                slot.seen = true;
                slot.odd |= pace == Pace::Odd;
            }
        }
    }

    fn long(&mut self, frame: Frame) {
        match self.open.back_mut() {
            Some(m) if (0..TOGETHER).contains(&(frame.0 - m.first)) => {
                if frame.1 > m.longest.1 {
                    m.longest = frame;
                }
            }
            _ => {
                let new = Moment {
                    first: frame.0,
                    longest: frame,
                };
                keep(&mut self.open, new, MOST_SLOTS);
            }
        }
    }

    /// The second `t`, unless it was judged already.
    fn slot(&mut self, t: i64) -> Option<&mut Slot> {
        if t <= self.judged {
            return None;
        }
        let at = match self.slots.binary_search_by_key(&t, |s| s.t) {
            Ok(at) => at,
            Err(at) => {
                let new = Slot {
                    t,
                    seen: false,
                    odd: false,
                    stutters: 0,
                    signals: None,
                };
                self.slots.insert(at, new);
                let over = self.slots.len() > MOST_SLOTS;
                if over {
                    self.slots.pop_front();
                }
                at.checked_sub(usize::from(over))?
            }
        };
        self.slots.get_mut(at)
    }

    /// What was busy in the second `t`, after `frames`.
    pub fn second(&mut self, t: i64, signals: Signals) {
        if self
            .last
            .is_some_and(|last| !(1..=10).contains(&(t - last)))
        {
            // The clock was set, or the PC slept.
            self.row.0.clear();
            self.slots.clear();
            self.open.clear();
            self.judged = i64::MIN;
            // Set back: the first minute moves with it, or nothing would count until then.
            if let Some(back) = self.last.map(|last| t - last).filter(|d| *d < 0) {
                self.began += back * 1000;
            }
        }
        self.last = Some(t);
        if let Some(slot) = self.slot(t) {
            slot.signals = Some(signals);
        }
        self.judge(t - WAIT);
    }

    /// Whether nothing counts in this second.
    fn left_out(&self, t: i64) -> bool {
        let (from, to) = (t * 1000 - AROUND, (t + 1) * 1000 + AROUND);
        t * 1000 < self.began + WARM_UP || self.away.iter().any(|a| (from..to).contains(a))
    }

    fn judge(&mut self, to: i64) {
        while let Some(m) = self.open.pop_front_if(|m| m.second() <= to) {
            let second = m.second();
            if self.left_out(second) {
                continue;
            }
            // Without its second it counts, but nobody knows what was there.
            let slot = self.slots.iter_mut().find(|s| s.t == second);
            slot.into_iter().for_each(|s| s.stutters += 1);
            self.count(m.longest);
        }
        while let Some(s) = self.slots.pop_front_if(|s| s.t <= to) {
            let clear = s.stutters > 0 || s.seen && !s.odd;
            let Some(signals) = s.signals.filter(|_| !self.left_out(s.t)) else {
                continue;
            };
            self.all += 1;
            for (n, what) in self.lasting.iter_mut().zip(LASTING) {
                *n += u32::from(signals.all.contains(&what));
            }
            if clear {
                self.tally.second(s.t, &signals, s.stutters);
            }
        }
        self.judged = to;
    }

    fn count(&mut self, (end, us): Frame) {
        self.sum.count += 1;
        self.sum.longest_ms = self.sum.longest_ms.max(us / 1000);
        self.recent.retain(|t| (end - t).abs() < STRETCH);
        keep(&mut self.recent, end, MOST_RECENT);
        let count = self.recent.len() as u32;
        if self.sum.worst.is_none_or(|w| count > w.count) {
            self.sum.worst = Some(Worst {
                count,
                from: self.recent[0].div_euclid(1000),
                to: end.div_euclid(1000),
            });
        }
    }

    /// Without the last few seconds. When the game is closed they do not count anyway.
    pub fn summary(&self) -> Summary {
        let blame = self.tally.blame();
        let nearly = |n: u32| self.all >= LONG_ENOUGH && n * 100 >= self.all * NEARLY_ALL;
        let mut lasting = LASTING.iter().zip(self.lasting).filter(|l| nearly(l.1));
        Summary {
            blame,
            lasting: lasting.next().map(|l| *l.0).filter(|_| blame.is_none()),
            ..self.sum
        }
    }
}

#[cfg(test)]
mod tests;
