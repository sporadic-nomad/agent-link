//! Finds an agent's program and the `PATH` its process should get (feature `agent`), so
//! that a check and a launch can use the same ones. [`find_program`] only looks them up.
//! To use the result for an RPC launch, pass it on as a
//! [`FinalEnv`](crate::final_env::FinalEnv). To check it, pass it to
//! `probe::probe_profile_detailed` (feature `probe`). The other probes don't use it.
//!
//! **Unix:** startup files can change `PATH`, so the lookup runs the same login shell as an
//! RPC launch, with the same environment and working folder. The shell then uses `exec` to
//! run one fixed `/bin/sh` script, which works out `PATH`, searches it, and prints both
//! between random markers. All other output is ignored and never returned.
//!
//! - A `PATH` that the caller set ([`EnvPolicy::configured_path`]) replaces the one from
//!   startup files. An inherited one doesn't. `path_prepend` then goes in front.
//! - If the caller set none, the login shell must export one. Otherwise the lookup fails,
//!   because `/bin/sh` would make one up, and that can include the working folder. When
//!   `/bin/sh` automatically exports the default, verification uses Linux procfs and
//!   `grep` in a system directory. If verification fails, the lookup reports `NoPath`.
//! - Only executable files are found. Aliases, shell functions, and empty or relative `PATH`
//!   entries are never used, but those entries stay in the returned `PATH`. `~` isn't
//!   expanded, although Bash can do that when it looks for a program. If nothing else was
//!   found and a `~` entry has the program, the error is [`ProgramError::TildeInPath`].
//! - `SHELLOPTS` is never passed to `/bin/sh`, because Bash could cut the user's history
//!   file down as it starts. The login shell only gets one that the caller sets. A launch
//!   with a [`FinalEnv`](crate::final_env::FinalEnv) works the same way, but refuses to set
//!   it.
//! - The script first removes inherited functions that could replace its commands. Rust
//!   then searches the returned `PATH` again, and the lookup fails unless both find the
//!   same thing, and that `PATH` includes what the caller asked for. **The second search
//!   uses the returned `PATH`, so it can't tell if the login shell's own `PATH` is wrong.**
//!
//! **Windows:** there is no login shell. Programs are found by `PATHEXT`, as in
//! [`resolve`](crate::resolve), on [`EnvPolicy::effective_path`]. The `PATHEXT` is the one
//! the policy gives the child ([`EnvPolicy::child_var`]), not this process's, and Windows'
//! default if the child gets none. Relative entries are skipped here too.
//!
//! **This finds a file, not a version.** A version manager's shim, such as one from asdf or
//! mise, is returned as it is, and can still choose a version each time it runs, for
//! example from the working folder. Check the CLI's own version too. The file can also
//! change after the lookup.
//!
//! ```no_run
//! use agent_link::agent::ProfileRegistry;
//! use agent_link::env::EnvPolicy;
//! use agent_link::program::{ProgramError, ProgramOptions, find_program};
//!
//! let profile = ProfileRegistry::builtin().get("claude").expect("a built-in profile");
//! let mut options = ProgramOptions::default();
//! options.cwd = Some("/path/to/project".into());
//! // Blocks for up to the timeout: call it on a worker thread, never on a UI thread.
//! match find_program(profile.launchers(), &EnvPolicy::default(), &options) {
//!     Ok(found) => println!("{}", found.program.display()),
//!     Err(ProgramError::NotFound) => println!("not installed"),
//!     Err(error) => println!("could not check: {error}"), // not the same as missing
//! }
//! ```

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::agent::Timing;
use crate::agent::launch::check_launcher;
use crate::env::EnvPolicy;
use crate::resolve::{find_candidate, is_executable_file};

