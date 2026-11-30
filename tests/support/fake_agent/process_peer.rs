//! Reports exactly what this process got. A shell script can't: its shell changes the
//! environment first.
use std::ffi::OsStr;
use std::io::{BufRead, Write};
use std::path::Path;

/// In a working folder with a `process-report` folder, writes `env` and `args` there. If it
/// has a folder named after the first argument, they go there instead, so that one test can
/// tell several runs apart. Each entry ends with NUL. `ids` comes last: the process, group
/// and session IDs (0 on Windows).
pub(super) fn report() {
    let mut dir = Path::new("process-report").to_path_buf();
    if !dir.is_dir() {
        return;
    }
    let own = std::env::args().nth(1).map(|arg| dir.join(arg));
    if let Some(own) = own.filter(|own| own.is_dir()) {
        dir = own;
    }
    let mut env = Vec::new();
    for (name, value) in std::env::vars_os() {
        push(&mut env, &name, b"=");
        push(&mut env, &value, b"\0");
    }
    let mut args = Vec::new();
    for arg in std::env::args_os() {
        push(&mut args, &arg, b"\0");
    }
    std::fs::write(dir.join("env"), env).unwrap();
    std::fs::write(dir.join("args"), args).unwrap();
    let part = dir.join("ids.part");
    let (group, session) = group_and_session();
    let ids = format!("{} {group} {session}", std::process::id());
    std::fs::write(&part, ids).unwrap();
    std::fs::rename(part, dir.join("ids")).unwrap();
}

fn push(out: &mut Vec<u8>, text: &OsStr, end: &[u8]) {
    out.extend_from_slice(text.as_encoded_bytes());
    out.extend_from_slice(end);
}

#[cfg(unix)]
fn group_and_session() -> (i32, i32) {
    // SAFETY: both only read this process's own IDs.
    unsafe { (libc::getpgrp(), libc::getsid(0)) }
}

#[cfg(not(unix))]
fn group_and_session() -> (i32, i32) {
    (0, 0)
}

/// `--process-peer [args…]`: prints `ready`, then repeats each line until stdin closes.
pub(super) fn run() {
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "ready").unwrap();
    for line in std::io::stdin().lock().lines() {
        writeln!(stdout, "{}", line.unwrap()).unwrap();
    }
}

/// Answers `--version`, and `login status` as a signed-in Codex does. Returns whether it
/// did.
pub(super) fn answer_check() -> bool {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["--version"] => println!("fake-agent 1.2.3"),
        ["login", "status"] => eprintln!("Logged in using ChatGPT"),
        _ => return false,
    }
    true
}
