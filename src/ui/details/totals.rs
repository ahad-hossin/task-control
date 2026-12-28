//! What the app has used since the history began. A card of the details panel.

use super::{Part, Seen, OWNER};
use crate::recorder::{lock, Reply};
use crate::totals::{self, Totals};
use crate::ui::cost::{self, Price};
use crate::ui::fmt;
use crate::ui::gfx::Rect;
use crate::ui::monitor::span_text;
use crate::ui::screens::Cmd;

/// Ticks until it asks again when there was no answer, as while the database is being opened.
const AGAIN: u8 = 3;

/// Read once, when the panel opens.
#[derive(Default)]
pub(super) struct Card {
    asked: Option<u64>,
    wait: u8,
    known: Option<Totals>,
    price: Option<Price>,
}

impl super::Card for Card {
    fn tick(&mut self, d: &Seen) -> bool {
        self.wait = self.wait.saturating_sub(1);
        if self.known.is_none() && self.asked.is_none() && self.wait == 0 {
            let app = d.app;
            let job =
                move |db: &mut crate::db::Db| Ok(Reply::Totals(totals::read(db.conn(), app)?));
            self.asked = d.shared.ask_db(OWNER, Box::new(job));
            let settings = lock(&d.shared.settings);
            let sign = settings.get("currency").map_or("", |s| s);
            let price = settings.get("price_kwh");
            self.price = price.and_then(|p| Price::new(p, sign, cost::system_sign));
        }
        false
    }

    fn parts(&self, _d: &Seen) -> Vec<Part> {
        let Some(t) = self.known.filter(|t| t.since > 0) else {
            return Vec::new();
        };
        // In the unit of Task Manager: the time of one processor.
        // shortcut: of the processors the PC has now.
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get() as u64);
        let cpu = t.cpu.saturating_mul(cores) / 10_000;
        let time = |s: u64| match s {
            0..60 => format!("{s} s"),
            _ => span_text(s),
        };
        let mut all = vec![
            // Counted in steps of 5 minutes.
            (t!("Time running"), format!("~{}", time(t.secs))),
            (t!("CPU time"), time(cpu)),
            (t!("Received"), fmt::bytes(t.rx)),
            (t!("Sent"), fmt::bytes(t.tx)),
        ];
        let time = fmt::axis_time(t.since, i64::MAX);
        let mut since = tf!("Since {time}.", time = time);
        if t.energy > 0 {
            all.push((t!("Energy"), cost::kwh(t.energy)));
            if let Some(price) = &self.price {
                let cost = tf!("The energy cost about {price}.", price = price.of(t.energy));
                since = format!("{since} {cost}");
            }
        }
        vec![
            Part::Head(t!("In total").into(), None),
            Part::Numbers(all),
            Part::Words(since, true),
        ]
    }

    fn action(&mut self, _a: u32, _at: Rect, _d: &Seen, _out: &mut Vec<Cmd>) -> bool {
        false
    }

    fn reply(&mut self, id: u64, r: &Reply) -> bool {
        if self.asked != Some(id) {
            return false;
        }
        self.asked = None;
        match r {
            Reply::Totals(t) => self.known = Some(*t),
            _ => self.wait = AGAIN,
        }
        true
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::{Card as _, State};
    use super::*;
    use crate::apps::AppMeta;
    use crate::recorder::Shared;

    /// Half a year of a browser.
    pub fn known() -> Card {
        Card {
            known: Some(Totals {
                since: 1_798_286_400 - 180 * 86_400,
                secs: 4_180_000,
                cpu: 190_000_000,
                rx: 812 << 30,
                tx: 96 << 30,
                energy: 1_450_000_000,
                ..Totals::default()
            }),
            price: Price::new("0.3", "$", String::new),
            ..Card::default()
        }
    }

    #[test]
    fn the_card_waits_for_values_and_shows_five() {
        let shared = Shared::new(None);
        lock(&shared.settings).insert("price_kwh".into(), "0.2".into());
        let (meta, state) = (AppMeta::default(), State::default());
        let d = Seen {
            shared: &shared,
            app: 1,
            meta: &meta,
            state: &state,
            guards: (None, None),
            procs: &[],
        };
        let mut card = Card {
            asked: Some(5),
            price: Price::new("0.2", "$", String::new),
            ..Card::default()
        };
        assert!(card.parts(&d).is_empty());
        assert!(!card.reply(4, &Reply::Done) && card.reply(5, &Reply::Failed));
        assert!(card.wait > 0 && card.parts(&d).is_empty());
        card.asked = Some(6);
        assert!(card.reply(6, &Reply::Totals(Totals::default())));
        assert!(card.parts(&d).is_empty(), "nothing recorded");
        card.known = Some(Totals {
            since: 1_798_286_400,
            secs: 7500,
            energy: 36_000_000,
            ..Totals::default()
        });
        let parts = card.parts(&d);
        let [Part::Head(..), Part::Numbers(all), Part::Words(since, true)] = &parts[..] else {
            panic!();
        };
        assert_eq!(all.len(), 5);
        assert_eq!(all[0].1, "~2 h 5 min");
        assert_eq!(all[4].1, "1.00 kWh");
        assert!(since.ends_with("The energy cost about $0.20."), "{since}");
    }
}
