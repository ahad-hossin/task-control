//! What there is to set: the topics, how each is set now in a few plain words, and the search.

use super::{Row, Settings, TAB_NAMES};
#[cfg(test)]
use super::{FIELDS, SHORTCUT};
use crate::lang;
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
            Topic::Look => t!("Look", "appearance"),
            Topic::Heat => t!("Temperature"),
            Topic::Power => t!("Power and cost"),
            Topic::History => t!("History"),
            Topic::Start => t!("Start and shortcuts"),
            Topic::Safety => t!("Safety"),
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
            Topic::Look => &[Row::Theme, Row::Accent, Row::Language, Row::Tabs],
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

/// Every setting. The last four stand at the foot of the start page.
pub(super) fn rows() -> impl Iterator<Item = Row> {
    let all = Topic::ALL.into_iter().flat_map(|t| t.rows());
    all.copied()
        .chain([Row::Ai, Row::About, Row::Exit, Row::Support])
}

impl Row {
    /// Where it is. `None`: on the start page.
    pub(super) fn topic(self) -> Option<Topic> {
        Topic::ALL.into_iter().find(|t| t.rows().contains(&self))
    }

    /// What somebody may call it who does not know its name, in English. Marked, so that the
    /// other languages have words of their own.
    fn everyday(self) -> &'static str {
        match self {
            Row::Start => n!("install setup start startup autostart boot login sign in automatic"),
            Row::Updates => n!("update updates upgrade version new newer newest latest release check download \
                 automatic automatically online offline internet network github"),
            Row::Taskmgr => n!("replace default ctrl shift esc taskmgr instead"),
            Row::Theme => n!("theme dark light night day mode black white bright appearance design"),
            Row::Accent => n!("accent colour teal purple blue green orange pink design"),
            Row::Tabs => n!("visible hide show hidden columns cpu memory ram disk gpu graphics net network \
                 internet processes temp power"),
            Row::Shortcuts => n!("hotkey hotkeys key keys combination open show pause ctrl win"),
            Row::AskKill => n!("confirm question kill close end stop terminate warning mistake"),
            Row::AskDisable => n!("confirm question block forbid warning mistake"),
            Row::CpuTemp => n!("processor hot cold heat warm cool cooling fan sensor driver pawnio degrees read"),
            Row::TempUnit => n!("celsius fahrenheit degrees hot cold c f"),
            Row::Limits => n!("critical limit alert alerts warning alarm too hot cold heat overheat cooling cpu \
                 processor gpu graphics card disk ssd degrees"),
            Row::Price => n!("cost costs money euro euros dollar dollars pound currency kwh kilowatt energy \
                 bill expensive cheap"),
            Row::Supply => n!("psu 80 plus watt watts loss electricity"),
            Row::Wall => n!("power plug socket outlet watt watts measure calibrate electricity"),
            Row::PauseRules => n!("priority priorities disabled stop"),
            Row::Full => n!("overload busy slow hang load all everything record capture"),
            Row::Pause => n!("stop off recording private"),
            Row::History => n!("place folder drive move location data save saved storage size space database \
                 repair another"),
            Row::Original => n!("old normal microsoft original"),
            Row::About => n!("version license licence help info information update setup set up first start again"),
            Row::Exit => n!("quit close stop end leave off"),
            Row::Ai => n!("artificial intelligence claude chatgpt gpt assistant mcp connect"),
            Row::Support => n!("donate donation coffee tip money help thanks sponsor pay buy maker developer"),
            Row::Dumps => n!("delete remove crash files space"),
            Row::Keep => n!("automatic automatically auto clear remove erase limit days months old age keep \
                 retention size privacy"),
            Row::Language => n!("language german deutsch spanish español espanol english locale translation"),
            Row::Clear => n!("delete erase remove reset empty wipe forget privacy"),
        }
    }
}

/// A small letter without its accent: many do not type them.
fn bare(c: char) -> char {
    match c {
        'á' | 'à' | 'â' | 'ä' => 'a',
        'é' | 'è' | 'ê' | 'ë' => 'e',
        'í' | 'ì' | 'î' | 'ï' => 'i',
        'ó' | 'ò' | 'ô' | 'ö' => 'o',
        'ú' | 'ù' | 'û' | 'ü' => 'u',
        'ñ' => 'n',
        c => c,
    }
}

