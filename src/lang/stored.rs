//! What lines in the history look like, for `lang::stored`. They stay English there.

/// The first that fits is taken, so what says more comes first. A value in `{}` is a name, a path or
/// a number and stays as it is; a word of ours that can stand there needs a line of its own. No line
/// may fit the bare name of an app.
pub(super) const LINES: &[&str] = &[
    n!("File: {path}"),
    n!("From: {folder}"),
    n!("To: {folder}"),
    n!("Name: {name}"),
    n!("Command: {command}"),
    n!("Old version: {version}"),
    n!("New version: {version}"),
    n!("Changed, too large to compare"),
];
