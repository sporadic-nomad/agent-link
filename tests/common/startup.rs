//! Real login shells with isolated startup files, and the fake agent's report of what its
//! process got (`tests/support/fake_agent/process_peer.rs`).

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use agent_link::agent::{RpcLaunch, ShellKind};
use agent_link::env::EnvPolicy;

use super::{deadline, fake_agent_path};

/// `PATH` for login shells whose environment is cleared.
pub const SYSTEM_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

pub struct Shell {
    pub name: &'static str,
    pub path: String,
}

impl Shell {
    /// `text` as one word of a startup file.
    pub fn word(&self, text: &str) -> String {
        let kind = match self.name {
            "fish" => ShellKind::Fish,
            _ => ShellKind::Posix,
        };
        kind.quote(text).expect("quotable")
    }

    /// A startup line that exports `name`.
    pub fn export(&self, name: &str, value: &str) -> String {
        let value = self.word(value);
        match self.name {
            "fish" => format!("set -gx {name} {value}\n"),
            _ => format!("export {name}={value}\n"),
        }
    }

    /// A startup line that removes `name`.
    pub fn unset(&self, name: &str) -> String {
        match self.name {
            "fish" => format!("set -e {name}\n"),
            _ => format!("unset {name}\n"),
        }
    }

    /// Startup lines that create `reached`, then wait until `go` exists.
    pub fn pause(&self, reached: &Path, go: &Path) -> String {
        let [reached, go] = [reached, go].map(|path| self.word(path.to_str().unwrap()));
        match self.name {
            "fish" => {
                format!("/usr/bin/touch {reached}\nwhile not test -e {go}; /bin/sleep 0.05; end\n")
            }
            _ => format!("/usr/bin/touch {reached}\nuntil [ -e {go} ]; do /bin/sleep 0.05; done\n"),
        }
    }
}

