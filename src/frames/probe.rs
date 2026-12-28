//! A check for the user, once: which frames Windows reports of each game, and whether it can keep
//! up with reporting drivers. It answers questions F1, F2 and F7 of the plan, which need
//! administrator rights, real games and a real graphics card.
//!
//! What the user does:
//! 1. Start a game, and have Steam or another program show its frame rate.
//! 2. Press Windows+R, enter `"C:\Program Files\Task Control\taskcontrol.exe" --count-frames` and
//!    answer Yes when Windows asks.
//! 3. Click OK in the window that opens, go back to the game and play. A sound says that the count
//!    begins, and 20 seconds later another one that it is over. Remember the frame rate.
//! 4. Leave the game, press Ctrl+C in the window with the result, and paste it into the answer,
//!    with the name of the game and the frame rate that was shown.
//! 5. Once for each kind of game: DirectX 11, DirectX 12, Vulkan, OpenGL and DirectX 9.
//!
//! The result is also in `frames.log` in the data folder.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::path::Path;
use std::time::{Duration, Instant};

use windows::core::{GUID, PCWSTR};
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::System::Diagnostics::Etw::{
    CONTROLTRACE_HANDLE, EVENT_RECORD, EVENT_TRACE_FLAG, EVENT_TRACE_NO_PER_PROCESSOR_BUFFERING,
    EVENT_TRACE_REAL_TIME_MODE,
};
use windows::Win32::UI::WindowsAndMessaging::MB_ICONINFORMATION;

use super::{listen, parse, Api};
use crate::alerts::hang;
use crate::etw::{self, session_guid, session_name, Source, Trace};
use crate::place::Place;
use crate::recorder::lock;
use crate::sample::nt::Snapshot;
use crate::setup::{plain, tell};
use crate::single;
use crate::stutter::{self, Dpc};
use crate::ui::fmt;

pub const SWITCH: &str = "--count-frames";
const FILE: &str = "frames.log";
const LEAD: Duration = Duration::from_secs(15);
const SPAN: Duration = Duration::from_secs(20);
/// Processes in the result.
const MOST: usize = 8;

/// The frames of every program, each source by itself.
pub(crate) struct Count;

impl Source for Count {
    /// Process, source and swap chain.
    type Key = (u32, Api, u64);
    type Extra = ();
    const NAME: PCWSTR = session_name!("TaskControl-Count", "TaskControl-Test-Count");
    const GUID: GUID = session_guid(0xc80e52fb_9d17_4a6c_b3e4_06f7d8a2915b);
    const FLAG: EVENT_TRACE_FLAG = EVENT_TRACE_FLAG(0);
    const MODE: u32 = EVENT_TRACE_REAL_TIME_MODE | EVENT_TRACE_NO_PER_PROCESSOR_BUFFERING;

    fn set_up(session: CONTROLTRACE_HANDLE, _: &()) -> windows::core::Result<()> {
        listen(session, &[])
    }

    fn event(shared: &etw::Shared<Count>, rec: &EVENT_RECORD, data: &[u8]) {
        if let Some((api, chain)) = parse(&rec.EventHeader, data) {
            shared.add((rec.EventHeader.ProcessId, api, chain), 1, false);
        }
    }
}

/// The whole check. Returns the exit code.
pub fn run(data: Option<&Path>) -> i32 {
    if !single::is_elevated() {
        if single::relaunch().is_some() {
            return 0; // that one goes on
        }
        tell(
            false,
            false,
            t!("Nothing was counted: Windows needs your Yes for this."),
        );
        return 1;
    }
    // Without it Windows does not say where the drivers are.
    let _ = single::enable_debug_privilege();
    tell(
        false,
        true,
        t!(
            "Click OK, go back to your game within 15 seconds and play.\n\n\
             A sound says that the count begins. After 20 seconds another sound says that it is over. \
             Then come back here for the result."
        ),
    );
    std::thread::sleep(LEAD);
    let text = match count(SPAN) {
        Ok(text) => text,
        Err(why) => format!("{}\n", tf!("Nothing was counted. {why}", why = why)),
    };
    let saved = save(&Place::find(data).dir, &text);
    let end = match &saved {
        Ok(()) => tf!("Also saved as {file} in the data folder.", file = FILE),
        Err(why) => tf!("It could not be saved in the data folder: {why}", why = why),
    };
    tell(
        false,
        true,
        &format!("{text}\n{} {end}", t!("Press Ctrl+C to copy this.")),
    );
    i32::from(saved.is_err())
}

