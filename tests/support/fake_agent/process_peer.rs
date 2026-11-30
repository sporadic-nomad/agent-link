//! Reports exactly what this process got. A shell script can't: its shell changes the
//! environment first.
use std::ffi::OsStr;
use std::io::{BufRead, Write};
use std::path::Path;

/// In a working folder with a `process-report` folder, writes `env` and `args` there. Each
/// entry ends with NUL. `ids` comes last: the process, group and session IDs (0 on Windows).
pub(super) fn report() {
    let dir = Path::new("process-report");
    if !dir.is_dir() {
        return;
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