/// Every installed copy of the named shells. Missing ones are reported as skipped.
pub fn installed(names: &[&'static str]) -> Vec<Shell> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
    dirs.extend(["/bin", "/usr/bin", "/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
    let mut shells: Vec<Shell> = Vec::new();
    let mut seen = Vec::new();
    for &name in names {
        let before = shells.len();
        for dir in &dirs {
            let file = dir.join(name);
            let Ok(real) = file.canonicalize() else {
                continue;
            };
            if dir.is_absolute() && real.is_file() && !seen.contains(&real) {
                seen.push(real);
                let path = file.to_str().expect("a UTF-8 shell path").to_owned();
                shells.push(Shell { name, path });
            }
        }
        if shells.len() == before {
            eprintln!("skipped: {name} is not installed");
        }
    }
    shells
}

/// Every installed Bash, Zsh and Fish.
pub fn login_shells() -> Vec<Shell> {
    let shells = installed(&["bash", "zsh", "fish"]);
    assert!(!shells.is_empty(), "no login shell is installed");
    shells
}

/// Waits until `path` exists.
pub fn wait_for(path: &Path) {
    let deadline = deadline();
    while !path.exists() {
        assert!(
            Instant::now() < deadline,
            "{} never appeared",
            path.display()
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// One process in the list that any user can see.
pub struct Process {
    pub pid: u32,
    pub parent: u32,
    /// Its command line, if [`is_readable`](Self::is_readable).
    pub line: String,
}

impl Process {
    /// Whether `ps` could read the command line. Otherwise, it shows only a name, such as
    /// `(bash)` or `[bash]`. **That says nothing about the process, so list it again.** On
    /// macOS, long arguments and environments often can't be read for a moment, even if the
    /// process is stopped.
    pub fn is_readable(&self) -> bool {
        !self.line.starts_with(['(', '['])
    }
}

/// Every process, from `ps`.
pub fn processes() -> Vec<Process> {
    let output = Command::new("/bin/ps")
        .args(["-A", "-ww", "-o", "pid=,ppid=,command="])
        .output()
        .expect("run ps");
    assert!(output.status.success(), "{output:?}");
    let process = |text: &str| {
        let (pid, rest) = text.trim().split_once(' ')?;
        let (parent, line) = rest.trim_start().split_once(' ')?;
        Some(Process {
            pid: pid.parse().ok()?,
            parent: parent.parse().ok()?,
            line: line.trim().to_owned(),
        })
    };
    let list = String::from_utf8_lossy(&output.stdout);
    list.lines().filter_map(process).collect()
}

pub fn write_exec(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).expect("write stub");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
}

/// A temp dir with an isolated home. It's also the agent's working folder.
pub struct Home {
    root: tempfile::TempDir,
}

impl Home {
    pub fn new() -> Self {
        let root = tempfile::tempdir().expect("temp dir");
        for dir in ["home", "process-report"] {
            std::fs::create_dir(root.path().join(dir)).expect("mkdir");
        }
        Self { root }
    }

    pub fn dir(&self) -> &Path {
        self.root.path()
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    /// Writes the shell's interactive login startup file.
    pub fn startup(&self, shell: &Shell, script: &str) {
        let home = self.path("home");
        let file = match shell.name {
            "bash" => home.join(".bash_profile"),
            "zsh" => home.join(".zshrc"),
            "fish" => {
                let dir = home.join(".config/fish");
                std::fs::create_dir_all(&dir).expect("fish config dir");
                dir.join("config.fish")
            }
            other => panic!("no startup file known for {other}"),
        };
        std::fs::write(file, script).expect("write startup file");
    }

    /// More lines than the 500 that Bash keeps by default.
    pub const HISTORY_LINES: usize = 2000;

    /// A new history file of that length.
    pub fn long_history(&self) -> PathBuf {
        let file = self.path("history");
        let text: String = (0..Self::HISTORY_LINES)
            .map(|i| format!("echo {i}\n"))
            .collect();
        std::fs::write(&file, text).expect("write history");
        file
    }

    /// Startup lines for Bash and Zsh that export `HISTFILE`. They set its size too, but
    /// don't export that, so only this shell keeps the whole file.
    pub fn keep_history(&self, shell: &Shell, history: &Path) -> String {
        let file = shell.export("HISTFILE", history.to_str().expect("UTF-8"));
        format!("HISTSIZE=100000\nHISTFILESIZE=100000\n{file}")
    }

    /// Only this home and a system `PATH`.
    pub fn env(&self) -> EnvPolicy {
        let mut env = EnvPolicy {
            inherit: false,
            ..EnvPolicy::default()
        };
        env.set("HOME", self.path("home")).set("PATH", SYSTEM_PATH);
        env
    }

    /// The fake agent, reporting its process.
    pub fn agent(&self, args: &[&str]) -> RpcLaunch {
        let args: Vec<&str> = ["--process-peer"].iter().chain(args).copied().collect();
        RpcLaunch::new(fake_agent_path().to_str().expect("UTF-8"), &args)
    }

    /// `shell` with more variables, as if they were inherited. A policy can't set some of
    /// them, and a test can't change its own environment safely.
    pub fn inheriting(&self, shell: &Shell, vars: &[(&str, &str)]) -> String {
        self.wrapper(shell, vars, "")
    }

    /// The same, with all error output written to `file`.
    pub fn recording_stderr(&self, shell: &Shell, vars: &[(&str, &str)], file: &Path) -> String {
        let file = ShellKind::Posix.quote(file.to_str().expect("UTF-8"));
        self.wrapper(shell, vars, &format!(" 2> {}", file.unwrap()))
    }

    fn wrapper(&self, shell: &Shell, vars: &[(&str, &str)], redirect: &str) -> String {
        let dir = tempfile::Builder::new()
            .prefix("inheriting-")
            .tempdir_in(self.dir())
            .expect("temp dir")
            .keep();
        let wrapper = dir.join(shell.name);
        let mut body = "exec /usr/bin/env".to_owned();
        for (name, value) in vars {
            let var = ShellKind::Posix.quote(&format!("{name}={value}")).unwrap();
            body.push_str(&format!(" {var}"));
        }
        body.push_str(&format!(
            " {} \"$@\"{redirect}",
            ShellKind::Posix.quote(&shell.path).unwrap()
        ));
        write_exec(&wrapper, &body);
        wrapper.to_str().expect("UTF-8").to_owned()
    }

    pub fn reported(&self) -> bool {
        self.path("process-report/ids").exists()
    }

    /// Waits for the agent's report, and removes it so that the home can be used again.
    pub fn report(&self) -> Report {
        self.report_in(&self.path("process-report"))
    }

    /// Keeps reports whose first argument is `arg` in their own folder, which this returns.
    pub fn separate_reports(&self, arg: &str) -> PathBuf {
        let dir = self.path("process-report").join(arg);
        std::fs::create_dir(&dir).expect("mkdir");
        dir
    }

    /// [`report`](Self::report) from a folder of its own.
    pub fn report_in(&self, dir: &Path) -> Report {
        let [env, args, cwd, ids] = ["env", "args", "cwd", "ids"].map(|name| dir.join(name));
        wait_for(&ids);
        let read = |path: &Path| std::fs::read(path).expect("read report");
        let entries = |bytes: Vec<u8>| -> Vec<Vec<u8>> {
            let mut entries: Vec<_> = bytes.split(|b| *b == 0).map(<[u8]>::to_vec).collect();
            assert_eq!(entries.pop(), Some(Vec::new()), "ends with NUL");
            entries
        };
        let mut vars = BTreeMap::new();
        for entry in entries(read(&env)) {
            let end = entry.iter().position(|b| *b == b'=').expect("a name");
            let name = String::from_utf8_lossy(&entry[..end]).into_owned();
            let old = vars.insert(name.clone(), entry[end + 1..].to_vec());
            assert_eq!(old, None, "{name} is there twice");
        }
        let text = String::from_utf8(read(&ids)).unwrap();
        let mut numbers = text.split(' ').map(|id| id.parse().expect("an ID"));
        let mut next = || numbers.next().expect("three IDs");
        let mut folder = entries(read(&cwd))
            .into_iter()
            .map(|entry| String::from_utf8(entry).unwrap());
        let report = Report {
            vars,
            cwd: folder.next().expect("a folder").into(),
            cwd_permissions: folder.next().expect("its permissions"),
            cwd_entries: folder.collect(),
            args: entries(read(&args))
                .into_iter()
                .map(|arg| String::from_utf8(arg).unwrap())
                .collect(),
            pid: next(),
            group: next(),
            session: next(),
        };
        for path in [ids, env, args, cwd] {
            std::fs::remove_file(path).unwrap();
        }
        report
    }
}

/// What the agent's process got.
#[derive(Debug)]
pub struct Report {
    pub vars: BTreeMap<String, Vec<u8>>,
    /// Includes the program.
    pub args: Vec<String>,
    /// The working folder, with symlinks resolved.
    pub cwd: PathBuf,
    /// In octal.
    pub cwd_permissions: String,
    /// The names in the working folder when the agent started.
    pub cwd_entries: Vec<String>,
    pub pid: u32,
    pub group: u32,
    pub session: u32,
}

impl Report {
    /// The value as text, or `None` if it isn't set.
    pub fn var(&self, name: &str) -> Option<&str> {
        let value = self.vars.get(name)?;
        Some(std::str::from_utf8(value).expect("UTF-8"))
    }
}