/// How to look up a program. Start from `ProgramOptions::default()`.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ProgramOptions {
    /// How long the login shell can take, up to one day. The default is 8 seconds. Not
    /// used on Windows.
    pub timeout: Duration,
    /// The Unix login shell. `None` uses `shell::login_shell()`. Use
    /// the launch's own shell. Ignored on Windows.
    pub shell: Option<String>,
    /// The shell's working folder, which startup files can use to choose a `PATH`. `None`
    /// uses the host's. Use the launch's own folder.
    pub cwd: Option<PathBuf>,
}

impl Default for ProgramOptions {
    fn default() -> Self {
        Self {
            timeout: Timing::default().probe_timeout,
            shell: None,
            cwd: None,
        }
    }
}

/// A program, and the `PATH` it was found on.
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ResolvedProgram {
    /// The absolute path, as found. Symlinks and shims aren't followed.
    pub program: PathBuf,
    /// The exact `PATH` for the program's process. It already includes
    /// [`EnvPolicy::path_prepend`], and can hold empty or relative entries, which the
    /// lookup skipped. An absolute program gets it too, for the programs it starts. On
    /// Unix, unlike [`EnvPolicy::effective_path`], an empty last prefix is left out.
    pub path: OsString,
}

/// Hides `path`: it's an environment value, and a result can reach a log.
impl std::fmt::Debug for ResolvedProgram {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedProgram")
            .field("program", &self.program)
            .field("path", &"[redacted]")
            .finish()
    }
}

/// Why a lookup returned no program. Only [`NotFound`](Self::NotFound) means that it's
/// missing. Errors never include shell output or environment values.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ProgramError {
    /// The lookup worked, but none of the programs exists as an executable file.
    #[error("the program was not found")]
    NotFound,
    /// A program, the shell or the working folder is invalid. Nothing was started.
    #[error("invalid input: {0}")]
    InvalidInput(String),
    /// The login shell couldn't be started, or its output couldn't be read.
    #[error("could not run the login shell: {0}")]
    Io(std::io::ErrorKind),
    /// The login shell, or the lookup it ran, didn't finish in time. Its process group was
    /// killed.
    #[error("the login shell did not finish in time")]
    TimedOut,
    /// The login shell, or the lookup it ran, failed.
    #[error("the login shell failed")]
    ShellFailed {
        /// The exit code, or `None` if it was ended by a signal.
        code: Option<i32>,
    },
    /// More than 64 KiB of output or error output. The result holds `PATH` twice, so a
    /// `PATH` of about 32 KiB or more also causes this.
    #[error("the login shell printed more than 64 KiB")]
    OutputTooLarge,
    /// None of the programs was found in the folders that were searched, but one is in a
    /// `PATH` entry that starts with `~`. Those entries aren't expanded or searched,
    /// although Bash can run programs from them. `$HOME` works in every shell.
    #[error("the program is only in a PATH entry that starts with ~, which isn't expanded")]
    TildeInPath,
    /// The caller set no `PATH`, and the lookup couldn't confirm that the login shell
    /// exported one.
    #[error("the login shell does not export a PATH")]
    NoPath,
    /// The login shell finished without running the lookup.
    #[error("the login shell did not return a result")]
    NoResult,
    /// The result is damaged, or doesn't match the caller's `PATH` settings or a second
    /// search.
    #[error("the login shell returned a result that could not be confirmed")]
    InvalidResult,
}