fn beep() {
    // SAFETY: plain call.
    let _ = unsafe { MessageBeep(MB_ICONINFORMATION) };
}

/// The result is for whoever looks for the mistake, so it is in English.
fn count(span: Duration) -> Result<String, String> {
    let frames = Trace::<Count>::start().map_err(|e| format!("Frames: {}", plain(e)))?; // lang: no
                                                                                        // The frames are worth having without the drivers.
    let turns = Trace::<Dpc>::start();
    let begin = Instant::now();
    beep();
    // In the middle of it the game is surely in front.
    std::thread::sleep(span / 2);
    let front = hang::front(None).map(|f| f.1);
    std::thread::sleep(span.saturating_sub(begin.elapsed()));
    let secs = begin.elapsed().as_secs_f64();
    let (seen, lost) = (frames.drain(), frames.lost());
    let drivers = match &turns {
        Ok(t) => {
            let kinds = lock(&t.extra().turns).kinds;
            let lost = t.lost();
            Ok((kinds, lost))
        }
        Err(e) => Err(plain(e.clone())),
    };
    beep();
    drop((frames, turns));
    let mut snap = Snapshot::default();
    // The names come from the list of Windows: no process is opened for them.
    let names = snap.take().map_err(plain)?;
    let names = names.iter().map(|p| (p.key.pid, p.image.clone())).collect();
    let seen = seen
        .into_iter()
        .map(|(key, n, _)| (key, n))
        .collect::<Vec<_>>();
    let head = format!(
        "Task Control {}, frame check, {:.1} seconds, {} processors\n", // lang: no
        env!("CARGO_PKG_VERSION"),
        secs,
        std::thread::available_parallelism().map_or(0, usize::from),
    );
    Ok(head + &report(&seen, secs, lost, front, &names) + &report_drivers(&drivers))
}

type Seen = ((u32, Api, u64), u64);

fn report(
    seen: &[Seen],
    secs: f64,
    lost: Option<u32>,
    front: Option<u32>,
    names: &HashMap<u32, String>,
) -> String {
    let name = |pid: u32| {
        let name = names.get(&pid).filter(|n| !n.is_empty());
        name.cloned().unwrap_or_else(|| format!("process {pid}")) // lang: no
    };
    let mut out = String::new();
    let _ = writeln!(out, "In front: {}", front.map_or("nothing".into(), name)); // lang: no
    let mut all: BTreeMap<u32, u64> = BTreeMap::new();
    for ((pid, ..), n) in seen {
        *all.entry(*pid).or_default() += n;
    }
    let mut all: Vec<_> = all.into_iter().collect();
    all.sort_by_key(|p| (Some(p.0) != front, std::cmp::Reverse(p.1)));
    if all.is_empty() {
        out.push_str("No program has reported a frame.\n"); // lang: no
    }
    for (pid, _) in all.into_iter().take(MOST) {
        let _ = writeln!(out, "\n{} ({pid})", name(pid));
        for (api, what) in [
            (Api::Dxgi, "DirectX 10 to 12"), // lang: no
            (Api::D3d9, "DirectX 9"),        // lang: no
            (Api::Kernel, "Windows"),        // lang: no
        ] {
            let mine = seen.iter().filter(|s| s.0 .0 == pid && s.0 .1 == api);
            let chains: Vec<u64> = mine.map(|s| s.1).collect();
            let n: u64 = chains.iter().sum();
            let busiest = chains.iter().max().map_or(0.0, |n| *n as f64 / secs);
            let _ = match chains.len() {
                0 => writeln!(out, "  {what}: none"), // lang: no
                1 => writeln!(out, "  {what}: {n} frames, {busiest:.1} a second"), // lang: no
                k => writeln!(
                    out,
                    "  {what}: {n} frames in {k} places, at most {busiest:.1} a second" // lang: no
                ),
            };
        }
    }
    let lost = lost.map_or("not known".into(), |n| n.to_string()); // lang: no
    let _ = writeln!(out, "\nLost events of frames: {lost}"); // lang: no
    out
}

