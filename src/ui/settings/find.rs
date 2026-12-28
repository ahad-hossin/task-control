//! What there is to set: the topics, how each is set now in a few plain words, and the search.

use super::{Row, Settings, TAB_NAMES};
#[cfg(test)]
use super::{FIELDS, SHORTCUT};
use crate::place;
use crate::recorder::lock;
use crate::ui::cost::Price;
use crate::ui::theme::{Mode, Theme};
use crate::ui::widgets::high_contrast_theme;
use crate::ui::{fmt, keys, strip, window};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Topic {
    Look,
    Heat,
    Power,
    History,
    Start,
    Safety,
}

impl Topic {
    /// As on the start page, line by line.
    pub const ALL: [Topic; 6] = [
        Topic::Look,
        Topic::Heat,
        Topic::Power,
        Topic::History,
        Topic::Start,
        Topic::Safety,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Topic::Look => "Look",
            Topic::Heat => "Temperature",
            Topic::Power => "Power and cost",
            Topic::History => "History",
            Topic::Start => "Start and shortcuts",
            Topic::Safety => "Safety",
        }
    }

    pub fn icon(self, t: &Theme) -> &'static str {
        match self {
            Topic::Look if t.dark => "moon",
            Topic::Look => "sun",
            Topic::Heat => "temperature",
            Topic::Power => "bolt",
            Topic::History => "database",
            Topic::Start => "keyboard",
            Topic::Safety => "shield",
        }
    }

    /// From top to bottom. What is rare or cannot be undone comes last.
    pub fn rows(self) -> &'static [Row] {
        match self {
            Topic::Look => &[Row::Theme, Row::Accent, Row::Tabs],
            Topic::Heat => &[Row::CpuTemp, Row::Limits, Row::TempUnit],
            Topic::Power => &[Row::Price, Row::Supply, Row::Wall],
            Topic::History => &[
                Row::History,
                Row::Full,
                Row::Pause,
                Row::Keep,
                Row::Dumps,
                Row::Clear,
            ],
            Topic::Start => &[
                Row::Start,
                Row::Updates,
                Row::Shortcuts,
                Row::Taskmgr,
                Row::Original,
            ],
            Topic::Safety => &[Row::AskKill, Row::AskDisable, Row::PauseRules],
        }
    }
}

/// Every setting. The last three stand at the foot of the start page.
pub(super) fn rows() -> impl Iterator<Item = Row> {
    let all = Topic::ALL.into_iter().flat_map(|t| t.rows());
    all.copied().chain([Row::Ai, Row::About, Row::Exit])
}

impl Row {
    /// Where it is. `None`: on the start page.
    pub(super) fn topic(self) -> Option<Topic> {
        Topic::ALL.into_iter().find(|t| t.rows().contains(&self))
    }

    /// What somebody may call it who does not know its name.
    fn everyday(self) -> &'static str {
        match self {
            Row::Start => "install setup start startup autostart boot login sign in automatic",
            Row::Updates => {
                "update updates upgrade version new newer newest latest release check download \
                 automatic automatically online offline internet network github"
            }
            Row::Taskmgr => "replace default ctrl shift esc taskmgr instead",
            Row::Theme => "theme dark light night day mode black white bright appearance design",
            Row::Accent => "accent colour teal purple blue green orange pink design",
            Row::Tabs => {
                "visible hide show hidden columns cpu memory ram disk gpu graphics net network \
                 internet processes temp power"
            }
            Row::Shortcuts => "hotkey hotkeys key keys combination open show pause ctrl win",
            Row::AskKill => "confirm question kill close end stop terminate warning mistake",
            Row::AskDisable => "confirm question block forbid warning mistake",
            Row::CpuTemp => {
                "processor hot cold heat warm cool cooling fan sensor driver pawnio degrees read"
            }
            Row::TempUnit => "celsius fahrenheit degrees hot cold c f",
            Row::Limits => {
                "critical limit alert alerts warning alarm too hot cold heat overheat cooling cpu \
                 processor gpu graphics card disk ssd degrees"
            }
            Row::Price => {
                "cost costs money euro euros dollar dollars pound currency kwh kilowatt energy \
                 bill expensive cheap"
            }
            Row::Supply => "psu 80 plus watt watts loss electricity",
            Row::Wall => "power plug socket outlet watt watts measure calibrate electricity",
            Row::PauseRules => "priority priorities disabled stop",
            Row::Full => "overload busy slow hang load all everything record capture",
            Row::Pause => "stop off recording private",
            Row::History => {
                "place folder drive move location data save saved storage size space database \
                 repair another"
            }
            Row::Original => "old normal microsoft original",
            Row::About => "version license licence help info information update setup set up first start again",
            Row::Exit => "quit close stop end leave off",
            Row::Ai => "artificial intelligence claude chatgpt gpt assistant mcp connect",
            Row::Dumps => "delete remove crash files space",
            Row::Keep => {
                "automatic automatically auto clear remove erase limit days months old age keep \
                 retention size privacy"
            }
            Row::Clear => "delete erase remove reset empty wipe forget privacy",
        }
    }
}