/// Finds the first of `programs`, and the final `PATH` for its process. The order of
/// `programs` beats the order of `PATH`. Each one is an executable name or an absolute
/// path, without arguments. Pass [`AgentProfile::launchers`], or only the operator's own
/// program if there is one.
///
/// `env` must be the launch's complete policy, after
/// [`RpcLaunch::merge_env_into`](crate::agent::RpcLaunch::merge_env_into) or
/// [`LaunchPlan::merge_env_into`](crate::agent::LaunchPlan::merge_env_into). Startup files
/// run each time, so their side effects happen again.
///
/// This blocks for up to the timeout, plus up to two seconds to clean up. Starting the
/// shell and the second search can't be interrupted, so it can take longer if either is
/// slow. After the shell exits, its process group is killed, whatever the result. **A
/// process that moved to another group or session isn't**, such as a background job after
/// `set -m` in Bash. Neither kind blocks the result. If one keeps the shell's output open,
/// the lookup waits up to 0.2 seconds, in case it's passing on the output, as `tee` does.
/// Then it kills the group and waits up to another half a second, but never past the
/// timeout. Then it closes the output. If a process outside the group writes to it after
/// that, it gets `SIGPIPE`, or an error if it ignores that signal.
///
/// See the [module docs](self) for how it works and its limits.
///
/// # Errors
///
/// [`ProgramError::NotFound`] if none of them exists, and another [`ProgramError`] if the
/// lookup couldn't tell.
///
/// [`AgentProfile::launchers`]: crate::agent::AgentProfile::launchers
pub fn find_program(
    programs: &[&str],
    env: &EnvPolicy,
    options: &ProgramOptions,
) -> Result<ResolvedProgram, ProgramError> {
    if programs.is_empty() {
        return Err(ProgramError::InvalidInput("no program was given".into()));
    }
    for program in programs {
        check_launcher(program).map_err(invalid_input)?;
    }
    if options.cwd.as_ref().is_some_and(|cwd| !cwd.is_dir()) {
        let message = "the working folder is not a directory";
        return Err(ProgramError::InvalidInput(message.into()));
    }
    #[cfg(unix)]
    return unix::find(programs, env, options);
    #[cfg(not(unix))]
    return find_for_child(programs, env).ok_or(ProgramError::NotFound);
}

/// The Windows search, on the `PATH` and with the `PATHEXT` that the child gets.
#[cfg(any(not(unix), test))]
fn find_for_child(programs: &[&str], env: &EnvPolicy) -> Option<ResolvedProgram> {
    let path = env.effective_path();
    let pathext = child_pathext(env);
    let names = |bin: &str| crate::resolve::candidate_names_for(bin, pathext.as_deref());
    let program = first_match(programs, &path, names)?;
    Some(ResolvedProgram { program, path })
}

/// The `PATHEXT` that a child started with `env` gets, not this process's. `None`, or a
/// value that isn't Unicode, means Windows' default list.
#[cfg(any(not(unix), test))]
pub(crate) fn child_pathext(env: &EnvPolicy) -> Option<String> {
    let value = env.child_var(OsStr::new("PATHEXT"))?;
    value.into_string().ok()
}

fn invalid_input(error: crate::Error) -> ProgramError {
    ProgramError::InvalidInput(match error {
        crate::Error::InvalidInput(message) => message,
        other => other.to_string(),
    })
}

/// The first of `programs` that can be run. `names` gives the file names to try for each.
fn first_match(
    programs: &[&str],
    path: &OsStr,
    names: impl Fn(&str) -> Vec<String>,
) -> Option<PathBuf> {
    let dirs: Vec<PathBuf> = std::env::split_paths(path)
        .filter(|dir| dir.is_absolute())
        .collect();
    programs
        .iter()
        .find_map(|program| find_candidate(&dirs, program, &names(program), can_execute))
}

/// Like the script's `test -f` and `test -x`. The mode alone isn't enough: it can let only
/// other users run the file.
#[cfg(unix)]
fn can_execute(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `c_path` is a NUL-terminated string that outlives the call.
    is_executable_file(path) && unsafe { libc::access(c_path.as_ptr(), libc::X_OK) } == 0
}

#[cfg(not(unix))]
fn can_execute(path: &Path) -> bool {
    is_executable_file(path)
}

#[cfg(unix)]
mod unix {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::process::{Command, Stdio};

    use super::*;
    use crate::agent::launch::{
        check_script_text, login_shell_script, random_word, remove_shell_options,
    };
    use crate::env::prepend_path;
    use crate::proc::capture::{Captured, capture_until_exit};
    use crate::resolve::candidate_names;

