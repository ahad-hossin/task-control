//! Lasting rules in Windows: programs that may not start or may not use the network. A5.
//!
//! No thread and no state. Called by the control thread and by `--restore`. Both places are shared
//! with other programs, whose entries are never changed. Everything of ours is found by its name
//! alone, so it can be removed without the database.

use windows::core::{Error, Interface, Result as Win, BSTR};
use windows::Win32::Foundation::{ERROR_UNSUPPORTED_TYPE, E_FAIL, WIN32_ERROR};
use windows::Win32::NetworkManagement::WindowsFirewall::{
    INetFwPolicy2, INetFwRule, INetFwRules, NetFwPolicy2, NetFwRule, NET_FW_ACTION_BLOCK,
    NET_FW_IP_PROTOCOL_ANY, NET_FW_MODIFY_STATE_GP_OVERRIDE, NET_FW_PROFILE2_ALL,
    NET_FW_PROFILE_TYPE2, NET_FW_RULE_DIR_IN, NET_FW_RULE_DIR_OUT,
};
use windows::Win32::Security::Cryptography::{BCryptHash, BCRYPT_SHA256_ALG_HANDLE};
use windows::Win32::System::Com::{CoCreateInstance, IDispatch, CLSCTX_INPROC_SERVER};
use windows::Win32::System::Ole::IEnumVARIANT;
use windows::Win32::System::Variant::VARIANT;

use crate::apps::{fold, is_file_path, windows_dir, AppMeta};
use crate::control::{guard_of, Guard, Rule, RuleKind};
use crate::facts::same_maker;
use crate::lang;
use crate::reg::{self, Root::Machine};
use crate::setup::{self, name, plain, Com};

/// Whether Windows Firewall applies our rules.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Firewall {
    On,
    Off,
    /// A policy decides, or no local rules are allowed.
    Managed,
}

/// Our rules as Windows has them now, with the path of the program each is for.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Found {
    pub whole: Vec<(RuleKind, String)>,
    /// Rules of which only a part is there: we were ended while making or removing them, or another
    /// program changed them. Text for `enable` or `uncut`, which take away what is left; not always
    /// a path.
    pub halves: Vec<(RuleKind, String)>,
}

type Act = Box<dyn Fn(&str) -> Result<(), String> + Send>;
type Cut = Box<dyn Fn(&str, &str) -> Result<Firewall, String> + Send>;

/// The functions of this file that touch Windows, as fields, so that tests of `control` can put
/// others in their place. `Api::default()` is the real ones.
pub struct Api {
    pub disable: Act,
    pub enable: Act,
    pub cut: Cut,
    pub uncut: Act,
    pub found: Box<dyn Fn() -> Result<Found, String> + Send>,
    /// See `setup::take_restored`.
    pub restored: Box<dyn Fn() -> bool + Send>,
}

impl Default for Api {
    fn default() -> Api {
        Api {
            disable: Box::new(disable),
            enable: Box::new(enable),
            cut: Box::new(cut),
            uncut: Box::new(uncut),
            found: Box::new(found),
            restored: Box::new(setup::take_restored),
        }
    }
}

