//! The real program as an AI client starts it: `--mcp` with pipes for stdin and stdout.

use std::io::Write;
use std::process::{Command, Stdio};

/// Sends the lines, closes stdin and returns the lines that came back.
fn talk(lines: &[&str]) -> Vec<String> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_taskcontrol"))
        .arg("--mcp")
        .env("TASKCONTROL_KEY", "0".repeat(32))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    for line in lines {
        writeln!(input, "{line}").unwrap();
    }
    drop(input);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{:?}", out.status);
    assert!(
        out.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    text.lines().map(str::to_string).collect()
}

const HELLO: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}"#;
const READY: &str = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
const LIST: &str = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#;
const CALL: &str =
    r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"overview","arguments":{}}}"#;

#[test]
fn starts_and_lists_its_tools() {
    let answers = talk(&[HELLO, READY, LIST]);
    assert_eq!(answers.len(), 2, "{answers:?}");
    assert!(answers[0].contains(r#""protocolVersion":"2025-11-25""#));
    assert!(answers[1].contains(r#""name":"overview""#));
}

/// The test build of the pipe's name is not used by the real program, so this must not run while
/// Task Control with AI access is on.
#[test]
#[ignore = "needs pipe::ask (T3) and Task Control not running"]
fn a_call_without_task_control_says_so() {
    let answers = talk(&[HELLO, READY, CALL]);
    assert_eq!(answers.len(), 2, "{answers:?}");
    assert!(answers[1].contains("not running"), "{}", answers[1]);
}
