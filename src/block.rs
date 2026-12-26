//! Lasting rules in Windows: programs that may not start or may not use the network. A5.
//!
//! No thread and no state. Called by the control thread and by `--restore`.
//! Stub: no rule can be made, and none is there.

use crate::apps::AppMeta;
use crate::control::{Rule, RuleKind};

const NOT_YET: &str = "This is not available yet";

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
    /// Rules of which only a part is there: we were ended while making or removing them.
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
}

impl Default for Api {
    fn default() -> Api {
        Api {
            disable: Box::new(disable),
            enable: Box::new(enable),
            cut: Box::new(cut),
            uncut: Box::new(uncut),
            found: Box::new(found),
        }
    }
}

/// Keeps the program at this full path from starting.
pub fn disable(_path: &str) -> Result<(), String> {
    Err(NOT_YET.into())
}

pub fn enable(_path: &str) -> Result<(), String> {
    Err(NOT_YET.into())
}

/// Blocks the network of the program at this full path, in and out. `name` is for the rule's
/// name. The rule is made also when it has no effect now: the result says so.
pub fn cut(_path: &str, _name: &str) -> Result<Firewall, String> {
    Err(NOT_YET.into())
}

pub fn uncut(_path: &str) -> Result<(), String> {
    Err(NOT_YET.into())
}

/// Every rule of ours in Windows, found without the database.
pub fn found() -> Result<Found, String> {
    Err(NOT_YET.into())
}

/// Removes every rule of ours and says for each whether it worked. Needs no database.
pub fn remove_all() -> Vec<(String, Result<(), String>)> {
    Vec::new()
}

/// The rules to make for `new`, an app that may be one with a rule at another path. `old` gives
/// the app at a path. Changes nothing.
pub fn moved(_rules: &[Rule], _old: impl Fn(&str) -> Option<AppMeta>, _new: &AppMeta) -> Vec<Rule> {
    Vec::new()
}
