//! What the app that does not respond waits for. A card of the details panel.

use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use std::time::{Duration, Instant};

use super::{Part, Press, Seen, CARD_IDS, CARD_ID_STEP, OWNER};
use crate::freeze::{self, Answer, How};
use crate::lang;
use crate::recorder::{lock, Reply, Shared};
use crate::ui::gfx::Rect;
use crate::ui::screens::{Cmd, Panel};

const ASK: u32 = CARD_IDS + 10 * CARD_ID_STEP;
const OTHER: u32 = ASK + 1;
/// Then the card says that Windows gives no answer.
const PATIENCE: Duration = Duration::from_secs(5);
pub const QUESTION: &str = n!("What is it waiting for?");

/// An app whose panel is to ask at once, as the link in its alert is the question. 0: none.
static WANTED: AtomicU32 = AtomicU32::new(0);

pub(in crate::ui) fn ask_next(app: u32) {
    WANTED.store(app, SeqCst);
}

#[derive(Default)]
pub(super) struct Card {
    /// The app does not respond.
    hung: bool,
    asked: Option<(u64, Instant)>,
    answer: Option<Answer>,
}

impl Card {
    fn ask(&mut self, d: &Seen) {
        let id = Shared::new_id(OWNER);
        let (shared, app) = (d.shared.clone(), d.app);
        self.asked = Some((id, Instant::now()));
        self.answer = None;
        d.shared
            .work(id, move || Reply::Freeze(freeze::look(&shared, app)));
    }

    fn late(&self) -> bool {
        self.asked.is_some_and(|a| a.1.elapsed() >= PATIENCE)
    }
}

/// What the answer says: what it is, and what that means or can be done.
fn words(name: &str, own: u32, answer: &Answer) -> (String, &'static str) {
    const PATIENT: &str = n!("Give it a moment. If it does not come back, End closes it.");
    match answer {
        Answer::Waits { circle: true, .. } => (
            t!("Two parts wait for each other. It will not recover by itself.").into(),
            t!("End closes it. Work that is not saved there is lost."),
        ),
        Answer::Waits { on, how, .. } => {
            let what = match on.app == Some(own) {
                true => tf!("{name} waits for another part of itself", name = name),
                false => tf!("{name} waits for {other}", name = name, other = on.name),
            };
            let how = match how {
                How::Window => t!("It sent a message to a window there and waits for the reply."),
                How::Lock => t!("The other has something locked that it needs."),
                How::Call | How::Com => t!("It asked for something there and waits for the reply."),
                How::Process => t!("It goes on when the other program has ended."),
                How::Thread => t!("It goes on when the other has finished."),
                How::Network => t!("It waits for the network."),
                How::File => t!("It waits for a file on another computer."),
            };
            (what, how)
        }
        Answer::Busy => (
            tf!(
                "{name} is working and not waiting for another program.",
                name = name
            ),
            lang::get(PATIENT),
        ),
        Answer::Unknown => (
            t!("Windows cannot tell what it waits for.").into(),
            t!("That is common. Give it a moment. If it does not come back, End closes it."),
        ),
        Answer::Answers => (t!("It responds again.").into(), ""),
        Answer::Gone => (t!("It has ended.").into(), ""),
        Answer::Failed(why) => (why.clone(), ""),
    }
}

impl super::Card for Card {
    fn tick(&mut self, d: &Seen) -> bool {
        let hung = {
            let hung = lock(&d.shared.alerts.hung);
            d.procs.iter().any(|k| hung.contains(&k.pid))
        };
        let was = std::mem::replace(&mut self.hung, hung);
        // Taken also when it has come back meanwhile: it must not ask out of nowhere later.
        let wanted = WANTED.compare_exchange(d.app, 0, SeqCst, SeqCst).is_ok();
        if !hung {
            self.asked = None;
            self.answer = None;
            return was;
        }
        if wanted {
            self.ask(d);
            return true;
        }
        was != hung || self.late()
    }

    fn parts(&self, d: &Seen) -> Vec<Part> {
        if !self.hung {
            return Vec::new();
        }
        let mut out = vec![Part::Head(t!("Not responding").into(), None)];
        let again = || {
            Part::Buttons(vec![Press::new(
                ASK,
                t!("Ask again"),
                t!("Ask again"),
                true,
            )])
        };
        if let Some(answer) = &self.answer {
            let (what, more) = words(&d.meta.name, d.app, answer);
            out.push(Part::Words(what, false));
            if !more.is_empty() {
                out.push(Part::Words(more.into(), true));
            }
            let mut buttons = Vec::new();
            if let Answer::Waits { on, .. } = answer {
                if on.app.is_some_and(|a| a != d.app) {
                    let label = tf!("Details of {name}", name = short(&on.name));
                    let name = tf!("Details of {name}", name = on.name);
                    buttons.push(Press::new(OTHER, label, name, true));
                }
            }
            buttons.push(Press::new(ASK, t!("Ask again"), t!("Ask again"), true));
            out.push(Part::Buttons(buttons));
        } else if self.late() {
            out.push(Part::Words(t!("Windows gives no answer.").into(), false));
            out.push(again());
        } else if self.asked.is_some() {
            out.push(Part::Words(t!("Asking Windows\u{2026}").into(), true));
        } else {
            let press = Press::new(ASK, lang::get(QUESTION), lang::get(QUESTION), true);
            out.push(Part::Buttons(vec![press]));
        }
        out
    }

    fn action(&mut self, a: u32, _at: Rect, d: &Seen, out: &mut Vec<Cmd>) -> bool {
        match (a, &self.answer) {
            (ASK, _) => self.ask(d),
            (OTHER, Some(Answer::Waits { on, .. })) => {
                out.extend(on.app.map(|app| Cmd::Open(Panel::App(app))));
            }
            _ => return false,
        }
        true
    }

    fn reply(&mut self, id: u64, r: &Reply) -> bool {
        if self.asked.is_none_or(|a| a.0 != id) {
            return false;
        }
        self.asked = None;
        self.answer = Some(match r {
            Reply::Freeze(answer) => answer.clone(),
            _ => Answer::Failed(t!("Windows gives no answer.").into()),
        });
        true
    }
}

/// A name that fits in a button beside another one.
fn short(name: &str) -> String {
    match name.char_indices().nth(24) {
        Some((at, _)) => format!("{}\u{2026}", name[..at].trim_end()),
        None => name.into(),
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::freeze::Who;

    pub(in super::super) fn answered(card: &mut Card, answer: Option<Answer>) {
        card.hung = true;
        card.answer = answer;
    }

    pub(in super::super) fn waits(app: u32, name: &str, circle: bool) -> Answer {
        let on = Who {
            pid: 200,
            app: Some(app),
            name: name.into(),
        };
        Answer::Waits {
            on,
            how: How::Window,
            circle,
        }
    }

    #[test]
    fn answers_are_calm_and_plain() {
        let say = |a: Answer| words("Foo", 1, &a).0;
        assert_eq!(say(waits(2, "Bar", false)), "Foo waits for Bar");
        assert_eq!(
            say(waits(1, "Foo", false)),
            "Foo waits for another part of itself"
        );
        assert!(say(waits(2, "Bar", true)).starts_with("Two parts wait"));
        assert_eq!(
            say(Answer::Busy),
            "Foo is working and not waiting for another program."
        );
        assert_eq!(
            say(Answer::Unknown),
            "Windows cannot tell what it waits for."
        );
        assert_eq!(
            short("A very long name of a program indeed"),
            "A very long name of a pr\u{2026}"
        );
    }
}
