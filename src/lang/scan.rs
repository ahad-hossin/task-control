//! Reads the source for the tests: which texts are marked, and which were forgotten.

use std::path::Path;

use super::holes;

/// A marked text. `tn!` gives two.
pub struct Key {
    /// As in the files: see `super::read`.
    pub key: String,
    pub text: String,
    /// The names that have a value. `None`: the macro takes none.
    pub names: Option<Vec<String>>,
    pub line: usize,
    /// Characters that fit where it is shown, from a comment `lang: max 63`.
    pub max: Option<usize>,
}

pub struct Source {
    /// From the folder of the project on, with `/`.
    pub path: String,
    pub keys: Vec<Key>,
    /// What looks like a text for the user and is not marked, with its line.
    pub loose: Vec<(usize, String)>,
}

/// All of `src` but the tests, this module, and `src/ai`, which speaks English.
pub fn sources() -> Vec<Source> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    let mut dirs = vec![root.join("src")];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            match path.is_dir() {
                true => dirs.push(path),
                false => files.push(path),
            }
        }
    }
    let name = |p: &Path| {
        let p = p.strip_prefix(root).unwrap().to_str().unwrap();
        p.replace('\\', "/")
    };
    let mut out: Vec<_> = files.iter().map(|p| (name(p), p)).collect();
    out.sort();
    let test = |p: &str| {
        // All but the first are tests of the window with names of their own.
        let named = [
            "/tests.rs",
            "/window/light.rs",
            "/window/pressure.rs",
            "/window/layers.rs",
        ];
        let folders = ["/tests/", "/gallery", "/window/layers/"];
        named.iter().any(|n| p.ends_with(n)) || folders.iter().any(|f| p.contains(f))
    };
    out.retain(|(p, _)| {
        let skipped = ["src/ai/", "src/lang.rs", "src/lang/scan.rs"];
        p.ends_with(".rs") && !test(p) && !skipped.iter().any(|s| p.starts_with(s))
    });
    out.iter()
        .map(|(name, path)| read(name, &std::fs::read_to_string(path).unwrap()))
        .collect()
}

#[derive(Clone, PartialEq, Debug)]
enum Token {
    Word(String),
    Sign(char),
    Text(String),
}

/// What a comment `// lang: ..` says about the lines from the first to the last.
struct Note {
    lines: (usize, usize),
    /// `None`: these are no texts for the user.
    max: Option<usize>,
}

/// An open bracket and what stands before it: `t!`, `.expect`, `Err`, or nothing.
struct Call {
    name: String,
    /// Commas so far.
    arg: usize,
    texts: Vec<(usize, String)>,
    names: Vec<String>,
}

pub fn read(path: &str, source: &str) -> Source {
    let (tokens, notes) = tokens(source);
    let tokens = without_tests(tokens);
    let mut out = Source {
        path: path.into(),
        keys: Vec::new(),
        loose: Vec::new(),
    };
    let sign = |i: usize, c| matches!(tokens.get(i), Some((_, Token::Sign(s))) if *s == c);
    let mut calls: Vec<Call> = Vec::new();
    for (i, (line, token)) in tokens.iter().enumerate() {
        let note = |n: &&Note| (n.lines.0..=n.lines.1).contains(line);
        let note = notes.iter().find(note);
        match token {
            Token::Sign('(' | '[' | '{') => calls.push(Call {
                name: before(&tokens, i),
                arg: 0,
                texts: Vec::new(),
                names: Vec::new(),
            }),
            Token::Sign(')' | ']' | '}') => {
                let Some(call) = calls.pop() else { continue };
                let max = note.and_then(|n| n.max);
                out.keys.extend(keys(call, *line, max, path));
            }
            Token::Sign(',') => {
                if let Some(call) = calls.last_mut() {
                    call.arg += 1;
                }
            }
            Token::Word(word) => {
                let Some(call) = calls.last_mut() else {
                    continue;
                };
                let first = i > 0 && (sign(i - 1, ',') || sign(i - 1, '('));
                let named = sign(i + 1, '=') && !sign(i + 2, '=');
                let number = call.name == "tn!" && call.arg == 0;
                if first && (named || number) {
                    call.names.push(word.clone());
                }
            }
            Token::Text(text) => {
                // `n!` in a call or a table is a frame of its own, so the last one decides.
                let ours = calls.last().is_some_and(|c| match c.name.as_str() {
                    "t!" => c.arg < 2,
                    "n!" | "tf!" => c.arg == 0,
                    "tn!" => c.arg == 1 || c.arg == 2,
                    _ => false,
                });
                if ours {
                    let call = calls.last_mut().unwrap();
                    call.texts.push((*line, text.clone()));
                } else if note.is_none_or(|n| n.max.is_some())
                    && !calls.iter().any(|c| for_nobody(&c.name))
                    && is_text(text)
                {
                    out.loose.push((*line, text.clone()));
                }
            }
            Token::Sign(_) => {}
        }
    }
    out
}

