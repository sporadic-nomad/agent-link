//! Reports exactly what this process got. A shell script can't: its shell changes the
//! environment first.
use std::ffi::OsStr;
use std::io::{BufRead, Write};
use std::path::Path;

/// Names the report folder, for a process whose working folder has to be empty.
const REPORT: &str = "AGENT_LINK_TEST_REPORT";

/// In a working folder with a `process-report` folder, or with [`REPORT`] set, writes `env`,
/// `args` and `cwd` there. If it has a folder named after the first argument, they go there
/// instead, so that one test can tell several runs apart. Each entry ends with NUL. `cwd`
/// has the working folder, its permissions (0 on Windows) and the names in it. `ids` comes
/// last: the process, group and session IDs (0 on Windows).
pub(super) fn report() {
    let mut dir = match std::env::var_os(REPORT) {
        Some(dir) => dir.into(),
        None => Path::new("process-report").to_path_buf(),
    };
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
    let cwd = std::env::current_dir().unwrap();
    let mut folder = Vec::new();
    push(&mut folder, cwd.as_os_str(), b"\0");
    push(&mut folder, OsStr::new(&permissions(&cwd)), b"\0");
    for entry in std::fs::read_dir(&cwd).unwrap() {
        push(&mut folder, &entry.unwrap().file_name(), b"\0");
    }
    std::fs::write(dir.join("env"), env).unwrap();
    std::fs::write(dir.join("args"), args).unwrap();
    std::fs::write(dir.join("cwd"), folder).unwrap();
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

/// In octal.
#[cfg(unix)]
fn permissions(path: &Path) -> String {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(path).unwrap().permissions().mode();
    format!("{:o}", mode & 0o7777)
}

#[cfg(not(unix))]
fn permissions(_: &Path) -> String {
    "0".into()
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