    /// How much of each output stream is kept. Anything longer fails the lookup.
    pub(super) const OUTPUT_LIMIT: usize = 64 * 1024;

    /// The configured `PATH`, if there is one.
    ///
    /// Its name can't end in `PATH`, or Fish would treat it as a list and could change it.
    pub(super) const PATH_VAR: &str = "AGENT_LINK_LOOKUP_BASE";
    /// The joined prefixes, if there are any.
    pub(super) const PREFIX_VAR: &str = "AGENT_LINK_LOOKUP_PREFIX";
    /// The start of each program's variable, before `_` and its number.
    pub(super) const PROGRAM_VAR: &str = "AGENT_LINK_LOOKUP_PROGRAM";

    #[cfg(target_os = "linux")]
    macro_rules! confirm_exported_path {
        () => {
            concat!(
                r#"case $(unset PATH; PATH=$marker$marker; export -p) in *"$marker$marker"*) "#,
                r#"for grep in /usr/bin/grep /bin/grep; do if test -x "$grep"; then "#,
                r#"if "$grep" -zq '^PATH=' "/proc/$$/environ" >/dev/null 2>&1; then exported=x; fi; "#,
                r#"break; fi; done;; *) exported=x;; esac; "#,
            )
        };
    }

    #[cfg(not(target_os = "linux"))]
    macro_rules! confirm_exported_path {
        () => {
            "exported=x; "
        };
    }

    /// Arguments: the marker, then the name of each program's variable. `PATH` values stay
    /// out of them, because other processes can see arguments.
    ///
    /// - **The programs come in variables, and are read after `LC_ALL=C`.** The login shell
    ///   runs the line, and in some locales Bash and ksh would run part of a program's name
    ///   as code. See [`login_shell_script`].
    /// - It's one line, because quoting refuses control characters. `test` and `printf` must
    ///   be built in, as they are in every tested shell, or `PATH` could be in arguments.
    /// - `set` and `unset` are special builtins, so no function can replace them in
    ///   `/bin/sh`. `set +x` comes first, so that an inherited `xtrace` shows nothing else.
    /// - `unset -f` removes inherited functions for the two ordinary commands it uses.
    ///   **This is needed:** a replaced `printf` could change both copies of the result, and
    ///   Rust can't always tell. Bash 3.2, which is `/bin/sh` on macOS, can't remove `[`,
    ///   so this uses `test`.
    /// - It splits `PATH` itself, without `IFS` or file name patterns. `LC_ALL=C` makes
    ///   that work on bytes: in some locales, half a character would hide the next `:`.
    /// - It never uses `command -v`, which also finds functions, aliases and programs in
    ///   relative entries.
    /// - If `PATH` isn't in its environment, `/bin/sh` makes one up, which can include the
    ///   working folder. Only `export -p` shows the difference. Giving `PATH` a random value
    ///   first means that no other variable can look like it. This happens in a subshell.
    ///   `set +a` comes earlier, because an inherited `allexport` would export that value.
    ///   Some BusyBox builds export their default and mark any assignment to `PATH`
    ///   for export, even after `unset`. Detect that behavior with a second subshell.
    ///   In that case, an absolute `grep` checks the shell's original Linux environment
    ///   for the name, including an exported empty value. No value is printed or passed
    ///   in argv. Without that check the lookup reports a missing `PATH`.
    /// - NUL separates the fields, because it can't be in any of them. Each field is
    ///   printed twice, so that text from another process can't get into one unnoticed.
    pub(super) const SCRIPT: &str = concat!(
        "set +x; set +a; LC_ALL=C; unset -f test printf; ",
        "marker=$1; shift; ",
        r#"for ref do eval "set -- \"\$@\" \"\${$ref-}\""; unset "$ref"; shift; done; "#,
        "final=${PATH-}; ",
        "case ${AGENT_LINK_LOOKUP_BASE+x} in x) final=$AGENT_LINK_LOOKUP_BASE;; ",
        r#"*) exported=; case $(PATH=$marker$marker; export -p) in *"$marker$marker"*) "#,
        confirm_exported_path!(),
        ";; esac; ",
        r#"case $exported in "") printf "\000%s\000no PATH\000%s\000" "$marker" "$marker"; exit 0;; esac;; esac; "#,
        "case ${AGENT_LINK_LOOKUP_PREFIX+x} in ",
        "x) final=$AGENT_LINK_LOOKUP_PREFIX${final:+:$final};; esac; ",
        "unset AGENT_LINK_LOOKUP_BASE AGENT_LINK_LOOKUP_PREFIX; found=; ",
        "for name do case $name in ",
        r#"/*) if test -f "$name" && test -x "$name"; then found=$name; break; fi;; "#,
        r#"*) rest=$final:; while :; do case $rest in "") break;; esac; "#,
        "dir=${rest%%:*}; rest=${rest#*:}; case $dir in ",
        r#"/*) if test -f "$dir/$name" && test -x "$dir/$name"; "#,
        "then found=$dir/$name; break 2; fi;; esac; done;; ",
        "esac; done; ",
        r#"printf "\000%s\000%s\000%s\000%s\000%s\000%s\000" "#,
        r#""$marker" "$found" "$final" "$found" "$final" "$marker""#,
    );