type Drivers = Result<([u32; 4], Option<u32>), String>;

fn report_drivers(drivers: &Drivers) -> String {
    match drivers {
        Ok((kinds, lost)) => {
            let [threaded, interrupts, dpcs, timers] = kinds.map(|n| fmt::count(n.into()));
            // lang: no
            let lost = lost.map_or("not known".into(), |n| n.to_string());
            let known = stutter::modules().len();
            format!(
                "Events of drivers: {interrupts} interrupts, {dpcs} DPCs, {timers} timers, \
                 {threaded} threaded; lost: {lost}; {known} drivers with an address\n"
            )
        }
        Err(why) => format!("Events of drivers: not counted. {why}\n"), // lang: no
    }
}

/// Only into a folder that nobody else can write to: we have administrator rights.
fn save(dir: &Path, text: &str) -> Result<(), String> {
    let folder = single::ours(dir).map_err(|_| t!("it is not there or not ours").to_string())?;
    let dir = single::firm_path(*folder).ok_or(t!("it cannot be named"))?;
    std::fs::write(dir.join(FILE), text).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_result_is_plain_text() {
        let seen = [
            ((7, Api::Dxgi, 1), 2880),
            ((7, Api::Dxgi, 2), 20),
            ((7, Api::Kernel, 0), 2900),
            ((9, Api::Kernel, 0), 5000),
        ];
        let names = HashMap::from([(7, "game.exe".to_string())]);
        let text = report(&seen, 20.0, Some(0), Some(7), &names);
        println!("{text}");
        // The game comes first, however busy the others are.
        let at = |s: &str| text.find(s).unwrap_or_else(|| panic!("{s}\n{text}"));
        assert!(at("In front: game.exe") < at("game.exe (7)"));
        assert!(at("game.exe (7)") < at("process 9 (9)"));
        at("DirectX 10 to 12: 2900 frames in 2 places, at most 144.0 a second");
        at("DirectX 9: none");
        at("Windows: 2900 frames, 145.0 a second");
        at("Lost events of frames: 0");
        let none = report(&[], 20.0, None, None, &names);
        assert!(none.contains("No program has reported a frame"), "{none}");
        assert!(none.contains("Lost events of frames: not known"), "{none}");

        let drivers = report_drivers(&Ok(([1, 2, 3, 4], Some(5))));
        assert!(drivers.contains("2 interrupts, 3 DPCs, 4 timers, 1 threaded; lost: 5"));
        assert!(report_drivers(&Err("Why.".into())).contains("not counted. Why."));
    }

    /// We have administrator rights then, so a folder of somebody else is not written to.
    #[test]
    fn nothing_is_saved_in_a_folder_of_others() {
        let dir = crate::recorder::test_dir("frames-save");
        assert!(save(&dir, "x").is_err());
        assert!(!dir.join(FILE).exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[ignore = "needs admin"]
    fn admin_the_probe_counts() {
        let text = count(Duration::from_secs(3)).unwrap();
        println!("{text}");
        assert!(text.contains("Events of drivers") && !text.contains("not counted"));
    }
}