/// The marked texts of a call that has ended.
fn keys(call: Call, end: usize, max: Option<usize>, path: &str) -> Vec<Key> {
    let names = matches!(call.name.as_str(), "tf!" | "tn!").then_some(call.names);
    let mut texts = call.texts;
    let mut meaning = None;
    match call.name.as_str() {
        "t!" if texts.len() == 2 => meaning = texts.pop(),
        "t!" | "tf!" | "n!" => assert_eq!(texts.len(), 1, "{path}:{end}: not one text"),
        "tn!" => assert_eq!(texts.len(), 2, "{path}:{end}: not two texts"),
        _ => return Vec::new(),
    }
    let key = |(line, text): (usize, String)| Key {
        key: match &meaning {
            Some((_, meaning)) => format!("({meaning}): {text}"),
            None => text.clone(),
        },
        text,
        names: names.clone(),
        line,
        max,
    };
    texts.into_iter().map(key).collect()
}

/// What stands before the bracket at `i`.
fn before(tokens: &[(usize, Token)], i: usize) -> String {
    let at = |back: usize| i.checked_sub(back).map(|i| &tokens[i].1);
    match (at(3), at(2), at(1)) {
        (_, Some(Token::Word(w)), Some(Token::Sign('!'))) => format!("{w}!"),
        (_, _, Some(Token::Sign('#'))) | (_, Some(Token::Sign('#')), Some(Token::Sign('!'))) => {
            "#".into()
        }
        (_, Some(Token::Sign('.')), Some(Token::Word(w))) => format!(".{w}"),
        (_, _, Some(Token::Word(w))) => w.clone(),
        _ => String::new(),
    }
}

/// Attributes, names for Windows, and what only a developer reads.
fn for_nobody(call: &str) -> bool {
    const CALLS: [&str; 18] = [
        "#",
        "h!",
        "s!",
        "panic!",
        "assert!",
        "assert_eq!",
        "assert_ne!",
        "debug_assert!",
        "debug_assert_eq!",
        "unreachable!",
        "println!",
        "print!",
        "eprintln!",
        "env!",
        "include_str!",
        "include_bytes!",
        ".expect",
        // Of a thread.
        ".name",
    ];
    CALLS.contains(&call)
}

/// Whether it reads like something for the user. A single word in small letters does not: it may be
/// the name of an icon or a setting, and nobody can tell from here.
pub fn is_text(s: &str) -> bool {
    if s == "Task Control" {
        return false;
    }
    let (holes, end) = holes(s);
    let fixed = holes.iter().map(|h| h.0).chain([end]);
    let fixed = fixed.collect::<Vec<_>>().join(" ");
    let long = |w: &str| w.chars().count() >= 2;
    if !fixed.split(|c: char| !c.is_alphabetic()).any(long) {
        return false;
    }
    if !s.trim_end().contains(' ') && !s.starts_with(' ') {
        // `Settings` and `Exit…`, but not `CPU`, `FriendlyName` or `a.exe`.
        let mut letters = fixed
            .trim()
            .trim_end_matches(['.', ',', ':', '…', '?', '!'])
            .chars();
        return letters.next().is_some_and(char::is_uppercase)
            && letters.all(|c| c.is_lowercase() || c == '-');
    }
    const SQL: [&str; 14] = [
        "SELECT ",
        "INSERT ",
        "UPDATE ",
        "DELETE ",
        "CREATE ",
        "PRAGMA ",
        "ALTER ",
        "DROP ",
        "ORDER BY ",
        " FROM ",
        " AND ",
        " WHERE ",
        " SET ",
        "VALUES",
    ];
    if SQL.iter().any(|word| s.contains(word)) {
        return false;
    }
    // `SYSTEM\CurrentControlSet\Control\Session Manager` is a place, not a sentence.
    !s.contains('\\') || s.split(' ').filter(|w| !w.contains('\\')).count() > 1
}

/// Leaves out what follows `#[cfg(test)]`: an item, a statement, or an arm.
fn without_tests(tokens: Vec<(usize, Token)>) -> Vec<(usize, Token)> {
    let word = |s: &str| Token::Word(s.into());
    let mark = [
        Token::Sign('#'),
        Token::Sign('['),
        word("cfg"),
        Token::Sign('('),
        word("test"),
        Token::Sign(')'),
        Token::Sign(']'),
    ];
    let mut out = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let here = tokens[i..].iter().map(|t| &t.1).take(mark.len());
        if !here.eq(mark.iter()) {
            out.push(tokens[i].clone());
            i += 1;
            continue;
        }
        i += mark.len();
        let mut depth = 0;
        while let Some((_, token)) = tokens.get(i) {
            match token {
                // The end of what is around it.
                Token::Sign('}' | ')' | ']') if depth == 0 => break,
                Token::Sign('{' | '(' | '[') => depth += 1,
                Token::Sign('}' | ')' | ']') => depth -= 1,
                _ => {}
            }
            i += 1;
            let end = matches!(token, Token::Sign('}' | ';' | ','));
            if depth == 0 && end {
                break;
            }
        }
    }
    out
}