    /// What the script printed. It isn't trusted until [`Expected::confirm`] accepts it.
    #[derive(Debug, PartialEq, Eq)]
    pub(super) struct Reported {
        pub(super) program: Option<PathBuf>,
        pub(super) path: OsString,
    }

    /// What the caller asked for, to check the result against.
    pub(super) struct Expected<'a> {
        pub(super) programs: &'a [&'a str],
        pub(super) configured: Option<&'a OsStr>,
        pub(super) prefix: Option<&'a OsStr>,
        /// From the policy. Startup files can change it, but that only affects which
        /// error is returned.
        pub(super) home: Option<&'a Path>,
    }

    pub(super) fn find(
        programs: &[&str],
        env: &EnvPolicy,
        options: &ProgramOptions,
    ) -> Result<ResolvedProgram, ProgramError> {
        let shell = match &options.shell {
            Some(shell) if shell.is_empty() => {
                return Err(ProgramError::InvalidInput("the shell is empty".into()));
            }
            Some(shell) => shell.clone(),
            None => crate::shell::login_shell(),
        };
        let marker = random_word();
        for program in programs {
            check_script_text(program).map_err(invalid_input)?;
        }
        let names: Vec<String> = (0..programs.len())
            .map(|i| format!("{PROGRAM_VAR}_{i}"))
            .collect();
        let args = std::iter::once(marker.as_str()).chain(names.iter().map(String::as_str));
        let line = login_shell_script(&shell, SCRIPT, args).map_err(invalid_input)?;
        let (program, args) = crate::shell::login_shell_argv(&shell, &line);
        let prefix = (!env.path_prepend.is_empty()).then(|| env.prefixed(OsString::new()));
        let home = env.child_var(OsStr::new("HOME"));
        let expected = Expected {
            programs,
            configured: env.configured_path(),
            prefix: prefix.as_deref(),
            home: home.as_deref().map(Path::new),
        };

        let mut command = Command::new(program);
        command.args(args).stdin(Stdio::null());
        env.apply(&mut command);
        remove_shell_options(&mut command, env);
        // After the policy, so that an inherited value is never read as the caller's.
        for (name, value) in [
            (PATH_VAR, expected.configured),
            (PREFIX_VAR, expected.prefix),
        ] {
            match value {
                Some(value) => command.env(name, value),
                None => command.env_remove(name),
            };
        }
        command.envs(names.iter().zip(programs));
        if let Some(cwd) = &options.cwd {
            command.current_dir(cwd);
        }
        let timeout = options.timeout.min(Timing::MAX_WAIT);
        let output = capture_until_exit(command, timeout, OUTPUT_LIMIT)
            .map_err(|error| ProgramError::Io(error.kind()))?
            .ok_or(ProgramError::TimedOut)?;
        match read(&output, &marker) {
            // There was one, but it never reached the script.
            Err(ProgramError::NoPath) if expected.configured.is_some() => {
                Err(ProgramError::InvalidResult)
            }
            reported => expected.confirm(reported?),
        }
    }

    /// Reads a result only from a shell that succeeded and whose output was kept in full.
    pub(super) fn read(output: &Captured, marker: &str) -> Result<Reported, ProgramError> {
        if output.stdout.truncated || output.stderr.truncated {
            return Err(ProgramError::OutputTooLarge);
        }
        if output.code != Some(0) {
            return Err(ProgramError::ShellFailed { code: output.code });
        }
        parse(&output.stdout.bytes, marker)
    }

    /// Accepts exactly one complete result, with other output only before or after it.
    pub(super) fn parse(stdout: &[u8], marker: &str) -> Result<Reported, ProgramError> {
        let fields: Vec<&[u8]> = stdout.split(|byte| *byte == 0).collect();
        let is_marker = |&i: &usize| fields[i] == marker.as_bytes();
        let markers: Vec<usize> = (0..fields.len()).filter(is_marker).collect();
        let (start, end) = match markers[..] {
            [] => return Err(ProgramError::NoResult),
            [start, end] => (start, end),
            _ => return Err(ProgramError::InvalidResult),
        };
        // A marker is only complete with a NUL on both sides.
        let is_complete = start > 0 && end + 1 < fields.len();
        match fields[start + 1..end] {
            [program, path, program_again, path_again]
                if is_complete && program == program_again && path == path_again =>
            {
                let text = |bytes: &[u8]| OsString::from_vec(bytes.to_vec());
                Ok(Reported {
                    program: (!program.is_empty()).then(|| text(program).into()),
                    path: text(path),
                })
            }
            [b"no PATH"] if is_complete => Err(ProgramError::NoPath),
            _ => Err(ProgramError::InvalidResult),
        }
    }

    impl Expected<'_> {
        /// Accepts a result only if its `PATH` includes what the caller asked for, and a
        /// second search of that `PATH` gives the same answer, including "not found".
        pub(super) fn confirm(&self, reported: Reported) -> Result<ResolvedProgram, ProgramError> {
            let Reported { program, path } = reported;
            let program_now = first_match(self.programs, &path, candidate_names);
            if !self.allows(&path) || program_now != program {
                return Err(ProgramError::InvalidResult);
            }
            match program_now {
                Some(program) => Ok(ResolvedProgram { program, path }),
                None if self.is_in_tilde_entry(&path) => Err(ProgramError::TildeInPath),
                None => Err(ProgramError::NotFound),
            }
        }

        /// Whether a `PATH` entry of `~` or `~/…` holds one of the programs. This only
        /// chooses the error, and never a program. With a relative home, nothing matches,
        /// because only absolute folders are searched.
        fn is_in_tilde_entry(&self, path: &OsStr) -> bool {
            let Some(home) = self.home else {
                return false;
            };
            let dirs: Vec<PathBuf> = std::env::split_paths(path)
                .filter_map(|dir| Some(home.join(dir.strip_prefix("~").ok()?)))
                .collect();
            let path = std::env::join_paths(dirs).unwrap_or_default();
            first_match(self.programs, &path, candidate_names).is_some()
        }

        fn allows(&self, path: &OsStr) -> bool {
            match (self.configured, self.prefix) {
                (Some(configured), Some(prefix)) => {
                    path == prepend_path(Path::new(prefix), configured)
                }
                (Some(configured), None) => path == configured,
                (None, Some(prefix)) => path
                    .as_bytes()
                    .strip_prefix(prefix.as_bytes())
                    .is_some_and(|rest| rest.is_empty() || rest[0] == b':'),
                (None, None) => true,
            }
        }
    }
}

#[cfg(test)]
mod tests;