/// Every word of `asked` begins a word of `said`. Accents do not count.
fn fits(asked: &str, said: &str) -> bool {
    let words = |s: &str| {
        let s: String = s.to_lowercase().chars().map(bare).collect();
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
        let text = text.replace('\u{20ac}', " euro ").replace('$', " dollar "); // lang: no
        let mut all: Vec<(bool, Row)> = Vec::new();
        for row in rows().filter(|r| self.there(*r)) {
            let name = self.words(row, t).1;
            let topic = row.topic().map_or("", Topic::name);
            // The English words work in every language.
            let (english, english_topic) = lang::english(|| {
                let topic = row.topic().map_or("", Topic::name);
                (self.words(row, t).1, topic)
            });
            let (words, own) = (row.everyday(), lang::get(row.everyday()));
            let all_of_it = format!("{name} {topic} {own} {english} {english_topic} {words}");
            if fits(&text, &all_of_it) {
                all.push((!fits(&text, name) && !fits(&text, english), row));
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
                let name = name.map_or(String::new(), |a| lang::get(a.1).to_lowercase());
                let mut text = match mode {
                    _ if high_contrast_theme(t) => t!("Windows' contrast colors").into(),
                    Mode::Light => tf!("Light, {name}", name = name),
                    Mode::Dark => tf!("Dark, {name}", name = name),
                    Mode::System => tf!("Like Windows, {name}", name = name),
                };
                let shown = self.tabs_shown();
                if shown < TAB_NAMES.len() {
                    let tabs = tf!(
                        "{shown} of {all} tabs",
                        shown = shown,
                        all = TAB_NAMES.len()
                    );
                    text = format!("{text}, {tabs}");
                }
                text
            }
            Topic::Heat => {
                let limits = (0..3).filter_map(|i| Some((i, self.limit(i)?)));
                let limits: Vec<_> = limits.collect();
                match limits[..] {
                    [] if self.setting("cpu_temp") != "1" => t!("CPU temperature is off").into(),
                    [] => t!("No warnings").into(),
                    [(i, v)] => {
                        let v = fmt::temp(u64::from(v) * 10);
                        match i {
                            0 => tf!("Warns when the CPU is above {v}", v = v),
                            1 => tf!("Warns when the GPU is above {v}", v = v),
                            _ => tf!("Warns when a disk is above {v}", v = v),
                        }
                    }
                    [(0, _), (1, _)] => t!("Warns about the CPU and the GPU").into(),
                    [(0, _), _] => t!("Warns about the CPU and a disk").into(),
                    [_, _] => t!("Warns about the GPU and a disk").into(),
                    _ => t!("Warns about CPU, GPU and disks").into(),
                }
            }
            Topic::Power => match self.price() {
                Some(price) => tf!("{price} per kWh", price = price.exact()),
                None => t!("No electricity price yet").into(),
            },
            Topic::History => return self.history_summary(),
            Topic::Start => {
                let start = match self.logon {
                    _ if !self.installed => t!("Not installed yet"),
                    Some(Ok(true)) => t!("Starts with Windows"),
                    Some(Ok(false)) => t!("Starts when you open it"),
                    _ => t!("Installed"),
                };
                match self.chord(0) {
                    Some(c) => {
                        let opens = tf!("{keys} opens it", keys = keys::show(c));
                        format!("{start}\n{opens}")
                    }
                    None => start.into(),
                }
            }
            Topic::Safety => {
                let on = |key| self.setting(key) != "0";
                let text = match (on("confirm_kill"), on("confirm_disable")) {
                    (true, true) => t!("Asks first, before ending or disabling an app"),
                    (true, false) => t!("Asks before ending an app"),
                    (false, true) => t!("Asks before disabling an app"),
                    _ => t!("Does not ask first"),
                };
                text.into()
            }
        };
        (text, false)
    }

    pub(super) fn history_summary(&self) -> (String, bool) {
        if let Some(m) = place::shown() {
            let part = m.done as f64 / m.total.max(1) as f64;
            let percent = fmt::decimal(part.min(1.0) * 100.0, 0);
            return (tf!("Moving, {percent}%", percent = percent), false);
        }
        let place = self.place();
        if place.trouble.is_some() || self.shared.data_dir.is_none() {
            return (t!("Not recording. See why").into(), true);
        }
        let dir = place.dir.to_string_lossy();
        let letter = match dir.as_bytes() {
            [letter, b':', ..] => Some(letter.to_ascii_uppercase() as char),
            _ => None,
        };
        let text = match (self.size.flatten().map(fmt::bytes), letter) {
            (Some(size), Some(letter)) => {
                tf!("{size} on drive {letter}", size = size, letter = letter)
            }
            (Some(size), None) => tf!("{size} on another PC", size = size),
            (None, Some(letter)) => tf!("Kept on drive {letter}", letter = letter),
            (None, None) => t!("Kept on another PC").into(),
        };
        (text, false)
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
            let why = t!("Then it starts with Windows and records from then on.");
            all.push((Row::Start, t!("Install Task Control"), why));
        }
        let off = matches!(*lock(&self.shared.cpu_temp), State::Off | State::Working);
        if off && self.setting("cpu_temp") != "1" {
            let why = t!("Needs a small driver, which comes with Task Control.");
            all.push((Row::CpuTemp, t!("Read the CPU temperature"), why));
        }
        // It has to be installed for this.
        if self.redirect == Some(Redirect::Off) {
            let why = t!("Ctrl+Shift+Esc then opens Task Control.");
            all.push((Row::Taskmgr, t!("Replace Task Manager"), why));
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
        Row::Language => &[lang::SETTING],
        _ => &[],
    };
    let switch = row.switch_key().map(|s| s.0);
    boxes.chain(more.iter().copied()).chain(switch).collect()
}