/// Keeps the program at this full path from starting. Fine if it is so already.
pub fn disable(path: &str) -> Result<(), String> {
    guarded(path)?;
    // No list can name every program that Windows, the sign-in or the network needs.
    if fold(path).starts_with(&fold(&format!(r"{}\", windows_dir()))) {
        return Err(IN_WINDOWS.into());
    }
    put(path).map_err(plain)
}

/// Already gone is fine. Also takes a text from `Found::halves`.
pub fn enable(path: &str) -> Result<(), String> {
    let (file, sub) = match path.split_once('\\') {
        Some((file, sub)) if sub.starts_with(SUB) && !is_file_path(path) => (file, sub.into()),
        _ => place(path),
    };
    let file = file.strip_suffix(AWAY).unwrap_or(file);
    if file.is_empty() {
        return Ok(());
    }
    settle(file)
        .and_then(|()| remove(file, &sub))
        .map_err(plain)
}

/// Blocks the network of the program at this full path, in and out. `name` is for the rule's
/// name. The rule is made also when it has no effect now: the result says so. Fine if it is there.
pub fn cut(path: &str, name: &str) -> Result<Firewall, String> {
    guarded(path)?;
    block(path, name).map_err(plain)
}

/// Already gone is fine. Also takes a text from `Found::halves`.
pub fn uncut(path: &str) -> Result<(), String> {
    Wall::open().and_then(|w| w.remove(path)).map_err(plain)
}

/// Every rule of ours in Windows, found without the database.
pub fn found() -> Result<Found, String> {
    let mut all = Found::default();
    let blocked = match blocked() {
        // Nothing is blocked then, so none of our rules is in force.
        Err(e) if e.code() == SERVICE_IS_OFF.to_hresult() => Ok(Vec::new()),
        rules => rules,
    };
    for (kind, rules) in [
        (RuleKind::Disable, disabled()),
        (RuleKind::Network, blocked),
    ] {
        for (path, whole) in rules.map_err(plain)? {
            let to = if whole {
                &mut all.whole
            } else {
                &mut all.halves
            };
            to.push((kind, path));
        }
    }
    Ok(all)
}

/// Removes every rule of ours and says for each whether it worked. Needs no database.
pub fn remove_all() -> Vec<(String, Result<(), String>)> {
    type Undo = fn(&str) -> Result<(), String>;
    let mut done = Vec::new();
    let blocked = match blocked() {
        // Whoever never blocked an app can go on without the service.
        Err(e) if e.code() == SERVICE_IS_OFF.to_hresult() && stored().is_ok_and(|s| !s) => {
            Ok(Vec::new())
        }
        rules => rules,
    };
    for (what, rules, undo) in [
        (t!("Disabled apps"), disabled(), enable as Undo),
        (t!("Blocked networks"), blocked, uncut),
    ] {
        match rules {
            Ok(rules) => done.extend(rules.into_iter().map(|(path, _)| {
                let result = undo(&path);
                (path, result)
            })),
            Err(e) => done.push((what.into(), Err(not_listed(e)))),
        }
    }
    done
}

/// Where Windows keeps the rules of the firewall, also while its service is off.
const WALLS: &str =
    r"SYSTEM\CurrentControlSet\Services\SharedAccess\Parameters\FirewallPolicy\FirewallRules";

/// Whether a rule of our group is kept there. Only read: the service writes it.
fn stored() -> Win<bool> {
    for name in reg::values(Machine, WALLS)? {
        if reg::text(Machine, WALLS, &name)?.is_some_and(|rule| of_group(&rule)) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `v2.33|Action=Block|...|EmbedCtxt=<group>|`
fn of_group(rule: &str) -> bool {
    rule.split('|')
        .any(|part| part.strip_prefix("EmbedCtxt=") == Some(GROUP))
}

/// Why our rules could not be read. Windows keeps those of the firewall while its service is off.
fn not_listed(e: Error) -> String {
    if e.code() == SERVICE_IS_OFF.to_hresult() {
        return t!(
            "The service \"Windows Defender Firewall\" is not running, so its rules cannot be \
             removed. Start the service and run this again."
        )
        .into();
    }
    plain(e)
}

/// The rules to make for `new`, an app that may be one with a rule at another path. `old` gives
/// the app at a path. Changes nothing, and does not ask whether `new` is protected.
pub fn moved(rules: &[Rule], old: impl Fn(&str) -> Option<AppMeta>, new: &AppMeta) -> Vec<Rule> {
    let make = |kind: RuleKind| {
        let mut rules = rules.iter().filter(|r| r.kind == kind);
        if !is_file_path(&new.path) || rules.clone().any(|r| fold(&r.path) == fold(&new.path)) {
            return None;
        }
        // One that Windows does not have any more was taken away by someone, who may have meant it.
        let from = rules.find(|r| {
            r.holds
                && r.value != PINNED
                && old(&r.path).is_some_and(|old| same_maker(&old, new) && reaches(&old, new))
        })?;
        Some(Rule {
            id: 0,
            path: new.path.clone(),
            origin: from.origin.or(Some(from.id)),
            holds: false,
            ..from.clone()
        })
    };
    [
        RuleKind::Disable,
        RuleKind::Network,
        RuleKind::Efficiency,
        RuleKind::Auto,
    ]
    .into_iter()
    .filter_map(make)
    .collect()
}

/// `Rule::value` of a disable or network rule that stays with its path: the user freed another path
/// that it would reach.
pub const PINNED: i64 = 1;

/// Files that many products bring along, or of which several versions are used side by side.
const COMMON: [&str; 15] = [
    "node.exe",
    "python.exe",
    "pythonw.exe",
    "python3.exe",
    "java.exe",
    "javaw.exe",
    "ruby.exe",
    "php.exe",
    "perl.exe",
    "go.exe",
    "dotnet.exe",
    "pwsh.exe",
    "setup.exe",
    "install.exe",
    "installer.exe",
];

/// Whether `new` is `old` in another folder: the same file name, and the same Store package or the
/// version folder of an update. Does not look at who made them.
pub fn reaches(old: &AppMeta, new: &AppMeta) -> bool {
    let package = !old.package.is_empty() && old.package.eq_ignore_ascii_case(&new.package);
    fold(place(&old.path).0) == fold(place(&new.path).0)
        && (package || updated(&old.path, &new.path))
}

/// The paths differ in one folder only, which is a version in both, and the new one is higher.
///
/// shortcut: a program not in `COMMON` that is kept in several versions side by side, in folders
/// that are only a version, looks like an update; ask the user first if that is ever seen.
fn updated(old: &str, new: &str) -> bool {
    let (a, b): (Vec<_>, Vec<_>) = (old.split('\\').collect(), new.split('\\').collect());
    let mut other = a.iter().zip(&b).filter(|(a, b)| fold(a) != fold(b));
    let (Some((from, to)), None) = (other.next(), other.next()) else {
        return false;
    };
    // The address of a server has the form of a version.
    a.len() == b.len()
        && !old.starts_with(r"\\")
        && !COMMON.iter().any(|c| c.eq_ignore_ascii_case(place(new).0))
        && matches!((version(from), version(to)), (Some(a), Some(b)) if a.0 == b.0 && a.1 < b.1)
}

/// `1.2`, `v1.2` or `app-1.2`, as the text before the numbers and the numbers.
fn version(folder: &str) -> Option<(&'static str, Vec<u64>)> {
    let folder = folder.to_ascii_lowercase();
    let (before, numbers) = ["app-", "v", ""]
        .into_iter()
        .find_map(|p| Some((p, folder.strip_prefix(p)?)))?;
    let numbers: Vec<u64> = numbers
        .split('.')
        .map(|n| n.parse().ok())
        .collect::<Option<_>>()?;
    (numbers.len() > 1).then_some((before, numbers))
}

const IN_WINDOWS: &str = n!("Programs in the Windows folder cannot be disabled");

/// The last check before a rule is made, whoever asks: a rule for the wrong program could leave a
/// PC that does not start.
fn guarded(path: &str) -> Result<(), String> {
    let meta = AppMeta {
        path: path.into(),
        ..AppMeta::default()
    };
    if let Some(guard) = guard_of(&meta, true) {
        return Err(guard.to_string());
    }
    // The caller may be a copy from another folder, which only knows its own file.
    if fold(path) == fold(setup::EXE) {
        return Err(Guard::Own.to_string());
    }
    // The stand-in for Task Manager has its place under this name, whatever the folder.
    if place(path).0.eq_ignore_ascii_case("taskmgr.exe") {
        return Err(t!("Windows needs programs of this name to open Task Manager").into());
    }
    Ok(())
}

fn fail<T>(text: &str) -> Win<T> {
    Err(Error::new(E_FAIL, text))
}

/// First 16 digits of the SHA-256 of the path in upper case.
fn hash(path: &str) -> String {
    let bytes: Vec<u8> = fold(path).iter().flat_map(|c| c.to_le_bytes()).collect();
    let mut out = [0u8; 32];
    // SAFETY: a pure function of `bytes`.
    let status = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, &bytes, &mut out) };
    assert!(status.is_ok(), "SHA-256 is a part of Windows");
    out[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// Where tests end us in the middle, or act as another program.
fn at(_step: &'static str) {
    #[cfg(test)]
    tests::at(_step);
}

// ----- Programs that may not start -----
//
// Windows looks under the file name of each program it starts for a program to start in its place.
// With `UseFilter`, a key below that name counts for one full path only, without case. A start by a
// short name, a junction or a `subst` drive gets past this: the control thread ends those.

const PLACE: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options"; // lang: no
/// Our keys below the file name, followed by `hash`.
const SUB: &str = name!("TaskControl", "-");
/// Added to the file name while we build a key or take it away. No file can have such a name, so
/// Windows never looks there, and `reg::rename` makes it the real one in one step.
const AWAY: &str = name!("?TaskControl", "");
/// What we made around our own key, as the bits below.
const MADE: &str = name!("TaskControl", "Made"); // lang: no
const KEY: u32 = 1;
/// `UseFilter` was missing, or it was 0.
const ADDED: u32 = 2;
const WAS_0: u32 = 4;
const NEWER: &str = n!("A newer version of Task Control made a rule for this file name");

/// The mark says something that only a newer version knows.
fn is_newer(made: u32) -> bool {
    made & !(KEY | ADDED | WAS_0) != 0
}
const FILTER: &str = "FilterFullPath";
const USE: &str = "UseFilter";
const DEBUGGER: &str = "Debugger"; // lang: no

/// The names of the keys for a path: that of its file, and ours below it.
fn place(path: &str) -> (&str, String) {
    let file = path.rsplit('\\').next().unwrap_or_default();
    (file, format!("{SUB}{}", hash(path)))
}

fn key_of(file: &str) -> String {
    format!(r"{PLACE}\{file}")
}

/// Starts in place of the program. A part of Windows that ends at once and shows nothing. Never a
/// file of ours: programs that run as administrator would start it.
fn nothing() -> String {
    format!(r"{}\System32\systray.exe", windows_dir())
}

/// A value of a type that Windows does not read here is none.
fn readable<T>(value: Win<Option<T>>) -> Win<Option<T>> {
    match value {
        Err(e) if e.code() == ERROR_UNSUPPORTED_TYPE.to_hresult() => Ok(None),
        value => value,
    }
}

fn put(path: &str) -> Win<()> {
    let (file, sub) = place(path);
    if file.is_empty() || !is_file_path(path) {
        return fail(t!("Only a program with a full path can be disabled"));
    }
    settle(file)?;
    let key = key_of(file);
    if reg::exists(Machine, &format!(r"{key}\{sub}"))? {
        if read(file, &sub)?.1 {
            return Ok(());
        }
        remove(file, &sub)?;
    }
    let make = || {
        if reg::exists(Machine, &key)? || !build(file, &sub, path)? {
            refuse(&key, path, is_off(&key)?)?;
            at("looked");
            add(&key, &sub, path)?;
        }
        at("made");
        // Another program may have been here since we looked.
        refuse(&key, path, false)?;
        if !read(file, &sub)?.1 {
            return fail(t!("Windows did not keep the rule"));
        }
        Ok(())
    };
    let made = make();
    if made.is_err() {
        // A foreign key is as it was before; what this cannot take away, `found` reports.
        let _ = settle(file).and_then(|()| remove(file, &sub));
    }
    made
}

/// Makes the key for this file name with our rule in it. It is there whole or not at all. False:
/// another program has just made one.
fn build(file: &str, sub: &str, path: &str) -> Win<bool> {
    let away = key_of(file) + AWAY;
    reg::create(Machine, &away, false)?;
    at("key");
    reg::set_number(Machine, &away, MADE, KEY | ADDED)?;
    at("mark");
    write(&format!(r"{away}\{sub}"), path)?;
    reg::set_number(Machine, &away, USE, 1)?;
    at("filter");
    if reg::rename(Machine, &away, file)? {
        return Ok(true);
    }
    settle_ours(&away)?;
    Ok(false)
}

/// Adds our rule to a key that is there. Until the last step it does nothing.
fn add(key: &str, sub: &str, path: &str) -> Win<()> {
    let made = reg::number(Machine, key, MADE)?.unwrap_or(0);
    if is_newer(made) {
        return fail(lang::get(NEWER));
    }
    write(&format!(r"{key}\{sub}"), path)?;
    if is_off(key)? {
        let was = reg::number(Machine, key, USE)?;
        let bit = if was.is_none() { ADDED } else { WAS_0 };
        reg::set_number(Machine, key, MADE, made & KEY | bit)?;
        at("mark");
        reg::set_number(Machine, key, USE, 1)?;
        at("filter");
    }
    Ok(())
}

fn write(own: &str, path: &str) -> Win<()> {
    // Windows compares with the name it uses itself, which is another one for a network path.
    let filter = match path.strip_prefix(r"\\") {
        Some(rest) => format!(r"UNC\{rest}"),
        None => path.into(),
    };
    reg::create(Machine, own, false)?;
    at("own key"); // lang: no
    reg::set_text(Machine, own, FILTER, &filter)?;
    at("path");
    reg::set_text(Machine, own, DEBUGGER, &nothing())?;
    at("debugger");
    Ok(())
}

/// Whether Windows ignores the paths below this key.
fn is_off(key: &str) -> Win<bool> {
    match reg::number(Machine, key, USE)? {
        None | Some(0) => Ok(true),
        Some(1) => Ok(false),
        Some(_) => fail(t!(
            "Another program has a setting for this file name that is not known"
        )),
    }
}

/// An error if our rule would get in the way of another program's. `off`: its paths do not count
/// now, and we would change that.
fn refuse(key: &str, path: &str, off: bool) -> Win<()> {
    let own = |sub: &String| sub.starts_with(SUB);
    for sub in reg::subkeys(Machine, key)?.iter().filter(|s| !own(s)) {
        let filter = readable(reg::text(Machine, &format!(r"{key}\{sub}"), FILTER))?;
        let Some(filter) = filter else { continue };
        if off || fold(&to_path(filter)) == fold(path) {
            return fail(t!(
                "Another program has already changed how Windows starts this app"
            ));
        }
    }
    Ok(())
}

fn to_path(filter: String) -> String {
    match filter.strip_prefix(r"UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => filter,
    }
}

/// One rule of ours: its path, and whether it works. Without a path that belongs to its name, a
/// text for `enable`.
fn read(file: &str, sub: &str) -> Win<(String, bool)> {
    let key = key_of(file);
    let own = format!(r"{key}\{sub}");
    let path = to_path(readable(reg::text(Machine, &own, FILTER))?.unwrap_or_default());
    let (its_file, its_sub) = place(&path);
    if fold(its_file) != fold(file) || its_sub != sub {
        return Ok((format!(r"{file}\{sub}"), false));
    }
    let whole = readable(reg::text(Machine, &own, DEBUGGER))? == Some(nothing())
        && readable(reg::number(Machine, &key, USE))? == Some(1)
        && reg::is_protected(&own)?;
    Ok((path, whole))
}

/// Every rule of this kind, as from `read`, and what is left of others.
fn disabled() -> Win<Vec<(String, bool)>> {
    let mut all = Vec::new();
    for file in reg::subkeys(Machine, PLACE)? {
        if file.ends_with(AWAY) {
            all.push((file, false));
            continue;
        }
        let key = key_of(&file);
        let before = all.len();
        for sub in reg::subkeys(Machine, &key)? {
            if sub.starts_with(SUB) {
                all.push(read(&file, &sub)?);
            }
        }
        let made = || Ok::<_, Error>(reg::values(Machine, &key)?.iter().any(|v| v == MADE));
        if all.len() == before && made()? {
            all.push((file, false));
        }
    }
    Ok(all)
}

/// Our rule first, then, with the last one, what we made around it.
fn remove(file: &str, sub: &str) -> Win<()> {
    let key = key_of(file);
    reg::delete_key(Machine, &format!(r"{key}\{sub}"))?;
    at("rule gone"); // lang: no
    let Some(made) = reg::number(Machine, &key, MADE)? else {
        return Ok(());
    };
    let subs = reg::subkeys(Machine, &key)?;
    if subs.iter().any(|s| s.starts_with(SUB)) {
        return Ok(());
    }
    // What it means is not known here, so that version has to take it away.
    if is_newer(made) {
        return fail(lang::get(NEWER));
    }
    if made & KEY != 0 && only_ours(&key)? {
        at("looked");
        // Whoever opens it by name from now on finds none and makes a new one. Whoever has it open
        // gets a moment to finish, and only then is it looked at again and deleted.
        if !reg::rename(Machine, &key, &format!("{file}{AWAY}"))? {
            return fail(t!("Windows is still busy with this file name. Try again"));
        }
        at("away");
        std::thread::sleep(std::time::Duration::from_millis(20));
        return settle(file);
    }
    clean(&key, made)
}

/// Nothing of another program is in the key.
fn only_ours(key: &str) -> Win<bool> {
    let ours = |v: &String| [MADE, USE].contains(&v.as_str());
    let subs = reg::subkeys(Machine, key)?;
    Ok(subs.iter().all(|s| s.starts_with(SUB)) && reg::values(Machine, key)?.iter().all(ours))
}

/// Takes our values out of a key that stays.
fn clean(key: &str, made: u32) -> Win<()> {
    let others = || Ok::<_, Error>(!reg::subkeys(Machine, key)?.is_empty());
    if made & (ADDED | WAS_0) != 0 && !others()? {
        if made & ADDED != 0 {
            reg::delete_value(Machine, key, USE)?;
        } else {
            reg::set_number(Machine, key, USE, 0)?;
        }
        at("filter off"); // lang: no
        if others()? {
            reg::set_number(Machine, key, USE, 1)?; // one that has just come and counts on it
        }
    }
    reg::delete_value(Machine, key, MADE)
}

/// Deletes the key that `build` or `remove` left under its other name. What another program has put
/// into it meanwhile goes back to the real name.
fn settle(file: &str) -> Win<()> {
    let away = key_of(file) + AWAY;
    if !reg::exists(Machine, &away)? || settle_ours(&away)? {
        return Ok(());
    }
    let made = reg::number(Machine, &away, MADE)?.unwrap_or(0);
    clean(&away, made)?;
    if !reg::rename(Machine, &away, file)? {
        return fail(t!(
            "Another program is changing how Windows starts this app. Try again"
        ));
    }
    Ok(())
}

/// False: there is something of another program in it, so it is still there.
fn settle_ours(away: &str) -> Win<bool> {
    for sub in reg::subkeys(Machine, away)? {
        if sub.starts_with(SUB) {
            reg::delete_key(Machine, &format!(r"{away}\{sub}"))?;
        }
    }
    let ours = only_ours(away)?;
    if ours {
        reg::delete_key(Machine, away)?;
    }
    Ok(ours)
}

// ----- Programs without network -----

const GROUP: &str = name!("Task Control", "");
const SERVICE_IS_OFF: WIN32_ERROR = WIN32_ERROR(1753); // EPT_S_NOT_REGISTERED

struct Wall {
    policy: INetFwPolicy2,
    rules: INetFwRules,
    _com: Com, // last: it is dropped last
}

/// A rule of ours.
struct Mine {
    rule: INetFwRule,
    name: String,
    path: String,
    out: bool,
    /// It blocks everything in its direction.
    whole: bool,
}

fn wall_name(app: &str, path: &str, out: bool) -> String {
    let way = if out { "out" } else { "in" };
    // Windows refuses this character.
    let app = app.replace('|', " ");
    format!("{GROUP}: {app} [{}] {way}", hash(path))
}

impl Wall {
    fn open() -> Win<Wall> {
        let com = Com::new();
        // SAFETY: COM calls.
        unsafe {
            let policy: INetFwPolicy2 =
                CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER)?;
            Ok(Wall {
                rules: policy.Rules()?,
                policy,
                _com: com,
            })
        }
    }

    /// Our rules: those of our group with a name that only we give.
    fn ours(&self) -> Win<Vec<Mine>> {
        let mut all = Vec::new();
        // SAFETY: COM calls; `n` is how many of `next` were filled.
        unsafe {
            let list: IEnumVARIANT = self.rules._NewEnum()?.cast()?;
            loop {
                let (mut next, mut n) = ([VARIANT::default()], 0);
                list.Next(&mut next, &mut n).ok()?;
                if n == 0 {
                    return Ok(all);
                }
                let rule: INetFwRule = IDispatch::try_from(&next[0])?.cast()?;
                if rule.Grouping()? == GROUP {
                    all.extend(mine(rule)?);
                }
            }
        }
    }

    fn of(&self, path: &str) -> Win<Vec<Mine>> {
        let (same, mark) = (fold(path), format!("[{}]", hash(path)));
        let mut all = self.ours()?;
        all.retain(|m| fold(&m.path) == same || m.name.contains(&mark));
        Ok(all)
    }

    fn remove(&self, path: &str) -> Win<()> {
        for m in self.of(path)? {
            // Windows removes by name, and names may be there twice: this one is not.
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
            let app = format!("removing {}", now.map_or(0, |d| d.as_nanos())); // lang: no
            let name = BSTR::from(wall_name(&app, &m.path, m.out));
            // SAFETY: COM calls.
            unsafe {
                m.rule.SetName(&name)?;
                self.rules.Remove(&name)?;
            }
            at("wall gone"); // lang: no
        }
        Ok(())
    }

    fn add(&self, path: &str, app: &str, out: bool) -> Win<()> {
        // SAFETY: COM calls.
        unsafe {
            let rule: INetFwRule = CoCreateInstance(&NetFwRule, None, CLSCTX_INPROC_SERVER)?;
            rule.SetName(&wall_name(app, path, out).as_str().into())?;
            rule.SetDescription(
                &t!("To remove this rule, allow the network in Task Control.").into(),
            )?;
            rule.SetApplicationName(&path.into())?;
            rule.SetGrouping(&GROUP.into())?;
            rule.SetDirection(if out {
                NET_FW_RULE_DIR_OUT
            } else {
                NET_FW_RULE_DIR_IN
            })?;
            rule.SetAction(NET_FW_ACTION_BLOCK)?;
            rule.SetProfiles(NET_FW_PROFILE2_ALL.0)?;
            rule.SetEnabled(true.into())?;
            self.rules.Add(&rule)
        }
    }

    fn state(&self) -> Win<Firewall> {
        // SAFETY: COM calls.
        unsafe {
            if self.policy.LocalPolicyModifyState()? == NET_FW_MODIFY_STATE_GP_OVERRIDE {
                return Ok(Firewall::Managed);
            }
            let current = self.policy.CurrentProfileTypes()?;
            for profile in [1, 2, 4] {
                // Without a network there is no current one, so all count.
                let counts = current & profile != 0 || current & 7 == 0;
                let on = self
                    .policy
                    .get_FirewallEnabled(NET_FW_PROFILE_TYPE2(profile))?;
                if counts && !on.as_bool() {
                    return Ok(Firewall::Off);
                }
            }
            Ok(Firewall::On)
        }
    }
}

/// `None`: another program or the user made it, although it is in our group.
fn mine(rule: INetFwRule) -> Win<Option<Mine>> {
    // SAFETY: COM calls.
    unsafe {
        let name = String::from_utf16_lossy(&rule.Name()?);
        let Some((mark, out)) = marked(&name) else {
            return Ok(None);
        };
        let path = String::from_utf16_lossy(&rule.ApplicationName()?);
        let way = if out {
            NET_FW_RULE_DIR_OUT
        } else {
            NET_FW_RULE_DIR_IN
        };
        let whole = mark == hash(&path)
            && rule.Enabled()?.as_bool()
            && rule.Action()? == NET_FW_ACTION_BLOCK
            && rule.Direction()? == way
            && rule.Protocol()? == NET_FW_IP_PROTOCOL_ANY.0
            && rule.Profiles()? == NET_FW_PROFILE2_ALL.0
            && rule.LocalAddresses()? == "*"
            && rule.RemoteAddresses()? == "*"
            && rule.InterfaceTypes()? == "All" // lang: no
            && rule.ServiceName()?.is_empty();
        Ok(Some(Mine {
            rule,
            path,
            out,
            whole,
            name,
        }))
    }
}

/// The hash in a name of `wall_name`, and whether it is for the way out.
fn marked(name: &str) -> Option<(&str, bool)> {
    let rest = name.strip_prefix(GROUP)?.strip_prefix(": ")?;
    let (rest, way) = rest.rsplit_once("] ")?;
    let mark = rest.rsplit_once('[')?.1;
    let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
    let out = match way {
        "out" => true,
        "in" => false,
        _ => return None,
    };
    (mark.len() == 16 && mark.bytes().all(hex)).then_some((mark, out))
}

fn is_whole(rules: &[Mine]) -> bool {
    let has = |out| rules.iter().any(|m| m.whole && m.out == out);
    has(true) && has(false)
}

fn block(path: &str, app: &str) -> Win<Firewall> {
    let wall = Wall::open()?;
    if !is_whole(&wall.of(path)?) {
        let make = || {
            wall.remove(path)?;
            wall.add(path, app, true)?;
            at("out");
            wall.add(path, app, false)?;
            at("in");
            if !is_whole(&wall.of(path)?) {
                return fail(t!("Windows Firewall did not keep the rule"));
            }
            Ok(())
        };
        if let Err(e) = make() {
            let _ = wall.remove(path);
            return Err(e);
        }
    }
    wall.state()
}

/// The path of every blocked program, and whether its rules are both there and complete.
fn blocked() -> Win<Vec<(String, bool)>> {
    let wall = Wall::open()?;
    let mut rest = wall.ours()?;
    let mut all = Vec::new();
    while let Some(path) = rest.first().map(|m| fold(&m.path)) {
        let these: Vec<Mine>;
        (these, rest) = rest.into_iter().partition(|m| fold(&m.path) == path);
        all.push((these[0].path.clone(), is_whole(&these)));
    }
    Ok(all)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{Ipv6Addr, SocketAddr, SocketAddrV6, TcpStream, ToSocketAddrs, UdpSocket};
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::time::Duration;

    use super::*;
    use crate::facts::Sign;
    use crate::single::{is_elevated, tests::run_child_unelevated, tests::CHILD_VAR};

    type Hook = Box<dyn FnMut(&str)>;
    thread_local! {
        static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
    }

    pub fn at(step: &str) {
        let hook = HOOK.take();
        if let Some(mut hook) = hook {
            hook(step);
            HOOK.set(Some(hook));
        }
    }

    /// The names of the steps that `f` goes through.
    fn steps(f: impl FnOnce()) -> Vec<String> {
        let seen = std::rc::Rc::new(RefCell::new(Vec::new()));
        let to = seen.clone();
        HOOK.set(Some(Box::new(move |s| to.borrow_mut().push(s.into()))));
        f();
        HOOK.set(None);
        seen.take()
    }

    /// Ends `f` at its step number `n`, as if the program had been ended there.
    fn ended_at(n: usize, f: impl FnOnce()) {
        let mut left = n;
        HOOK.set(Some(Box::new(move |_| {
            if left == 0 {
                std::panic::resume_unwind(Box::new("ended"));
            }
            left -= 1;
        })));
        assert!(catch_unwind(AssertUnwindSafe(f)).is_err());
        HOOK.set(None);
    }

    /// Runs `f`, and `other` as another program at step number `n`.
    fn meanwhile<T>(n: usize, mut other: impl FnMut() + 'static, f: impl FnOnce() -> T) -> T {
        let mut left = n as isize;
        HOOK.set(Some(Box::new(move |_| {
            if left == 0 {
                other();
            }
            left -= 1;
        })));
        let done = f();
        HOOK.set(None);
        done
    }

    /// What changes the PC as a whole runs only on the machine that is thrown away.
    fn on_github() -> bool {
        let is = std::env::var("GITHUB_ACTIONS").is_ok_and(|v| v == "true");
        if !is {
            println!("skipped: only on GitHub, because it changes settings of the whole PC");
        }
        is
    }

    const FILE: &str = "taskcontrol-test-target.exe";

    /// Folders with a small program of the name `FILE`. Takes everything back, also after a failure.
    struct Clean(PathBuf);

    impl Clean {
        fn start(test: &str) -> Option<Clean> {
            if !is_elevated() {
                println!(
                    "skipped: this test needs administrator rights, so it proves nothing here"
                );
                return None;
            }
            let dir = format!("taskcontrol block {test} {}", std::process::id());
            let c = Clean(std::env::temp_dir().canonicalize().unwrap().join(dir));
            c.now();
            Some(c)
        }

        /// The path of a new copy in this folder below ours.
        fn copy(&self, dir: &str) -> String {
            let path = self.0.join(dir).join(FILE);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let from = format!(r"{}\System32\hostname.exe", windows_dir());
            fs::copy(from, &path).unwrap();
            path.to_str().unwrap().trim_start_matches(r"\\?\").into()
        }

        fn now(&self) {
            HOOK.set(None);
            let _ = reg::delete_key(Machine, &key_of(FILE));
            let _ = reg::delete_key(Machine, &(key_of(FILE) + AWAY));
            for (what, result) in remove_all() {
                println!("cleaned {what}: {result:?}");
            }
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    impl Drop for Clean {
        fn drop(&mut self) {
            self.now();
        }
    }

    /// Whether the program really starts: it prints the name of the PC.
    fn runs(path: &str) -> bool {
        let long = if path.starts_with(r"\\") {
            path.into()
        } else {
            format!(r"\\?\{path}")
        };
        let out = Command::new(long).output().unwrap();
        assert!(out.status.success(), "{path}: {out:?}");
        !out.stdout.is_empty()
    }

    /// Everything under the file name, with all types and values, as Windows prints it.
    fn dump() -> String {
        let key = format!(r"HKLM\{}", key_of(FILE));
        let mut out = String::new();
        for key in [key.clone(), key + AWAY] {
            let mut c = Command::new("reg");
            let printed = c.args(["query", &key, "/s"]).output().unwrap();
            out += &String::from_utf8_lossy(&printed.stdout);
        }
        out
    }

    fn all_disabled() -> (Vec<String>, Vec<String>) {
        let (whole, half): (Vec<_>, Vec<_>) = disabled().unwrap().into_iter().partition(|r| r.1);
        let paths = |v: Vec<(String, bool)>| v.into_iter().map(|r| r.0).collect();
        (paths(whole), paths(half))
    }

    // ----- Without administrator rights -----

    #[test]
    fn names_come_from_the_path_without_case() {
        // SHA-256 of "C:\Ü\A.EXE" in UTF-16.
        assert_eq!(hash(r"c:\ü\a.exe"), "d93b2c6dc076435a");
        assert_eq!(hash(r"C:\Ü\A.EXE"), hash(r"c:\ü\a.exe"));
        assert_ne!(hash(r"C:\Ü\A.EXE"), hash(r"C:\U\A.EXE"));
        let (file, sub) = place(r"C:\a b\Prog.exe");
        assert_eq!((file, sub.len()), ("Prog.exe", SUB.len() + 16));
        assert_eq!(to_path(r"UNC\pc\share\a.exe".into()), r"\\pc\share\a.exe");
        assert!([SUB, AWAY, MADE, GROUP].iter().all(|n| n.contains(" Test")));

        for app in ["App", "a|b", "] in", "[0123456789abcdef] out", ""] {
            for out in [true, false] {
                let name = wall_name(app, r"C:\a.exe", out);
                assert!(!name.contains('|'));
                assert_eq!(marked(&name), Some((&*hash(r"C:\a.exe"), out)), "{name}");
            }
        }
        for name in [
            "",
            GROUP,
            "Other: x [0123456789abcdef] out",
            &format!("{GROUP}: my own rule"),
            &format!("{GROUP}: x [0123456789abcde] out"),
            &format!("{GROUP}: x [0123456789abcdeX] out"),
            &format!("{GROUP}: x [0123456789abcdef] both"),
        ] {
            assert_eq!(marked(name), None, "{name}");
        }
    }

    #[test]
    fn no_rule_for_windows() {
        let win = windows_dir();
        for file in [
            r"System32\csrss.exe",
            r"System32\Taskmgr.exe",
            r"System32\systray.exe",
            r"system32\CMD.exe",
            "explorer.exe",
            r"Temp\..\System32\csrss.exe",
        ] {
            let path = format!(r"{win}\{file}");
            assert!(
                disable(&path).is_err() && cut(&path, "x").is_err(),
                "{path}"
            );
        }
        for path in ["", "Registry", "a.exe", r"\\?\C:\a.exe", r"D:\Taskmgr.EXE"] {
            assert!(guarded(path).is_err(), "{path}");
        }
        // The installed copy, whichever copy asks.
        let exe = setup::EXE.to_uppercase();
        assert_eq!(disable(&exe), Err(Guard::Own.to_string()));
        assert_eq!(cut(&exe, "x"), Err(Guard::Own.to_string()));
        for path in [r"C:\Program Files\App\csrss.exe", r"\\pc\share\a.exe"] {
            assert_eq!(guarded(path), Ok(()));
        }
        // Not on any list, but the network or updates need them.
        for file in [r"System32\wlanext.exe", r"servicing\TrustedInstaller.exe"] {
            let path = format!(r"{win}\{file}");
            assert_eq!(disable(&path.to_uppercase()), Err(IN_WINDOWS.into()));
            assert_eq!(guarded(&path), Ok(()));
        }
    }

    #[test]
    fn a_firewall_that_is_off_is_an_error_to_remove_all() {
        assert!(not_listed(SERVICE_IS_OFF.to_hresult().into()).contains("Start the service"));
        assert!(!not_listed(E_FAIL.into()).contains("service"));
        let rule = |group: &str| format!("v2.33|Action=Block|App=C:\\a.exe|EmbedCtxt={group}|");
        assert!(of_group(&rule(GROUP)));
        assert!(!of_group(&rule("Other")) && !of_group(&rule(&format!("{GROUP} 2"))));
        assert!(!of_group(&format!("v2.33|Name={GROUP}|")));
        // Reads what Windows has: the place is right, and the test group is in no real rule.
        assert!(reg::values(Machine, WALLS).unwrap().len() > 10);
        assert_eq!(stored(), Ok(false));
    }

    #[test]
    fn only_a_version_folder_is_an_update() {
        for (old, new) in [
            (r"C:\App\1.0\a.exe", r"C:\App\1.1\a.exe"),
            (r"C:\App\1.9\a.exe", r"c:\app\1.10\A.exe"),
            (r"C:\App\120.0.1\bin\a.exe", r"C:\App\121.0\bin\a.exe"),
            (r"C:\App\app-1.0.9\a.exe", r"C:\App\App-1.0.10\a.exe"),
            (r"C:\App\v1.0\a.exe", r"C:\App\v2.0\a.exe"),
        ] {
            assert!(updated(old, new), "{old} {new}");
            assert!(!updated(new, old), "back: {new} {old}");
        }
        for (old, new) in [
            (r"C:\App\1.0\a.exe", r"C:\App\1.0\a.exe"),
            // Another product, or a folder that has another meaning.
            (r"C:\One\a.exe", r"C:\Two\a.exe"),
            (r"C:\One\1.0\a.exe", r"C:\Two\1.1\a.exe"),
            (r"C:\App\1.0\a.exe", r"C:\App\beta\a.exe"),
            (r"C:\App\1.0\a.exe", r"C:\App\v1.1\a.exe"),
            (r"C:\App\1.0\2.0\a.exe", r"C:\App\1.1\2.1\a.exe"),
            (r"C:\App\1.0\a.exe", r"C:\App\1.1\x64\a.exe"),
            (r"C:\App\a.exe", r"C:\App\1.1\a.exe"),
            (r"C:\Temp\1234\a.exe", r"C:\Temp\1235\a.exe"),
            (r"C:\One 1.0\a.exe", r"C:\Two 1.1\a.exe"),
            (r"C:\Studio 11.0\a.exe", r"C:\Studio 12.0\a.exe"),
            (r"\\10.0.0.1\x\a.exe", r"\\10.0.0.2\x\a.exe"),
            // Several versions side by side, or an installer of anything.
            (r"C:\nvm\v18.0.0\node.exe", r"C:\nvm\v20.0.0\node.exe"),
            (r"C:\py\3.11.4\python.exe", r"C:\py\3.12.0\Python.exe"),
            (r"C:\Python311\python.exe", r"C:\Python312\python.exe"),
            (r"C:\Temp\1.0\setup.exe", r"C:\Temp\1.1\SETUP.EXE"),
        ] {
            assert!(!updated(old, new), "{old} {new}");
        }
    }

    #[test]
    fn moved_only_to_the_same_app() {
        let app = |path: &str, signer: &str| AppMeta {
            path: path.into(),
            sign: if signer.is_empty() {
                Sign::None
            } else {
                Sign::Valid
            },
            signer: signer.into(),
            ..AppMeta::default()
        };
        let rule = |id, kind, path: &str| Rule {
            id,
            kind,
            path: path.into(),
            value: 0,
            undo: None,
            origin: None,
            holds: true,
        };
        let old = app(r"C:\App\1.0\app.exe", "Maker");
        let new = app(r"C:\App\1.1\APP.exe", "Maker");
        let rules = [
            rule(4, RuleKind::Priority, &old.path),
            rule(5, RuleKind::Disable, &old.path),
            rule(6, RuleKind::Network, &old.path),
            rule(7, RuleKind::Efficiency, &old.path),
            rule(8, RuleKind::Auto, &old.path),
        ];
        let to = |rules: &[Rule], old: &AppMeta, new: &AppMeta| -> Vec<(RuleKind, Option<i64>)> {
            let made = moved(rules, |p| (p == old.path).then(|| old.clone()), new);
            assert!(made.iter().all(|r| r.path == new.path && r.id == 0));
            made.iter().map(|r| (r.kind, r.origin)).collect()
        };
        let both = [
            (RuleKind::Disable, Some(5)),
            (RuleKind::Network, Some(6)),
            (RuleKind::Efficiency, Some(7)),
            (RuleKind::Auto, Some(8)),
        ];
        assert_eq!(to(&rules, &old, &new), both);

        // From one that was itself extended: the first one stays the origin.
        let mut second = rule(9, RuleKind::Disable, &old.path);
        second.origin = Some(5);
        assert_eq!(to(&[second], &old, &new), both[..1]);
        // It has its own already.
        let ruled = [
            rules[1].clone(),
            rule(7, RuleKind::Disable, &new.path.to_uppercase()),
        ];
        assert_eq!(to(&ruled, &old, &new), []);
        // Windows does not have the old one any more.
        let mut gone = rules[1].clone();
        gone.holds = false;
        assert_eq!(to(&[gone], &old, &new), []);
        // The user freed another path of it.
        let mut pinned = rules[1].clone();
        pinned.value = PINNED;
        assert_eq!(to(&[pinned], &old, &new), []);

        let mut bad = new.clone();
        bad.sign = Sign::Bad;
        for (why, new) in [
            ("other maker", app(&new.path, "Other")),
            ("unsigned", app(&new.path, "")),
            ("signature does not hold", bad),
            ("other file name", app(r"C:\App\1.1\app2.exe", "Maker")),
            ("no path", app("app.exe", "Maker")),
            ("other product", app(r"C:\Other\1.1\app.exe", "Maker")),
        ] {
            assert_eq!(to(&rules, &old, &new), [], "{why}");
        }
        let unsigned = app(&old.path, "");
        assert_eq!(to(&rules, &unsigned, &app(&new.path, "")), []);
        // A Store app: its folder has the version in it.
        let (mut a, mut b) = (unsigned, app(&new.path, ""));
        a.package = "Maker.App_abc".into();
        b.package = "Maker.App_abc".into();
        assert_eq!(to(&rules, &a, &b), both);
        assert_eq!(moved(&rules, |_| None, &new), []);
    }

    // ----- With administrator rights: programs that may not start -----

    /// R4 to R7.
    #[test]
    #[ignore = "needs admin"]
    fn admin_disable_stops_only_that_file() {
        let Some(c) = Clean::start("disable") else {
            return;
        };
        let (a, b) = (c.copy("a folder"), c.copy("other"));
        let upper = a.to_uppercase();
        assert!(runs(&a) && runs(&b));
        put(&a).unwrap();
        println!("{}", dump());
        put(&upper).unwrap(); // again
        assert!(!runs(&a) && !runs(&upper) && runs(&b));
        assert_eq!(all_disabled(), (vec![a.clone()], vec![]));

        // Two in one key, each on its own.
        put(&b).unwrap();
        assert!(!runs(&a) && !runs(&b));
        enable(&upper).unwrap();
        assert!(runs(&a) && !runs(&b));
        enable(&b).unwrap();
        enable(&b).unwrap(); // gone already
        assert!(runs(&b) && dump().is_empty(), "{}", dump());

        let mut long = String::from("long");
        while long.len() < 600 {
            long += &format!(r"\{}", "d".repeat(100));
        }
        let long = {
            let dir = format!(r"\\?\{}", c.0.display()).replace(r"\\?\\\?\", r"\\?\");
            let path = Path::new(&dir).join(&long).join(FILE);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::copy(a.clone(), &path).unwrap();
            path.to_str()
                .unwrap()
                .trim_start_matches(r"\\?\")
                .to_string()
        };
        let share = format!(r"\\localhost\{}", a.replacen(':', "$", 1));
        for path in [
            c.copy("Программа Ж ü 程序 😀"),
            c.copy("100%TEMP% [x] & 'y'"),
            long,
            share,
        ] {
            assert!(runs(&path), "{path}");
            put(&path).unwrap();
            assert!(!runs(&path), "{path}");
            assert_eq!(all_disabled().0, std::slice::from_ref(&path));
            enable(&path).unwrap();
            assert!(runs(&path), "{path}");
        }

        // A drive that is not there.
        let gone = format!(r"Q:\nowhere\{FILE}");
        assert!(!Path::new(r"Q:\").exists());
        put(&gone).unwrap();
        assert_eq!(all_disabled().0, [gone]);
        let all = remove_all();
        assert!(all.len() == 1 && all[0].1.is_ok(), "{all:?}");
        assert!(dump().is_empty());
    }

    /// What another program may have there before us.
    fn foreign(before: &str) {
        let key = key_of(FILE);
        reg::create(Machine, &key, false).unwrap();
        let sub = format!(r"{key}\other tool");
        let debugger = format!(r"{}\System32\where.exe", windows_dir());
        match before {
            "base values" => {
                reg::set_text(Machine, &key, DEBUGGER, &debugger).unwrap();
                reg::set_bytes(Machine, &key, "Other", &[0, 1, 2]).unwrap();
            }
            "off" => reg::set_number(Machine, &key, USE, 0).unwrap(),
            "empty" => {}
            "a path" => {
                reg::create(Machine, &sub, false).unwrap();
                reg::set_text(Machine, &sub, FILTER, r"C:\other\x.exe").unwrap();
                reg::set_text(Machine, &sub, DEBUGGER, &debugger).unwrap();
                reg::set_number(Machine, &key, USE, 1).unwrap();
            }
            other => panic!("{other}"),
        }
    }
    const FOREIGN: [&str; 4] = ["base values", "off", "empty", "a path"];

    #[test]
    #[ignore = "needs admin"]
    fn admin_entries_of_others_stay_as_they_are() {
        let Some(c) = Clean::start("others") else {
            return;
        };
        let (a, b) = (c.copy("a"), c.copy("b"));
        let key = key_of(FILE);
        for what in FOREIGN {
            foreign(what);
            let before = dump();
            put(&a).unwrap();
            println!("{what}:\n{}", dump());
            // With base values the program of the other tool starts, and says nothing on success.
            assert!(!runs_quietly(&a), "{what}");
            assert_eq!(runs_quietly(&b), what != "base values", "{what}");
            put(&b).unwrap();
            enable(&a).unwrap();
            assert!(!runs_quietly(&b), "{what}");
            enable(&b).unwrap();
            assert_eq!(dump(), before, "{what}");
            reg::delete_key(Machine, &key).unwrap();
        }

        let sub = format!(r"{key}\other tool");
        let refused = |why: &str| {
            let before = dump();
            let e = put(&a).unwrap_err();
            println!("{why}: {}", e.message());
            assert_eq!(dump(), before, "{why}");
            reg::delete_key(Machine, &key).unwrap();
        };
        foreign("a path");
        reg::set_text(Machine, &sub, FILTER, &a.to_uppercase()).unwrap();
        refused("the same path");
        foreign("a path");
        reg::set_number(Machine, &key, USE, 0).unwrap();
        refused("paths that are switched off");
        foreign("empty");
        reg::set_number(Machine, &key, USE, 7).unwrap();
        refused("an unknown switch");
        foreign("empty");
        reg::set_text(Machine, &key, USE, "1").unwrap();
        refused("a switch of another type");
        foreign("empty");
        reg::set_number(Machine, &key, MADE, 99).unwrap();
        refused("a mark of a newer version");
    }

    /// As `runs`, but whatever starts may fail.
    fn runs_quietly(path: &str) -> bool {
        !Command::new(path).output().unwrap().stdout.is_empty()
    }

    /// Another program writes at every step of ours, by the name of the key.
    #[test]
    #[ignore = "needs admin"]
    fn admin_entries_of_others_survive_a_race() {
        let Some(c) = Clean::start("race") else {
            return;
        };
        let a = c.copy("a");
        let key = key_of(FILE);
        for before in [None, Some("empty"), Some("off")] {
            let begin = || {
                reg::delete_key(Machine, &key).unwrap();
                if let Some(before) = before {
                    foreign(before);
                }
            };
            begin();
            let making = steps(|| put(&a).unwrap());
            let removing = steps(|| enable(&a).unwrap());
            println!("{before:?} make {making:?} remove {removing:?}");
            for what in ["base values", "a path"] {
                for (n, step) in making.iter().enumerate() {
                    begin();
                    let made = meanwhile(n, move || foreign(what), || put(&a));
                    println!("{what} at {step}: {made:?}");
                    assert!(made.is_ok() && !runs_quietly(&a));
                    enable(&a).unwrap();
                    is_there(what, before);
                }
                for n in 0..removing.len() {
                    begin();
                    put(&a).unwrap();
                    meanwhile(n, move || foreign(what), || enable(&a)).unwrap();
                    is_there(what, before);
                }
            }
            // For the same path: ours gives way.
            begin();
            let last = making.len() - 1;
            let (path, to) = (a.clone(), format!(r"{key}\other tool"));
            let same = move || {
                foreign("a path");
                reg::set_text(Machine, &to, FILTER, &path).unwrap();
            };
            assert!(meanwhile(last, same, || put(&a)).is_err());
            assert_eq!(all_disabled(), (vec![], vec![]));
            assert!(dump().contains("other tool") && !dump().contains(MADE));
        }
    }

    /// The entry that `foreign` made is there and works as it did, and nothing of ours is.
    fn is_there(what: &str, before: Option<&str>) {
        let (now, key) = (dump(), key_of(FILE));
        println!("{now}");
        reg::delete_key(Machine, &key).unwrap();
        if let Some(before) = before {
            foreign(before);
        }
        foreign(what);
        // The switch of the first one may be in another place of the list.
        let sorted = |text: &str| {
            let mut lines: Vec<_> = text.lines().map(str::to_string).collect();
            lines.sort();
            lines
        };
        assert_eq!(sorted(&now), sorted(&dump()), "{what} after {before:?}");
    }

    #[test]
    #[ignore = "needs admin"]
    fn admin_ended_at_each_step() {
        let Some(c) = Clean::start("ended") else {
            return;
        };
        let (a, b) = (c.copy("a"), c.copy("b"));
        let key = key_of(FILE);
        for before in [None, Some("base values"), Some("off"), Some("a path")] {
            let begin = || {
                reg::delete_key(Machine, &key).unwrap();
                if let Some(before) = before {
                    foreign(before);
                }
                dump()
            };
            let was = begin();
            let making = steps(|| put(&a).unwrap());
            let removing = steps(|| enable(&a).unwrap());
            for (n, step) in making.iter().chain(&removing).enumerate() {
                assert_eq!(begin(), was);
                if n < making.len() {
                    ended_at(n, || put(&a).unwrap());
                } else {
                    put(&a).unwrap();
                    ended_at(n - making.len(), || enable(&a).unwrap());
                }
                let (whole, halves) = all_disabled();
                println!("{before:?} ended at {n} {step}: whole {whole:?} halves {halves:?}");
                // What was started must be seen, or be over.
                assert!(
                    whole.len() + halves.len() == 1 || dump() == was,
                    "{}",
                    dump()
                );
                // Without our rule the other tool's base values count, whose program is silent.
                assert_eq!(runs_quietly(&a), whole.is_empty() && !a_base(before));
                assert_eq!(runs_quietly(&b), !a_base(before));
                for left in whole.iter().chain(&halves) {
                    enable(left).unwrap();
                }
                assert_eq!(dump(), was, "after {step}");
                // The next one works over the rest too.
                if n < making.len() {
                    ended_at(n, || put(&a).unwrap());
                    put(&a).unwrap();
                    assert!(!runs_quietly(&a));
                    enable(&a).unwrap();
                    assert_eq!(dump(), was, "over {step}");
                }
            }
        }
    }

    fn a_base(before: Option<&str>) -> bool {
        before == Some("base values")
    }

    #[test]
    #[ignore = "needs admin"]
    fn admin_users_cannot_change_a_rule() {
        let Some(c) = Clean::start("users") else {
            return;
        };
        let a = c.copy("a");
        put(&a).unwrap();
        let before = dump();
        assert_eq!(
            run_child_unelevated("block::tests::child", &format!("change|{a}")),
            0
        );
        assert_eq!(dump(), before);
        // Rights that let others in do not count as our rule.
        let own = format!(r"{}\{}", key_of(FILE), place(&a).1);
        reg::delete_key(Machine, &own).unwrap();
        let add = [
            "add",
            &format!(r"HKLM\{own}"),
            "/v",
            DEBUGGER,
            "/d",
            "x.exe",
            "/f",
        ];
        assert!(Command::new("reg")
            .args(add)
            .output()
            .unwrap()
            .status
            .success());
        assert!(!reg::is_protected(&own).unwrap());
        assert_eq!(all_disabled().1.len(), 1);
        put(&a).unwrap();
        assert!(reg::is_protected(&own).unwrap() && !runs(&a));
        assert_eq!(dump(), before);
    }

    // ----- With administrator rights: programs without network -----

    /// Name, path and group of every rule that is not ours.
    fn other_walls() -> Vec<String> {
        let w = Wall::open().unwrap();
        let mut all = Vec::new();
        unsafe {
            let list: IEnumVARIANT = w.rules._NewEnum().unwrap().cast().unwrap();
            loop {
                let (mut next, mut n) = ([VARIANT::default()], 0);
                list.Next(&mut next, &mut n).unwrap();
                if n == 0 {
                    break;
                }
                let r: INetFwRule = IDispatch::try_from(&next[0]).unwrap().cast().unwrap();
                let text = [r.Name(), r.ApplicationName(), r.Grouping()].map(|t| t.unwrap());
                all.push(format!("{text:?} {:?} {:?}", r.Enabled(), r.Direction()));
            }
        }
        all.sort();
        all
    }

    #[test]
    #[ignore = "needs admin"]
    fn admin_firewall_rules_come_and_go() {
        let Some(c) = Clean::start("firewall") else {
            return;
        };
        let _com = Com::new();
        let before = other_walls();
        println!("{} rules of others", before.len());
        let a = c.copy("Программа ü 😀 100%TEMP%");
        let long = format!(r"C:\{}\{FILE}", [&*"d".repeat(100); 4].join(r"\"));
        let share = format!(r"\\localhost\{}", a.replacen(':', "$", 1));
        for path in [
            &a,
            &long,
            &share,
            r"Q:\nowhere\x.exe",
            r"C:\a|b\x.exe",
            r"C:\Program Files (x86)\x.exe",
        ] {
            let t = std::time::Instant::now();
            let made = cut(path, "a|b [x] ü");
            println!("{path}: {made:?} {:?}", t.elapsed());
            if let Err(e) = made {
                println!("  refused: {e}");
                assert_eq!(other_walls(), before);
                continue;
            }
            cut(&path.to_uppercase(), "again").unwrap();
            let now = found().unwrap();
            assert_eq!(now.whole, [(RuleKind::Network, path.to_string())]);
            assert!(now.halves.is_empty());
            assert_eq!(other_walls().len(), before.len() + 2);
            // The service may write a little later.
            setup::tests::until("rule stored", || stored() == Ok(true));
            uncut(&path.to_uppercase()).unwrap();
            uncut(path).unwrap();
            assert_eq!(other_walls(), before);
            setup::tests::until("rule gone", || stored() == Ok(false));
        }
    }

    #[test]
    #[ignore = "needs admin"]
    fn admin_firewall_rules_of_others_stay() {
        let Some(c) = Clean::start("walls") else {
            return;
        };
        let _com = Com::new();
        let (a, w) = (c.copy("a"), Wall::open().unwrap());
        // One in our group, one with the very name of ours but in no group, one for the same file.
        let rule = |name: &str, group: &str, path: &str| unsafe {
            let r: INetFwRule = CoCreateInstance(&NetFwRule, None, CLSCTX_INPROC_SERVER).unwrap();
            r.SetName(&name.into()).unwrap();
            r.SetApplicationName(&path.into()).unwrap();
            if !group.is_empty() {
                r.SetGrouping(&group.into()).unwrap();
            }
            r.SetEnabled(false.into()).unwrap();
            w.rules.Add(&r).unwrap();
        };
        let ours = wall_name("x", &a, true);
        let theirs = [
            (format!("{GROUP} by hand"), GROUP, a.clone()),
            (ours.clone(), "", a.clone()),
            (format!("{GROUP} other"), "", r"C:\other.exe".into()),
        ];
        struct Back(Vec<String>);
        impl Drop for Back {
            fn drop(&mut self) {
                let w = Wall::open().unwrap();
                for name in &self.0 {
                    let _ = unsafe { w.rules.Remove(&name.as_str().into()) };
                }
            }
        }
        let _back = Back(theirs.iter().map(|t| t.0.clone()).collect());
        let add_theirs = || theirs.iter().for_each(|(n, g, p)| rule(n, g, p));
        add_theirs();
        let before = other_walls();
        cut(&a, "x").unwrap();
        // Made between our look and our removal.
        assert_eq!(found().unwrap().whole.len(), 1);
        uncut(&a).unwrap();
        assert_eq!(other_walls(), before);

        for before_step in [0, 1] {
            cut(&a, "x").unwrap();
            let path = a.clone();
            let name = wall_name("x", &a, false);
            let late = move || unsafe {
                let w = Wall::open().unwrap();
                let r: INetFwRule =
                    CoCreateInstance(&NetFwRule, None, CLSCTX_INPROC_SERVER).unwrap();
                r.SetName(&name.as_str().into()).unwrap();
                r.SetApplicationName(&path.as_str().into()).unwrap();
                w.rules.Add(&r).unwrap();
            };
            meanwhile(before_step, late, || uncut(&a)).unwrap();
            let name = wall_name("x", &a, false);
            assert_eq!(other_walls().len(), before.len() + 1);
            unsafe { w.rules.Remove(&name.as_str().into()) }.unwrap();
            assert_eq!(other_walls(), before);
        }

        // Ended in the middle, and changed by someone: a half, which `uncut` takes away.
        let making = steps(|| assert!(cut(&a, "x").is_ok()));
        let removing = steps(|| uncut(&a).unwrap());
        println!("make {making:?} remove {removing:?}");
        let half = |why: &str| {
            let now = found().unwrap();
            println!("{why}: {now:?}");
            assert!(now.whole.is_empty() && now.halves.len() == 1, "{why}");
            uncut(&now.halves[0].1).unwrap();
            assert_eq!(other_walls(), before, "{why}");
        };
        ended_at(0, || drop(cut(&a, "x")));
        half("ended after the first");
        cut(&a, "x").unwrap();
        ended_at(0, || uncut(&a).unwrap());
        half("ended after removing the first");
        for change in ["off", "allow", "one port", "other path", "every program"] {
            cut(&a, "x").unwrap();
            let r = w.of(&a).unwrap().remove(0).rule;
            unsafe {
                match change {
                    "off" => r.SetEnabled(false.into()),
                    "allow" => r.SetAction(
                        windows::Win32::NetworkManagement::WindowsFirewall::NET_FW_ACTION_ALLOW,
                    ),
                    "one port" => r
                        .SetProtocol(6)
                        .and_then(|()| r.SetRemotePorts(&"80".into())),
                    "other path" => r.SetApplicationName(&r"C:\other.exe".into()),
                    _ => r.SetApplicationName(&"".into()),
                }
                .unwrap();
            }
            let now = found().unwrap();
            println!("{change}: {now:?}");
            assert!(now.whole.is_empty() && !now.halves.is_empty());
            for (_, left) in now.halves {
                uncut(&left).unwrap();
            }
            assert_eq!(other_walls(), before, "{change}");
        }
        cut(&a, "x").unwrap();
        assert!(remove_all().iter().all(|r| r.1.is_ok()));
        assert_eq!(other_walls(), before);
    }

    /// The program that `child` is, with a line to it and one back for each thing it tries.
    struct Net(std::process::Child, BufReader<std::process::ChildStdout>);

    impl Net {
        fn start(exe: &str, to: SocketAddr) -> Net {
            let mut c = Command::new(exe);
            c.args(["--exact", "block::tests::child", "--ignored", "--nocapture"]);
            c.env(CHILD_VAR, format!("net|{to}"));
            let mut c = c
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let out = BufReader::new(c.stdout.take().unwrap());
            Net(c, out)
        }

        fn say(&mut self, what: &str) -> String {
            writeln!(self.0.stdin.as_mut().unwrap(), "{what}").unwrap();
            loop {
                let mut line = String::new();
                assert!(self.1.read_line(&mut line).unwrap() > 0);
                if let Some(answer) = line.trim().strip_prefix("net ") {
                    println!("  {answer}");
                    return answer.into();
                }
            }
        }
    }

    impl Drop for Net {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// A copy of this test program, which `Net` starts.
    fn net_exe(c: &Clean) -> String {
        let exe = c.0.join("a net").join("net test.exe");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::copy(std::env::current_exe().unwrap(), &exe).unwrap();
        exe.to_str().unwrap().trim_start_matches(r"\\?\").into()
    }

    // ----- For the user, as administrator. Each changes Windows for a moment and takes it back -----

    /// R2. `TC_STORE_APP` is the full path of the program file of a Store app that is closed.
    #[test]
    #[ignore = "for the user: changes one registry key and takes it back"]
    fn pc_store_app_disable() {
        let Ok(app) = std::env::var("TC_STORE_APP") else {
            return println!("skipped: set TC_STORE_APP to the program file of a Store app");
        };
        let Some(_c) = Clean::start("store") else {
            return;
        };
        let running = || {
            let ask = format!("@(Get-Process | Where-Object Path -eq '{app}').Count");
            let mut c = Command::new("powershell");
            let out = c.args(["-NoProfile", "-Command", &ask]).output().unwrap();
            String::from_utf8_lossy(&out.stdout).trim() != "0"
        };
        assert!(!running(), "close the app first");
        disable(&app).unwrap();
        println!("Start the app now from the Start menu. Looking for 30 s.");
        let started = (0..30).any(|_| {
            std::thread::sleep(Duration::from_secs(1));
            running()
        });
        enable(&app).unwrap();
        assert!(!started, "R2 fails: the app runs although it is disabled");
        println!("R2 holds, if you tried to start the app and it did not open.");
    }

    /// R3. `TC_ROUTER` is the router's address with an open port, like `192.168.1.1:80`.
    #[test]
    #[ignore = "for the user: makes two firewall rules and removes them"]
    fn pc_firewall_open_connection() {
        let Ok(to) = std::env::var("TC_ROUTER") else {
            return println!("skipped: set TC_ROUTER to the router, like 192.168.1.1:80");
        };
        let Some(c) = Clean::start("open") else {
            return;
        };
        let exe = net_exe(&c);
        let mut net = Net::start(&exe, to.parse().unwrap());
        assert!(net.say("hold").contains("true"), "no connection to {to}");
        assert_eq!(cut(&exe, "net"), Ok(Firewall::On));
        let goes_on = net.say("use").contains("answer");
        uncut(&exe).unwrap();
        assert!(!goes_on, "R3 fails: the open connection went on");
    }

    const PROFILES: [i32; 3] = [1, 2, 4];

    /// R3, and that the rule does what it says. The firewall of the whole PC is switched here.
    #[test]
    #[ignore = "needs admin"]
    fn admin_firewall_blocks_and_says_when_not() {
        let Some(c) = Clean::start("net") else { return };
        if !on_github() {
            return;
        }
        let w = Wall::open().unwrap();
        let switch = |on: bool| {
            for p in PROFILES {
                unsafe {
                    w.policy
                        .put_FirewallEnabled(NET_FW_PROFILE_TYPE2(p), on.into())
                }
                .unwrap();
            }
            std::thread::sleep(Duration::from_millis(500));
        };
        let exe = &net_exe(&c);
        let to = "github.com:80"
            .to_socket_addrs()
            .unwrap()
            .find(SocketAddr::is_ipv4)
            .unwrap();
        let mut net = Net::start(exe, to);

        switch(true);
        println!("on, no rule");
        let open = ["tcp4", "udp4", "tcp6", "hold"].map(|s| net.say(s));
        assert!(open[0].contains("Ok") && open[1].contains("Ok") && open[3].contains("true"));
        assert!(!open[2].contains("10013"));
        assert_eq!(cut(exe, "net"), Ok(Firewall::On));
        println!("on, rule");
        let shut = ["tcp4", "udp4", "tcp6", "use"].map(|s| net.say(s));
        assert!(
            shut[0].contains("10013") && !shut[1].contains("Ok") && !shut[3].contains("answer")
        );
        assert!(shut[2].contains("10013"), "IPv6");

        switch(false);
        println!("off, rule");
        assert_eq!(cut(exe, "net"), Ok(Firewall::Off));
        assert!(net.say("tcp4").contains("Ok"));
        uncut(exe).unwrap();
        assert_eq!(cut(exe, "net"), Ok(Firewall::Off));
        assert_eq!(found().unwrap().whole.len(), 1);
        switch(true);
        println!("on again, rule from while it was off");
        assert!(net.say("tcp4").contains("10013"));
        uncut(exe).unwrap();
        println!("removed");
        assert!(net.say("tcp4").contains("Ok"));

        // Managed by a policy.
        const POLICY: &str = r"SOFTWARE\Policies\Microsoft\WindowsFirewall";
        assert!(reg::subkeys(Machine, POLICY).unwrap().is_empty());
        struct Back;
        impl Drop for Back {
            fn drop(&mut self) {
                let _ = reg::delete_key(Machine, POLICY);
            }
        }
        let _back = Back;
        for (name, value) in [("AllowLocalPolicyMerge", 0), ("EnableFirewall", 0)] {
            reg::create(Machine, POLICY, false).unwrap();
            reg::set_number(Machine, POLICY, "PolicyVersion", 0x21a).unwrap();
            for profile in ["DomainProfile", "StandardProfile", "PublicProfile"] {
                let key = format!(r"{POLICY}\{profile}");
                reg::create(Machine, &key, false).unwrap();
                reg::set_number(Machine, &key, name, value).unwrap();
            }
            println!("policy {name} = {value}");
            // Windows takes a policy over when it likes, and a busy one takes its time.
            let begun = std::time::Instant::now();
            let made = loop {
                std::thread::sleep(Duration::from_secs(5));
                let made = cut(exe, "net").unwrap();
                if made == Firewall::Managed || begun.elapsed() > Duration::from_secs(20) {
                    break made;
                }
                uncut(exe).unwrap();
            };
            let connect = net.say("tcp4");
            println!("  {made:?} after {:?}, connect: {connect}", begun.elapsed());
            // "On" is right only where the program is really cut off.
            assert!(made == Firewall::Managed || made == Firewall::On && connect.contains("10013"));
            uncut(exe).unwrap();
            reg::delete_key(Machine, POLICY).unwrap();
            setup::tests::until("the policy is gone", || {
                std::thread::sleep(Duration::from_secs(5));
                let made = cut(exe, "net");
                uncut(exe).unwrap();
                made == Ok(Firewall::On)
            });
        }
    }

    /// Not a test of its own: what the tests above run in another process.
    #[test]
    #[ignore = "helper run by other tests in a child process"]
    fn child() {
        let Ok(job) = std::env::var(CHILD_VAR) else {
            return;
        };
        let (what, rest) = job.split_once('|').unwrap();
        if what == "change" {
            assert!(!is_elevated());
            let key = key_of(FILE);
            let own = format!(r"{key}\{}", place(rest).1);
            assert!(reg::set_text(Machine, &own, DEBUGGER, "x.exe").is_err());
            assert!(reg::set_text(Machine, &key, DEBUGGER, "x.exe").is_err());
            assert!(reg::delete_key(Machine, &own).is_err());
            assert!(reg::rename(Machine, &key, "x.exe").is_err());
            assert!(reg::create(Machine, &format!(r"{own}\x"), false).is_err());
            assert!(put(&rest.replace(FILE, "other.exe")).is_err());
            return;
        }
        let to: SocketAddr = rest.parse().unwrap();
        let wait = Duration::from_secs(3);
        let mut held = None;
        let connect = |to: &SocketAddr| TcpStream::connect_timeout(to, wait);
        // An address on each network card's own network that nobody has.
        let six = |scope| {
            let ip: Ipv6Addr = "fe80::dead:beef:1:2".parse().unwrap();
            SocketAddr::V6(SocketAddrV6::new(ip, 80, 0, scope))
        };
        for line in std::io::stdin().lines() {
            let what = line.unwrap();
            let r = match &*what {
                "tcp4" => format!("{:?}", connect(&to).map(drop)),
                // Fails without a rule too, but in another way.
                "tcp6" => {
                    let all = (1..30).map(|n| connect(&six(n)).map(drop));
                    let all: Vec<_> = all.map(|r| r.unwrap_err().raw_os_error()).collect();
                    format!("{all:?}")
                }
                "udp4" => format!("{:?}", ask_dns()),
                "hold" => {
                    held = connect(&to).ok();
                    held.is_some().to_string()
                }
                "use" => {
                    let h: &mut TcpStream = held.as_mut().unwrap();
                    h.set_read_timeout(Some(wait)).unwrap();
                    let sent = h.write(b"GET / HTTP/1.0\r\n\r\n");
                    match h.read(&mut [0; 64]) {
                        Ok(1..) => "answer".into(),
                        other => format!("{sent:?} {other:?}"),
                    }
                }
                other => panic!("{other}"),
            };
            println!("\nnet {what}: {r}");
        }
    }

    /// Asks a public name server for github.com, and waits for the answer.
    fn ask_dns() -> std::io::Result<usize> {
        let s = UdpSocket::bind("0.0.0.0:0")?;
        s.set_read_timeout(Some(Duration::from_secs(3)))?;
        let ask = b"\x12\x34\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00\x06github\x03com\x00\x00\x01\x00\x01";
        s.send_to(ask, "8.8.8.8:53")?;
        s.recv(&mut [0; 512])
    }
}