fn tokens(source: &str) -> (Vec<(usize, Token)>, Vec<Note>) {
    let source = source.replace("\r\n", "\n");
    let blank: Vec<usize> = (1..)
        .zip(source.lines())
        .filter(|l| l.1.trim().is_empty())
        .map(|l| l.0)
        .collect();
    let s: Vec<char> = source.chars().collect();
    let at = |i: usize| s.get(i).copied().unwrap_or('\0');
    let (mut out, mut notes) = (Vec::<(usize, Token)>::new(), Vec::new());
    let (mut i, mut line) = (0, 1);
    while i < s.len() {
        let (start, first) = (i, line);
        let c = s[i];
        if c == '/' && at(i + 1) == '/' {
            i = (i..s.len()).find(|&e| s[e] == '\n').unwrap_or(s.len());
            let comment: String = s[start + 2..i].iter().collect();
            if let Some(what) = comment.trim().strip_prefix("lang: ") {
                let behind = out.last().is_some_and(|t| t.0 == line);
                let end = blank.iter().find(|b| **b > line).copied();
                notes.push(Note {
                    lines: (
                        line,
                        if behind {
                            line
                        } else {
                            end.unwrap_or(usize::MAX)
                        },
                    ),
                    max: match what.strip_prefix("max ") {
                        Some(n) => Some(n.parse().expect("a number after `lang: max`")),
                        None if what == "no" => None,
                        None => panic!("`lang: {what}` in line {line}"),
                    },
                });
            }
        } else if c == '/' && at(i + 1) == '*' {
            panic!("line {line}: a block comment, which this test does not read");
        } else if c == '"' {
            let (text, end) = quoted(&s, i + 1);
            out.push((first, Token::Text(text)));
            i = end;
        } else if c == '\'' {
            // A character, or else the name of a lifetime.
            let end = match at(i + 1) == '\\' {
                true => (i + 3..).find(|&e| at(e) == '\'').unwrap(),
                false => i + 2,
            };
            i = if at(end) == '\'' { end + 1 } else { i + 1 };
        } else if c.is_alphanumeric() || c == '_' {
            while at(i).is_alphanumeric() || at(i) == '_' {
                i += 1;
            }
            let word: String = s[start..i].iter().collect();
            let hashes = (i..).take_while(|&e| at(e) == '#').count();
            if matches!(word.as_str(), "r" | "br") && at(i + hashes) == '"' {
                let from = i + hashes + 1;
                let ends = |e: &usize| at(*e) == '"' && (1..=hashes).all(|h| at(e + h) == '#');
                let end = (from..).find(ends).unwrap();
                if word == "r" {
                    out.push((first, Token::Text(s[from..end].iter().collect())));
                }
                i = end + 1 + hashes;
            } else if matches!(word.as_str(), "b" | "c") && at(i) == '"' {
                i = quoted(&s, i + 1).1; // bytes are no text
            } else {
                out.push((first, Token::Word(word)));
            }
        } else {
            if !c.is_whitespace() {
                out.push((first, Token::Sign(c)));
            }
            i += 1;
        }
        line += s[start..i].iter().filter(|c| **c == '\n').count();
    }
    (out, notes)
}

/// The text of a literal from `i` on, and where it is over.
fn quoted(s: &[char], mut i: usize) -> (String, usize) {
    let mut out = String::new();
    while s[i] != '"' {
        if s[i] != '\\' {
            out.push(s[i]);
            i += 1;
            continue;
        }
        i += 2;
        match s[i - 1] {
            'n' => out.push('\n'),
            't' => out.push('\t'),
            'r' => out.push('\r'),
            '0' => out.push('\0'),
            '\n' => {
                while s[i].is_whitespace() {
                    i += 1;
                }
            }
            'x' => {
                let code: String = s[i..i + 2].iter().collect();
                out.push(u8::from_str_radix(&code, 16).unwrap().into());
                i += 2;
            }
            'u' => {
                let end = (i..).find(|&e| s[e] == '}').unwrap();
                let code: String = s[i + 1..end].iter().filter(|c| **c != '_').collect();
                out.push(char::from_u32(u32::from_str_radix(&code, 16).unwrap()).unwrap());
                i = end + 1;
            }
            c => out.push(c),
        }
    }
    (out, i + 1)
}