/// Every word of `asked` begins a word of `said`.
fn fits(asked: &str, said: &str) -> bool {
    let words = |s: &str| {
        let s = s.to_lowercase();
        let all = s.split(|c: char| !c.is_alphanumeric()).map(String::from);
        all.filter(|w| !w.is_empty()).collect::<Vec<_>>()
    };
    let (asked, said) = (words(asked), words(said));
    let known = |a: &String| said.iter().any(|w| w.starts_with(a.as_str()));
    !asked.is_empty() && asked.iter().all(known)
}

impl Settings {
    /// The settings that `text` can mean, those with that name first.
    pub(super) fn found(&self, text: &str, t: &Theme) -> Vec<Row> {
        let text = text.replace('\u{20ac}', " euro ").replace('$', " dollar ");
        let mut all: Vec<(bool, Row)> = Vec::new();
        for row in rows().filter(|r| self.there(*r)) {
            let name = self.words(row, t).1;
            let topic = row.topic().map_or("", Topic::name);
            if fits(&text, &format!("{name} {topic} {}", row.everyday())) {
                all.push((!fits(&text, name), row));
            }
        }
        all.sort_by_key(|r| r.0);
        all.into_iter().map(|r| r.1).collect()
    }

    /// How a topic is set now, and whether it needs the user.
    pub(super) fn summary(&self, topic: Topic, t: &Theme) -> (String, bool) {
        let text = match topic {
            Topic::Look => {
                let (mode, accent) = window::chosen(t);
                let name = window::ACCENTS.iter().find(|a| a.2 == accent);
                let name = name.map_or(String::new(), |a| a.1.to_lowercase());
                let mut text = match mode {
                    _ if high_contrast_theme(t) => "Windows' contrast colors".into(),
                    Mode::Light => format!("Light, {name}"),
                    Mode::Dark => format!("Dark, {name}"),
                    Mode::System => format!("Like Windows, {name}"),
                };
                let shown = self.tabs_shown();
                if shown < TAB_NAMES.len() {
                    text += &format!(", {shown} of {} tabs", TAB_NAMES.len());
                }
                text
            }
            Topic::Heat => {
                let limits = (0..3).filter_map(|i| Some((i, self.limit(i)?)));
                let limits: Vec<_> = limits.collect();
                let names = ["the CPU", "the GPU", "a disk"];
                match limits[..] {
                    [] if self.setting("cpu_temp") != "1" => "CPU temperature is off".into(),
                    [] => "No warnings".into(),
                    [(i, v)] => {
                        let v = fmt::temp(u64::from(v) * 10);
                        format!("Warns when {} is above {v}", names[i])
                    }
                    [(a, _), (b, _)] => format!("Warns about {} and {}", names[a], names[b]),
                    _ => "Warns about CPU, GPU and disks".into(),
                }
            }
            Topic::Power => match self.price() {
                Some(price) => format!("{} per kWh", price.exact()),
                None => "No electricity price yet".into(),
            },
            Topic::History => return self.history_summary(),
            Topic::Start => {
                let start = match self.logon {
                    _ if !self.installed => "Not installed yet",
                    Some(Ok(true)) => "Starts with Windows",
                    Some(Ok(false)) => "Starts when you open it",
                    _ => "Installed",
                };
                match self.chord(0) {
                    Some(c) => format!("{start}\n{} opens it", keys::show(c)),
                    None => start.into(),
                }
            }
            Topic::Safety => {
                let on = |key| self.setting(key) != "0";
                let text = match (on("confirm_kill"), on("confirm_disable")) {
                    (true, true) => "Asks first, before ending or disabling an app",
                    (true, false) => "Asks before ending an app",
                    (false, true) => "Asks before disabling an app",
                    _ => "Does not ask first",
                };
                text.into()
            }
        };
        (text, false)
    }

    pub(super) fn history_summary(&self) -> (String, bool) {
        if let Some(m) = place::shown() {
            let part = m.done as f64 / m.total.max(1) as f64;
            return (format!("Moving, {:.0}%", part.min(1.0) * 100.0), false);
        }
        let place = self.place();
        if place.trouble.is_some() || self.shared.data_dir.is_none() {
            return ("Not recording. See why".into(), true);
        }
        let dir = place.dir.to_string_lossy();
        let drive = match dir.as_bytes() {
            [letter, b':', ..] => format!("on drive {}", letter.to_ascii_uppercase() as char),
            _ => "on another PC".into(),
        };
        match self.size {
            Some(Some(bytes)) => (format!("{} {drive}", fmt::bytes(bytes)), false),
            _ => (format!("Kept {drive}"), false),
        }
    }

    pub(super) fn tabs_shown(&self) -> usize {
        let hidden = self.setting("tabs_hidden");
        let shown = |key: &str| !hidden.split(',').any(|h| h == key);
        TAB_NAMES.iter().filter(|n| shown(n.0)).count()
    }

    /// The critical temperature of the CPU, the GPU or the disks, in °C.
    pub(super) fn limit(&self, i: usize) -> Option<u32> {
        match self.pull {
            Some((at, v)) if at == i => Some(v),
            _ => {
                let set = self.setting(strip::LIMITS[i].0).parse().ok();
                set.filter(|v| super::LIMITS.contains(v))
            }
        }
    }

    /// As it is in the boxes now, also while it is typed.
    pub(super) fn price(&self) -> Option<Price> {
        let typed = |key: &str| match &self.edit {
            Some((f, text)) if f.key == key => text.text.clone(),
            _ => self.setting(key),
        };
        let or = || self.sign.clone();
        Price::new(&typed("price_kwh"), &typed("currency"), or)
    }

    /// What is worth doing first and is not done: setting, name, and why.
    pub(super) fn steps(&self) -> Vec<(Row, &'static str, &'static str)> {
        use crate::sensors::pawnio::State;
        use crate::setup::taskmgr::Redirect;
        let mut all = Vec::new();
        if self.setting(super::STEPS_KEY) == "0" {
            return all;
        }
        if !self.installed {
            let why = "Then it starts with Windows and records from then on.";
            all.push((Row::Start, "Install Task Control", why));
        }
        let off = matches!(*lock(&self.shared.cpu_temp), State::Off | State::Working);
        if off && self.setting("cpu_temp") != "1" {
            let why = "Needs a small driver, which comes with Task Control.";
            all.push((Row::CpuTemp, "Read the CPU temperature", why));
        }
        // It has to be installed for this.
        if self.redirect == Some(Redirect::Off) {
            let why = "Ctrl+Shift+Esc then opens Task Control.";
            all.push((Row::Taskmgr, "Replace Task Manager", why));
        }
        all
    }
}

/// The setting behind a text box or a shortcut, so that a test can see that none is missing.
#[cfg(test)]
pub(super) fn keys_of(row: Row) -> Vec<&'static str> {
    let boxes = FIELDS.iter().filter(|f| f.row == row).map(|f| f.key);
    let more: &[&str] = match row {
        Row::Shortcuts => &[SHORTCUT[0].0, SHORTCUT[1].0],
        Row::Limits => &["temp_max_cpu", "temp_max_gpu", "temp_max_disk"],
        Row::Tabs => &["tabs_hidden"],
        Row::TempUnit => &["temp_unit"],
        Row::CpuTemp => &["cpu_temp"],
        _ => &[],
    };
    let switch = row.switch_key().map(|s| s.0);
    boxes.chain(more.iter().copied()).chain(switch).collect()
}
