//! `program::find_program` through its public API: on Unix, real login shells (Bash, Zsh,
//! and Fish when installed) with isolated startup files, and stub shells for failures. On
//! Windows, `.cmd` files on the policy's `PATH`. Programs are stubs in temp dirs, and no
//! real agent is run.

mod common;

use std::time::Duration;

use agent_link::env::EnvPolicy;
use agent_link::program::{ProgramError, ProgramOptions, ResolvedProgram, find_program};

/// Per lookup. Security software that checks every new process has taken over 20 s under
/// load. A passing lookup isn't slower.
const WAIT: Duration = Duration::from_secs(60);

fn options() -> ProgramOptions {
    let mut options = ProgramOptions::default();
    options.timeout = WAIT;
    options
}

fn assert_invalid(result: Result<ResolvedProgram, ProgramError>, what: &str) {
    assert!(
        matches!(result, Err(ProgramError::InvalidInput(_))),
        "{what}: {result:?}"
    );
}

#[cfg(unix)]
mod unix {
    use std::ffi::{OsStr, OsString};
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::Instant;

    use agent_link::agent::ShellKind;
    use agent_link::resolve::find_on_path;

    use super::common::logger;
    use super::*;

    struct Shell {
        name: &'static str,
        path: String,
    }

    /// The named shells that are installed. The others are reported as skipped.
    fn installed(names: &[&'static str]) -> Vec<Shell> {
        let mut shells = Vec::new();
        for &name in names {
            match find_on_path(&[name]) {
                Some(path) => shells.push(Shell {
                    name,
                    path: path.to_str().expect("a UTF-8 shell path").to_owned(),
                }),
                None => eprintln!("skipped: {name} is not installed"),
            }
        }
        shells
    }

    fn posix_shells() -> Vec<Shell> {
        let shells = installed(&["bash", "zsh"]);
        assert!(!shells.is_empty(), "no POSIX login shell is installed");
        shells
    }

    fn all_shells() -> Vec<Shell> {
        let shells = installed(&["bash", "zsh", "fish"]);
        assert!(!shells.is_empty(), "no login shell is installed");
        shells
    }

    /// `text` as one word of a startup file.
    fn word(shell: &Shell, text: &str) -> String {
        let kind = match shell.name {
            "fish" => ShellKind::Fish,
            _ => ShellKind::Posix,
        };
        kind.quote(text).expect("quotable")
    }

    fn write_exec(path: &Path, body: &str) {
        std::fs::write(path, format!("#!/bin/sh\n{body}\n")).expect("write stub");
        set_mode(path, 0o755);
    }

    fn set_mode(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
    }

    fn text(path: &Path) -> &str {
        path.to_str().expect("a UTF-8 path")
    }

    fn join(parts: &[&Path]) -> OsString {
        parts
            .iter()
            .map(|p| text(p))
            .collect::<Vec<_>>()
            .join(":")
            .into()
    }

    /// A temp dir with an isolated home.
    struct Fixture {
        root: tempfile::TempDir,
    }

    impl Fixture {
        fn new() -> Self {
            let root = tempfile::tempdir().expect("temp dir");
            std::fs::create_dir(root.path().join("home")).expect("home");
            Self { root }
        }

        fn path(&self, name: &str) -> PathBuf {
            self.root.path().join(name)
        }

        /// A new folder.
        fn dir(&self, name: &str) -> PathBuf {
            let dir = self.path(name);
            std::fs::create_dir_all(&dir).expect("mkdir");
            dir
        }

        /// A new folder holding a program `name` that prints `says`.
        fn tool(&self, dir: &str, name: &str, says: &str) -> (PathBuf, PathBuf) {
            let dir = self.dir(dir);
            let program = dir.join(name);
            write_exec(&program, &format!("echo '{says}'"));
            (dir, program)
        }

        /// Writes the shell's interactive login startup file.
        fn startup(&self, shell: &Shell, script: &str) {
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
            std::fs::write(file, format!("{script}\n")).expect("write startup file");
        }

        /// Writes a startup file that only exports `PATH`.
        fn set_path(&self, shell: &Shell, path: &OsStr) {
            let path = word(shell, path.to_str().expect("a UTF-8 PATH"));
            let script = match shell.name {
                "fish" => format!("set -gx PATH {path}"),
                _ => format!("export PATH={path}"),
            };
            self.startup(shell, &script);
        }

        /// Inherits everything, including `PATH`, except what would load other files.
        fn env(&self) -> EnvPolicy {
            let mut env = EnvPolicy::default();
            env.set("HOME", self.path("home"));
            for name in ["ZDOTDIR", "XDG_CONFIG_HOME", "ENV", "BASH_ENV", "SHELLOPTS"] {
                env.remove(name);
            }
            env
        }

        fn options(&self, shell: &Shell) -> ProgramOptions {
            let mut options = options();
            options.shell = Some(shell.path.clone());
            options.cwd = Some(self.root.path().to_path_buf());
            options
        }

        /// A stub run as the login shell. It gets `-l -i -c COMMAND`, so `$4` is the command.
        fn stub_shell(&self, body: &str) -> ProgramOptions {
            let path = self.path("stub-shell");
            write_exec(&path, body);
            let mut options = options();
            options.shell = Some(text(&path).to_owned());
            options.cwd = Some(self.root.path().to_path_buf());
            options
        }
    }

    /// Runs what was found, with the returned `PATH`.
    fn run(found: &ResolvedProgram) -> String {
        let output = Command::new(&found.program)
            .env("PATH", &found.path)
            .output()
            .unwrap_or_else(|e| panic!("could not run {found:?}: {e}"));
        assert!(output.status.success(), "{found:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    #[test]
    fn startup_noise_aliases_and_functions_never_choose_the_program() {
        for shell in installed(&["bash", "zsh", "fish"]) {
            let f = Fixture::new();
            let (tools, agent) = f.tool("it's \"my\" $HOME tools", "agent", "real");
            let (_, other) = f.tool("other", "agent", "other");
            let other = word(&shell, text(&other));
            let set_path = match shell.name {
                "fish" => format!("set -gx PATH {}", word(&shell, text(&tools))),
                _ => format!("export PATH={}", word(&shell, text(&tools))),
            };
            let function = match shell.name {
                "fish" => format!("function agent; {other}; end"),
                _ => format!("agent() {{ {other}; }}"),
            };
            // The function comes first: an alias would change its definition.
            f.startup(
                &shell,
                &format!(
                    "echo startup noise\necho {other}\necho more noise >&2\n\
                     printf '\\0marker\\0%s\\0%s\\0' {other} /nowhere\n\
                     {function}\nalias agent={other}\n{set_path}\nprintf 'no newline'"
                ),
            );
            let found = find_program(&["agent"], &f.env(), &f.options(&shell))
                .unwrap_or_else(|e| panic!("{}: {e:?}", shell.name));
            assert_eq!(found.program, agent, "{}", shell.name);
            assert_eq!(found.path, tools.as_os_str(), "{}", shell.name);
            assert_eq!(run(&found), "real", "{}", shell.name);
        }
    }

    #[test]
    fn aliases_and_functions_alone_are_not_found() {
        for shell in installed(&["bash", "zsh", "fish"]) {
            let f = Fixture::new();
            let (_, other) = f.tool("other", "agent", "other");
            let other = word(&shell, text(&other));
            let empty = f.dir("empty");
            let empty = word(&shell, text(&empty));
            let script = match shell.name {
                "fish" => format!(
                    "function agent; {other}; end\nalias agent2={other}\nset -gx PATH {empty}"
                ),
                _ => {
                    format!("agent() {{ {other}; }}\nalias agent2={other}\nexport PATH={empty}")
                }
            };
            f.startup(&shell, &script);
            for name in ["agent", "agent2"] {
                let result = find_program(&[name], &f.env(), &f.options(&shell));
                assert_eq!(result, Err(ProgramError::NotFound), "{} {name}", shell.name);
            }
        }
    }

    #[test]
    fn a_configured_path_beats_startup_files_and_prefixes_come_first() {
        for shell in all_shells() {
            let f = Fixture::new();
            let (startup, startup_agent) = f.tool("startup", "agent", "startup");
            let (configured, configured_agent) = f.tool("configured", "agent", "configured");
            let (prefix, prefix_agent) = f.tool("prefix", "agent", "prefix");
            let first = f.dir("first prefix");
            f.set_path(&shell, startup.as_os_str());
            let options = f.options(&shell);
            let find = |env: &EnvPolicy| {
                let found = find_program(&["agent"], env, &options)
                    .unwrap_or_else(|e| panic!("{}: {e:?}", shell.name));
                (run(&found), found.program, found.path)
            };

            // Only the startup file's `PATH` is used, not the inherited one.
            let mut env = f.env();
            assert!(env.inherit && std::env::var_os("PATH").is_some());
            let expected = ("startup".into(), startup_agent.clone(), join(&[&startup]));
            assert_eq!(find(&env), expected, "{}", shell.name);

            env.path_prepend = vec![first.clone(), prefix.clone()];
            let path = join(&[&first, &prefix, &startup]);
            let expected = ("prefix".into(), prefix_agent.clone(), path);
            assert_eq!(find(&env), expected, "{}", shell.name);

            env.set("PATH", "/replaced").set("PATH", &configured);
            let path = join(&[&first, &prefix, &configured]);
            let expected = ("prefix".into(), prefix_agent.clone(), path);
            assert_eq!(find(&env), expected, "{}", shell.name);

            env.path_prepend.clear();
            let expected = (
                "configured".into(),
                configured_agent.clone(),
                join(&[&configured]),
            );
            assert_eq!(find(&env), expected, "{}", shell.name);

            // A removed `PATH` isn't configured.
            env.remove("PATH");
            let expected = ("startup".into(), startup_agent.clone(), join(&[&startup]));
            assert_eq!(find(&env), expected, "{}", shell.name);
        }
    }

    #[test]
    fn an_empty_configured_path_still_counts_as_configured() {
        for shell in all_shells() {
            let f = Fixture::new();
            let (startup, agent) = f.tool("startup", "agent", "startup");
            f.set_path(&shell, startup.as_os_str());
            let mut env = f.env();
            env.set("PATH", "");
            let options = f.options(&shell);
            let result = find_program(&["agent"], &env, &options);
            assert_eq!(result, Err(ProgramError::NotFound), "{}", shell.name);
            let found = find_program(&[text(&agent)], &env, &options).unwrap();
            assert_eq!((found.program, found.path), (agent, OsString::new()));

            // A prefix is used alone, with no empty entry after it.
            env.path_prepend.push(startup.clone());
            let found = find_program(&["agent"], &env, &options).unwrap();
            assert_eq!(found.path, startup.as_os_str(), "{}", shell.name);
        }
    }

    #[test]
    fn the_shell_gets_the_whole_policy_and_the_working_folder() {
        for shell in posix_shells() {
            let f = Fixture::new();
            let (_, agent) = f.tool("project/bin", "agent", "project");
            let project = f.path("project").canonicalize().unwrap();
            f.startup(
                &shell,
                "[ -z \"${DROPPED+x}\" ] && export PATH=\"$(/bin/pwd -P)/$BIN_FOLDER\"",
            );
            let mut env = f.env();
            env.set("BIN_FOLDER", "bin")
                .set("DROPPED", "1")
                .remove("DROPPED");
            env.inherit = false;
            let mut options = f.options(&shell);
            options.cwd = Some(project.clone());
            let found = find_program(&["agent"], &env, &options).unwrap();
            assert_eq!(
                found.program,
                agent.canonicalize().unwrap(),
                "{}",
                shell.name
            );
            assert_eq!(
                found.path,
                project.join("bin").as_os_str(),
                "{}",
                shell.name
            );
        }
    }

    #[test]
    fn only_executable_files_in_absolute_entries_are_used() {
        for shell in all_shells() {
            let f = Fixture::new();
            // Both would match if an empty or relative entry were searched.
            write_exec(&f.path("agent"), "echo cwd");
            f.tool("relative", "agent", "relative");
            let missing = f.path("missing");
            let folder = f.dir("folder");
            std::fs::create_dir(folder.join("agent")).unwrap();
            let (plain, plain_agent) = f.tool("plain", "agent", "plain");
            set_mode(&plain_agent, 0o644);
            let dangling = f.dir("dangling");
            symlink(f.path("nothing"), dangling.join("agent")).unwrap();
            let unusable = join(&[&missing, &folder, &plain, &dangling]);
            let unusable = format!(":.:./relative:relative::{}:", unusable.to_str().unwrap());

            let mut env = f.env();
            env.set("PATH", &unusable);
            let options = f.options(&shell);
            let result = find_program(&["agent"], &env, &options);
            assert_eq!(result, Err(ProgramError::NotFound), "{}", shell.name);

            let (good, agent) = f.tool("good", "agent", "good");
            let path = format!("{unusable}{}::.", text(&good));
            env.set("PATH", &path);
            let found = find_program(&["agent"], &env, &options).unwrap();
            assert_eq!(found.program, agent, "{}", shell.name);
            assert_eq!(found.path, OsStr::new(&path), "{}", shell.name);
            assert_eq!(run(&found), "good", "{}", shell.name);

            for program in [&missing, &folder, &plain_agent, &dangling.join("agent")] {
                let result = find_program(&[text(program)], &env, &options);
                assert_eq!(result, Err(ProgramError::NotFound), "{program:?}");
            }
        }
    }

    /// Other users can run this file but its owner can't, so its mode alone isn't enough.
    #[test]
    fn a_file_this_user_cannot_execute_is_skipped() {
        // SAFETY: `geteuid` has no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            eprintln!("skipped: root can run the file");
            return;
        }
        let f = Fixture::new();
        let (denied, denied_agent) = f.tool("denied", "agent", "denied");
        set_mode(&denied_agent, 0o655);
        let (good, agent) = f.tool("good", "agent", "good");
        let mut env = f.env();
        env.set("PATH", join(&[&denied, &good]));
        for shell in all_shells() {
            let options = f.options(&shell);
            let found = find_program(&["agent"], &env, &options).unwrap();
            assert_eq!(found.program, agent, "{}", shell.name);
            let result = find_program(&[text(&denied_agent)], &env, &options);
            assert_eq!(result, Err(ProgramError::NotFound), "{}", shell.name);
        }
    }

    #[test]
    fn the_callers_order_beats_the_path_order() {
        for shell in all_shells() {
            let f = Fixture::new();
            let (early, second) = f.tool("early", "second", "second");
            let (late, first) = f.tool("late", "first", "first");
            let (_, absolute) = f.tool("my \"own\" it's", "agent $x", "absolute");
            let path = join(&[&early, &late]);
            f.set_path(&shell, &path);
            let options = f.options(&shell);
            let missing = f.path("missing");
            for (programs, expected) in [
                (vec!["first", "second"], &first),
                (vec!["second", "first"], &second),
                (vec!["absent", "second"], &second),
                (vec![text(&absolute), "first"], &absolute),
                (vec!["absent", text(&absolute)], &absolute),
                (vec![text(&missing), "first"], &first),
            ] {
                let found = find_program(&programs, &f.env(), &options).unwrap();
                assert_eq!(&found.program, expected, "{} {programs:?}", shell.name);
                assert_eq!(found.path, path, "{} {programs:?}", shell.name);
                assert_eq!(
                    run(&found),
                    run(&ResolvedProgram::clone(&found)),
                    "{programs:?}"
                );
            }
            let found = find_program(&[text(&absolute)], &f.env(), &options).unwrap();
            assert_eq!(run(&found), "absolute", "{}", shell.name);
        }
    }

    #[test]
    fn invalid_input_is_refused_before_anything_starts() {
        let f = Fixture::new();
        let started = f.path("started");
        let options = f.stub_shell(&format!("echo started > '{}'", started.display()));
        let env = f.env();
        for program in [
            "",
            " ",
            "-l",
            "--login",
            ".",
            "..",
            "./agent",
            "../agent",
            "bin/agent",
            "agent/",
            "a\nb",
            "a\0b",
        ] {
            assert_invalid(find_program(&[program], &env, &options), program);
            assert_invalid(find_program(&["agent", program], &env, &options), program);
        }
        assert_invalid(find_program(&[], &env, &options), "no programs");

        let mut bad = options.clone();
        bad.shell = Some(String::new());
        assert_invalid(find_program(&["agent"], &env, &bad), "empty shell");
        let mut bad = options.clone();
        bad.cwd = Some(f.path("missing"));
        assert_invalid(find_program(&["agent"], &env, &bad), "missing cwd");
        assert!(!started.exists(), "refused input started the shell");
    }

    #[test]
    fn names_are_never_read_as_shell_syntax() {
        for shell in all_shells() {
            let f = Fixture::new();
            let tools = f.dir("to[o]ls *");
            let marker = f.path("injected");
            let injection = "$(touch injected)";
            let names = [
                "two words",
                "it's",
                "\"quoted\"",
                "a;b",
                "a&b",
                "a\\b",
                "`x`",
                "=agent",
                "%agent",
                "~",
                "!x",
                "[a]",
                "a=b",
                injection,
            ];
            let mut env = f.env();
            env.set("PATH", &tools);
            let options = f.options(&shell);
            write_exec(&tools.join("a"), "echo a");
            for name in names.iter().chain(&["*", "?"]) {
                let result = find_program(&[name], &env, &options);
                assert_eq!(result, Err(ProgramError::NotFound), "{} {name}", shell.name);
            }
            for name in names {
                write_exec(&tools.join(name), "echo named");
                let found = find_program(&[name], &env, &options).unwrap();
                assert_eq!(found.program, tools.join(name), "{}", shell.name);
            }
            let found = find_program(&[injection], &env, &options).unwrap();
            assert_eq!(run(&found), "named", "{}", shell.name);
            assert!(!marker.exists(), "a name ran as shell syntax");
        }
    }

    /// Every installed copy of Bash, ksh and Zsh.
    fn every_copy() -> Vec<Shell> {
        let mut shells: Vec<Shell> = Vec::new();
        let mut seen = Vec::new();
        for name in ["bash", "ksh", "zsh"] {
            for dir in ["/bin", "/usr/bin", "/opt/homebrew/bin", "/usr/local/bin"] {
                let path = Path::new(dir).join(name);
                let Ok(real) = path.canonicalize() else {
                    continue;
                };
                if real.is_file() && !seen.contains(&real) {
                    seen.push(real);
                    let path = text(&path).to_owned();
                    shells.push(Shell { name, path });
                }
            }
        }
        assert!(!shells.is_empty(), "no shell is installed");
        shells
    }

    /// In these locales, Bash and ksh read the last byte of `あ` or `表` and the quote
    /// after it as one character. With the names in the login shell's line, the text after
    /// them would then run before `exec`. Locales that aren't installed act like `C`.
    #[test]
    fn names_never_run_as_code_in_any_locale() {
        let code = "$(: > injected) #";
        let names = ["あ", code, "表", code, "agent"];
        for shell in every_copy() {
            for locale in [
                "ja_JP.SJIS",
                "ja_JP.eucJP",
                "zh_TW.Big5",
                "zh_CN.GBK",
                "ko_KR.eucKR",
                "en_US.UTF-8",
            ] {
                let what = format!("{} {locale}", shell.path);
                let f = Fixture::new();
                let tools = f.dir("tools");
                let marker = f.path("injected");
                let mut env = f.env();
                env.set("PATH", &tools).set("LC_ALL", locale);
                let options = f.options(&shell);
                let result = find_program(&names, &env, &options);
                assert_eq!(result, Err(ProgramError::NotFound), "{what}");
                for name in ["agent", "表", "あ"] {
                    write_exec(&tools.join(name), "echo named");
                    let found = find_program(&names, &env, &options);
                    let found = found.unwrap_or_else(|error| panic!("{what} {name}: {error}"));
                    assert_eq!(found.program, tools.join(name), "{what}");
                }
                assert!(!marker.exists(), "{what}: a name ran as code");
            }
        }
    }

    /// The exact `PATH` comes back, whatever is in it.
    #[test]
    fn the_returned_path_is_never_changed() {
        for shell in posix_shells() {
            let f = Fixture::new();
            let (tools, agent) = f.tool("tools", "agent", "ok");
            let mut path =
                b"/a b:/it's:/\"q\":/$HOME:/`x`:/*:/new\nline:/back\\0slash:/%s::".to_vec();
            path.extend_from_slice(text(&tools).as_bytes());
            path.extend_from_slice(b":/bytes-\xff\xfe:");
            let path = OsString::from_vec(path);
            let mut env = f.env();
            env.set("PATH", &path);
            let options = f.options(&shell);
            let found = find_program(&["agent"], &env, &options).unwrap();
            assert_eq!(
                (&found.program, &found.path),
                (&agent, &path),
                "{}",
                shell.name
            );

            let prefix = PathBuf::from(OsString::from_vec(b"/pre\xfffix \n$x".to_vec()));
            env.path_prepend.push(prefix.clone());
            let mut expected = prefix.into_os_string();
            expected.push(":");
            expected.push(&path);
            let found = find_program(&["agent"], &env, &options).unwrap();
            assert_eq!(found.path, expected, "{}", shell.name);

            // The same from a startup file. It can't hold raw bytes in every shell.
            let path = format!("/a b:/it's:/$HOME:/*:{}::/end ", text(&tools));
            f.startup(&shell, &format!("export PATH={}", word(&shell, &path)));
            let found = find_program(&["agent"], &f.env(), &options).unwrap();
            assert_eq!(found.path, OsStr::new(&path), "{}", shell.name);
        }
    }

    /// A shim stays the result: it can still choose a version when it runs.
    #[test]
    fn shims_and_symlinks_are_returned_as_found() {
        for shell in all_shells() {
            let f = Fixture::new();
            let shims = f.dir("shims");
            write_exec(&shims.join("agent"), "exec agent-v2");
            let (versions, versioned) = f.tool("versions", "agent-v2", "version 2");
            symlink(&versioned, shims.join("linked")).unwrap();
            let path = join(&[&shims, &versions]);
            f.set_path(&shell, &path);
            let options = f.options(&shell);
            for name in ["agent", "linked"] {
                let found = find_program(&[name], &f.env(), &options).unwrap();
                assert_eq!(found.program, shims.join(name), "{}", shell.name);
                assert_eq!(run(&found), "version 2", "{} {name}", shell.name);
            }
        }
    }

    #[test]
    fn output_over_64_kib_never_produces_a_path() {
        for shell in all_shells() {
            let f = Fixture::new();
            let (tools, agent) = f.tool("tools", "agent", "ok");
            let mut env = f.env();
            env.set("PATH", &tools);
            let options = f.options(&shell);
            for redirect in ["", " >&2"] {
                f.startup(&shell, &format!("printf '%65600s' ''{redirect}"));
                let result = find_program(&["agent"], &env, &options);
                let expected = Err(ProgramError::OutputTooLarge);
                assert_eq!(result, expected, "{}{redirect}", shell.name);

                f.startup(&shell, &format!("printf '%50000s' ''{redirect}"));
                let found = find_program(&["agent"], &env, &options).unwrap();
                assert_eq!(found.program, agent, "{}{redirect}", shell.name);
            }
        }
    }

    #[test]
    fn shell_failures_and_missing_results_never_produce_a_path() {
        for shell in all_shells() {
            let f = Fixture::new();
            let (tools, _) = f.tool("tools", "agent", "ok");
            let mut env = f.env();
            env.set("PATH", &tools);
            let kill_itself = match shell.name {
                "fish" => "kill -9 $fish_pid",
                _ => "kill -9 $$",
            };
            // Fish 4.2 can continue to the command after `exit` in a startup file.
            // Replace the shell so the fixture causes the intended process exit.
            for (script, expected) in [
                ("exec /bin/sh -c 'exit 0'", ProgramError::NoResult),
                (
                    "exec /bin/sh -c 'exit 3'",
                    ProgramError::ShellFailed { code: Some(3) },
                ),
                (kill_itself, ProgramError::ShellFailed { code: None }),
            ] {
                f.startup(&shell, script);
                let result = find_program(&["agent"], &env, &f.options(&shell));
                assert_eq!(result, Err(expected), "{} {script}", shell.name);
            }
        }
        let f = Fixture::new();
        let mut options = f.stub_shell("");
        options.shell = Some(text(&f.path("no-such-shell")).to_owned());
        let result = find_program(&["agent"], &f.env(), &options);
        let expected = ProgramError::Io(std::io::ErrorKind::NotFound);
        assert_eq!(result, Err(expected));
    }

    /// Stub shells that run the real command badly, or print something like its result.
    #[test]
    fn text_that_looks_like_a_result_never_produces_a_path() {
        let f = Fixture::new();
        let (tools, agent) = f.tool("tools", "agent", "ok");
        let (_, other) = f.tool("other", "agent", "other");
        let mut env = f.env();
        env.set("PATH", &tools);
        let real = find_program(&["agent"], &env, &f.stub_shell("eval \"$4\"")).unwrap();
        assert_eq!(real.program, agent);

        let record = format!(
            "printf '\\000%s\\000%s\\000%s\\000%s\\000%s\\000%s\\000' m '{0}' '{1}' '{0}' '{1}' m",
            other.display(),
            f.path("other").display(),
        );
        for (body, expected) in [
            (record, ProgramError::NoResult),
            (
                format!("echo '{}'", other.display()),
                ProgramError::NoResult,
            ),
            ("printf '%s\\n' \"$4\"".into(), ProgramError::NoResult),
            ("printf '%s\\000' \"$@\"".into(), ProgramError::NoResult),
            // A complete result, but the shell then fails.
            (
                "(eval \"$4\")\nexit 5".into(),
                ProgramError::ShellFailed { code: Some(5) },
            ),
            // Two complete results.
            (
                "(eval \"$4\")\n(eval \"$4\")".into(),
                ProgramError::InvalidResult,
            ),
            // Half of a result.
            (
                "(eval \"$4\") | /usr/bin/head -c 60".into(),
                ProgramError::InvalidResult,
            ),
            // Text mixed into the result.
            (
                "(eval \"$4\") | /usr/bin/sed 's/agent/noise/'".into(),
                ProgramError::InvalidResult,
            ),
            // The configured `PATH` never reaches the script.
            (
                "eval \"/usr/bin/env -i ${4#exec }\"".into(),
                ProgramError::InvalidResult,
            ),
        ] {
            let result = find_program(&["agent"], &env, &f.stub_shell(&body));
            assert_eq!(result, Err(expected), "{body}");
        }
    }

    /// The process list shows arguments, so it must not show `PATH` values.
    #[test]
    fn path_values_are_not_passed_as_arguments() {
        let f = Fixture::new();
        let (tools, agent) = f.tool("s3cret-configured", "agent", "ok");
        let prefix = f.dir("s3cret-prefix");
        let mut env = f.env();
        env.set("PATH", &tools);
        env.path_prepend.push(prefix.clone());
        let args = f.path("args");
        let body = format!("printf '%s\\n' \"$@\" > '{}'\neval \"$4\"", args.display());
        let found = find_program(&["agent"], &env, &f.stub_shell(&body)).unwrap();
        assert_eq!(found.program, agent);
        assert_eq!(found.path, join(&[&prefix, &tools]));
        let args = std::fs::read_to_string(args).unwrap();
        let args: Vec<&str> = args.lines().collect();
        assert_eq!(args[..3], ["-l", "-i", "-c"], "{args:?}");
        assert_eq!(args.len(), 4, "one line: {args:?}");
        let start = "exec /usr/bin/env '-u' 'SHELLOPTS' '/bin/sh' '-c' ";
        assert!(args[3].starts_with(start), "{args:?}");
        assert!(!args[3].contains("s3cret"), "{args:?}");
    }

    /// When `history` is on, Bash cuts `HISTFILE` down to 500 lines as it starts, before
    /// any script can stop it. An exported `SHELLOPTS` would pass that on to `/bin/sh`.
    #[cfg(feature = "test-support")]
    #[test]
    fn a_lookup_never_cuts_down_a_history_file() {
        use super::common::startup;

        for shell in startup::installed(&["bash", "zsh"]) {
            for shell_options in ["xtrace", "history"] {
                let what = format!("{} {shell_options}", shell.path);
                let home = startup::Home::new();
                let history = home.long_history();
                home.startup(&shell, &home.keep_history(&shell, &history));
                let mut options = options();
                let vars = [("SHELLOPTS", shell_options)];
                options.shell = Some(home.inheriting(&shell, &vars));
                options.cwd = Some(home.dir().to_path_buf());
                find_program(&["ls"], &home.env(), &options).expect(&what);
                let lines = std::fs::read_to_string(&history).unwrap().lines().count();
                assert_eq!(lines, startup::Home::HISTORY_LINES, "{what}");
            }
        }
    }

    /// Without this, the tests that set `SHELLOPTS` would test nothing.
    #[test]
    fn a_callers_own_shell_options_still_reach_the_login_shell() {
        for shell in posix_shells() {
            let f = Fixture::new();
            let (tools, agent) = f.tool("tools", "agent", "ok");
            let seen = f.path("seen");
            let file = word(&shell, text(&seen));
            f.startup(&shell, &format!("/usr/bin/env > {file}"));
            let mut env = f.env();
            env.remove.retain(|name| name != "SHELLOPTS");
            env.set("SHELLOPTS", "xtrace").set("PATH", &tools);
            let found = find_program(&["agent"], &env, &f.options(&shell)).unwrap();
            assert_eq!(found.program, agent, "{}", shell.name);
            let seen = std::fs::read_to_string(&seen).unwrap();
            let mut options = seen.lines().filter_map(|l| l.strip_prefix("SHELLOPTS="));
            let options = options.next().expect(shell.name);
            assert!(options.contains("xtrace"), "{}: {options}", shell.name);
        }
    }

    /// Without a `PATH`, `/bin/sh` makes one up, which can include the working folder.
    #[test]
    fn a_path_that_the_login_shell_does_not_export_is_never_made_up() {
        let f = Fixture::new();
        let (tools, agent) = f.tool("tools", "agent", "ok");
        let mut sh = options();
        sh.shell = Some("/bin/sh".into());
        sh.cwd = Some(f.root.path().to_path_buf());
        let mut empty = f.env();
        empty.inherit = false;
        let mut removed = f.env();
        removed.remove("PATH");
        for env in [&empty, &removed] {
            for program in ["ls", "agent-link-test-missing", text(&agent)] {
                let result = find_program(&[program], env, &sh);
                assert_eq!(result, Err(ProgramError::NoPath), "{program}");
            }
            // A `PATH` from the caller is enough.
            let mut env = env.clone();
            env.remove.clear();
            env.set("PATH", &tools);
            let found = find_program(&["agent"], &env, &sh).unwrap();
            assert_eq!((&found.program, found.path), (&agent, join(&[&tools])));
        }

        for shell in posix_shells() {
            let options = f.options(&shell);
            let unexport = match shell.name {
                "bash" => "export -n PATH",
                _ => "typeset +x PATH",
            };
            f.startup(
                &shell,
                &format!("{unexport}; PATH={}", word(&shell, text(&tools))),
            );
            let result = find_program(&["agent"], &f.env(), &options);
            assert_eq!(result, Err(ProgramError::NoPath), "{}", shell.name);

            // An empty `PATH` that is exported still counts.
            f.startup(&shell, "export PATH=");
            let result = find_program(&["agent"], &f.env(), &options);
            assert_eq!(result, Err(ProgramError::NotFound), "{}", shell.name);
            let found = find_program(&[text(&agent)], &f.env(), &options).unwrap();
            assert_eq!(found.path, "", "{}", shell.name);
        }
    }

    /// No inherited option can turn a missing `PATH` into one, with or without a prefix.
    /// Only the login shell gets these options: `env` removes `SHELLOPTS` before `/bin/sh`
    /// starts, so this would pass without the script's `set +a` too. The unit test
    /// `no_inherited_option_makes_up_a_path` in `src/program/tests.rs` runs the script with
    /// them, and covers that.
    #[test]
    fn inherited_options_never_make_up_a_path() {
        for shell in posix_shells() {
            // With `allexport`, `export -n` has to come last, or the assignment would
            // export `PATH` again.
            let scripts = match shell.name {
                "bash" => ["unset PATH", "PATH=/opt/tools; export -n PATH"],
                _ => ["unset PATH", "typeset +x PATH; PATH=/opt/tools"],
            };
            let f = Fixture::new();
            let (prefix, _) = f.tool("prefix", "agent", "prefix");
            let mut options = f.options(&shell);
            if shell.name == "bash" {
                options.shell = Some(super::common::isolated_bash(&shell.path, f.root.path()));
            }
            for script in scripts {
                f.startup(&shell, script);
                for shell_options in ["", "allexport", "allexport:xtrace", "errexit:nounset"] {
                    for prefixes in [vec![], vec![prefix.clone()]] {
                        let mut env = f.env();
                        if !shell_options.is_empty() {
                            env.remove.retain(|name| name != "SHELLOPTS");
                            env.set("SHELLOPTS", shell_options);
                        }
                        env.path_prepend = prefixes;
                        for program in ["ls", "agent", "agent-link-test-missing"] {
                            let result = find_program(&[program], &env, &options);
                            let what = format!("{} [{script}] {shell_options}", shell.name);
                            let expected = Err(ProgramError::NoPath);
                            assert_eq!(result, expected, "{what} {program}");
                        }
                    }
                }
            }
        }
    }

    /// Bash can run a program from a `~` entry, so that isn't the same as missing. The
    /// entry is still never used.
    #[test]
    fn a_program_only_in_a_tilde_entry_is_not_reported_as_missing() {
        for shell in all_shells() {
            let f = Fixture::new();
            let (_, agent) = f.tool("home/bin", "agent", "home");
            write_exec(&f.path("home").join("in-home"), "echo home");
            let (later, later_agent) = f.tool("later", "agent", "later");
            let plain = f.path("home").join("bin").join("plain");
            std::fs::write(&plain, "").unwrap();
            let options = f.options(&shell);
            let find = |programs: &[&str], path: &str| {
                let mut env = f.env();
                env.set("PATH", path);
                find_program(programs, &env, &options)
            };
            let tilde = Err(ProgramError::TildeInPath);
            let missing = Err(ProgramError::NotFound);
            assert_eq!(find(&["agent"], "/usr/bin:~/bin"), tilde, "{}", shell.name);
            assert_eq!(
                find(&["missing", "agent"], "~/bin"),
                tilde,
                "{}",
                shell.name
            );
            assert_eq!(find(&["in-home"], "~"), tilde, "{}", shell.name);
            assert_eq!(find(&["in-home"], "~/"), tilde, "{}", shell.name);
            for (program, path) in [
                ("missing", "~/bin:~"),
                ("plain", "~/bin"),
                ("agent", "~"),
                ("agent", "~other/bin:x~/bin:./~/bin"),
                ("agent", "/usr/bin"),
                (text(&f.path("missing")), "~/bin"),
            ] {
                let result = find(&[program], path);
                assert_eq!(result, missing, "{} {program} {path}", shell.name);
            }

            // Any folder that can be searched is used first, even a later one.
            let path = format!("~/bin:{}", text(&later));
            let found = find(&["agent"], &path).unwrap();
            assert_eq!(found.program, later_agent, "{}", shell.name);
            assert_eq!(found.path, path.as_str(), "{}", shell.name);
            let found = find(&[text(&agent)], "~/bin").unwrap();
            assert_eq!(found.program, agent, "{}", shell.name);

            // Startup files can add the entry too.
            f.set_path(&shell, OsStr::new("/usr/bin:~/bin"));
            if shell.name != "fish" {
                let result = find_program(&["agent"], &f.env(), &options);
                assert_eq!(result, tilde, "{}", shell.name);
            }

            // The policy's home is the one that counts, if it's absolute.
            for home in ["", "home", text(&later)] {
                let mut env = f.env();
                env.set("HOME", home).set("PATH", "~/bin");
                let result = find_program(&["agent"], &env, &options);
                assert_eq!(result, missing, "{} {home}", shell.name);
            }
        }
    }

    /// An empty last prefix would mean the working folder, so it's left out.
    #[test]
    fn an_empty_last_prefix_is_left_out() {
        let f = Fixture::new();
        let (tools, agent) = f.tool("tools", "agent", "ok");
        let mut env = f.env();
        env.set("PATH", &tools);
        env.path_prepend = vec!["/a".into(), "".into()];
        let found = find_program(&["agent"], &env, &f.stub_shell("eval \"$4\"")).unwrap();
        assert_eq!(found.program, agent);
        assert_eq!(found.path, join(&[Path::new("/a"), &tools]));
    }

    /// Only values from this lookup count as the caller's.
    #[test]
    fn inherited_lookup_variables_are_ignored() {
        for shell in all_shells() {
            let f = Fixture::new();
            let (planted, _) = f.tool("planted", "agent", "planted");
            let (startup, agent) = f.tool("startup", "agent", "startup");
            f.set_path(&shell, &join(&[&startup]));
            let mut env = f.env();
            for name in ["PATH", "BASE", "PREFIX"] {
                env.set(format!("AGENT_LINK_LOOKUP_{name}"), &planted);
            }
            let found = find_program(&["agent"], &env, &f.options(&shell)).unwrap();
            assert_eq!(found.program, agent, "{}", shell.name);
            assert_eq!(found.path, startup.as_os_str(), "{}", shell.name);
        }
    }

    /// Zsh expands global aliases anywhere in a command, not only at its start.
    #[test]
    fn global_aliases_never_change_the_program() {
        for shell in installed(&["zsh"]) {
            let f = Fixture::new();
            let (tools, agent) = f.tool("tools", "agent", "ok");
            let (_, other) = f.tool("other", "agent", "other");
            let other = word(&shell, text(&other));
            f.startup(
                &shell,
                &format!("alias -g agent={other} missing={other} agent-link={other}"),
            );
            let mut env = f.env();
            env.set("PATH", &tools);
            let options = f.options(&shell);
            let found = find_program(&["missing", "agent"], &env, &options).unwrap();
            assert_eq!(found.program, agent);
            let result = find_program(&["missing"], &env, &options);
            assert_eq!(result, Err(ProgramError::NotFound));
        }
    }

    /// Kills a process that a test expects to outlive the lookup.
    struct KillOnDrop(PathBuf);

    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            let pid = std::fs::read_to_string(&self.0).unwrap_or_default();
            if let Ok(pid @ 2..) = pid.trim().parse::<libc::pid_t>() {
                // SAFETY: this test's own startup file started the process.
                unsafe { libc::kill(pid, libc::SIGKILL) };
            }
        }
    }

    #[test]
    fn processes_left_by_startup_files_do_not_block_a_lookup() {
        for shell in posix_shells() {
            for redirect in ["", ">/dev/null", "2>/dev/null"] {
                let f = Fixture::new();
                let (tools, agent) = f.tool("tools", "agent", "ok");
                let pid_file = f.path("pid");
                let _guard = KillOnDrop(pid_file.clone());
                f.startup(
                    &shell,
                    &format!(
                        "/bin/sleep 300 {redirect} &\necho $! > {}",
                        word(&shell, text(&pid_file))
                    ),
                );
                let mut env = f.env();
                env.set("PATH", &tools);
                let found = find_program(&["agent"], &env, &f.options(&shell))
                    .unwrap_or_else(|e| panic!("{} {redirect}: {e:?}", shell.name));
                assert_eq!(found.program, agent, "{} {redirect}", shell.name);

                // It was in the shell's process group, which is killed after a success too.
                let pid = std::fs::read_to_string(&pid_file).unwrap();
                let pid = pid.trim().parse().expect("a pid");
                let deadline = Instant::now() + WAIT;
                while !gone(pid) {
                    assert!(Instant::now() < deadline, "{}: {pid} survived", shell.name);
                    std::thread::sleep(Duration::from_millis(20));
                }
                // Another process could get its PID now, so the guard mustn't use it.
                std::fs::remove_file(&pid_file).unwrap();
            }
        }
    }

    /// With job control, the process has its own group, so it keeps running and keeps the
    /// shell's output open. Output limits still apply.
    #[test]
    fn a_process_outside_the_group_does_not_block_a_lookup() {
        for shell in installed(&["bash"]) {
            let f = Fixture::new();
            let (tools, agent) = f.tool("tools", "agent", "ok");
            let mut env = f.env();
            env.set("PATH", &tools);
            let options = f.options(&shell);
            for (noise, expected) in [
                (":", Ok(&agent)),
                ("printf '%50000s' ''; printf '%50000s' '' >&2", Ok(&agent)),
                ("printf '%65600s' ''", Err(ProgramError::OutputTooLarge)),
                ("printf '%65600s' '' >&2", Err(ProgramError::OutputTooLarge)),
                ("exit 3", Err(ProgramError::ShellFailed { code: Some(3) })),
            ] {
                let pid_file = f.path("pid");
                let _guard = KillOnDrop(pid_file.clone());
                f.startup(
                    &shell,
                    &format!(
                        "set -m\n/bin/sleep 300 &\necho $! > {}\n{noise}",
                        word(&shell, text(&pid_file))
                    ),
                );
                let result = find_program(&["agent"], &env, &options);
                let result = result.as_ref().map(|found| &found.program);
                assert_eq!(result, expected.as_ref().copied(), "{noise}");

                // If it had been in the group, this wouldn't have tested anything.
                let pid = std::fs::read_to_string(&pid_file).unwrap();
                assert!(!gone(pid.trim().parse().unwrap()), "{noise}: it was killed");
            }
        }
    }

    /// `pid` no longer names a process.
    fn gone(pid: libc::pid_t) -> bool {
        // SAFETY: signal 0 only checks that the process exists.
        let gone = unsafe { libc::kill(pid, 0) } != 0;
        gone && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
    }

    #[test]
    fn a_timeout_cleans_up_every_child_process() {
        for shell in posix_shells() {
            let f = Fixture::new();
            let (tools, _) = f.tool("tools", "agent", "ok");
            let pids = f.path("pids");
            f.startup(
                &shell,
                &format!(
                    "/bin/sleep 300 &\na=$!\n/bin/sh -c '/bin/sleep 300 & echo $! $$; wait' \
                     > '{0}.part' &\nuntil [ -s '{0}.part' ]; do :; done\n\
                     echo \"$$ $a\" >> '{0}.part'\n/bin/mv '{0}.part' '{0}'\nwait",
                    pids.display()
                ),
            );
            let mut env = f.env();
            env.set("PATH", &tools);
            let mut options = f.options(&shell);
            // A slow host may need longer to reach the end of the startup file.
            for seconds in [1, 5, 15, 45] {
                options.timeout = Duration::from_secs(seconds);
                let started = Instant::now();
                let result = find_program(&["agent"], &env, &options);
                assert_eq!(result, Err(ProgramError::TimedOut), "{}", shell.name);
                assert!(started.elapsed() < options.timeout + WAIT);
                if pids.exists() {
                    break;
                }
            }
            let pids = std::fs::read_to_string(&pids).expect("the startup file ran");
            let pids: Vec<libc::pid_t> = pids
                .split_whitespace()
                .map(|pid| pid.parse().expect("a pid"))
                .collect();
            assert_eq!(pids.len(), 4, "{pids:?}");
            let deadline = Instant::now() + WAIT;
            for pid in pids {
                while !gone(pid) {
                    assert!(
                        Instant::now() < deadline,
                        "{}: {pid} survived the timeout",
                        shell.name
                    );
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        }
    }

    /// The right answer or a failure. `NotFound` and another path are both wrong answers.
    fn assert_right_or_failed(
        result: Result<ResolvedProgram, ProgramError>,
        expected: Option<(&Path, &OsStr)>,
        what: &str,
    ) {
        match (&result, expected) {
            (Ok(found), Some((program, path))) => {
                assert_eq!(found.program, program, "{what}");
                assert_eq!(found.path, path, "{what}");
            }
            (Err(ProgramError::NotFound), None) => {}
            (Ok(_) | Err(ProgramError::NotFound | ProgramError::InvalidInput(_)), _) => {
                panic!("{what}: {result:?}")
            }
            (Err(_), _) => {}
        }
    }

    /// No body may call a replaced name: that would recurse, and fork in a pipe.
    #[test]
    fn exported_functions_never_give_a_wrong_result() {
        let mut version = Command::new("/bin/sh");
        version.args(["-c", "echo $BASH_VERSION"]);
        if version
            .output()
            .expect("run /bin/sh")
            .stdout
            .trim_ascii()
            .is_empty()
        {
            eprintln!("skipped for the script: /bin/sh isn't Bash, so it imports no functions");
        }
        let bodies = [
            "return 0",
            "return 1",
            "builtin echo fake",
            "builtin printf '[log] '; builtin printf \"$@\"",
            "builtin printf \"$@\" | /usr/bin/sed 's/real/fake/g'",
        ];
        let sets: [&[&str]; 5] = [
            &["["],
            &["test"],
            &["printf"],
            &["[", "test", "printf"],
            &[
                "[", "test", "printf", "command", "echo", "read", "set", "unset", "shift", "break",
                "exit", ":",
            ],
        ];
        for shell in posix_shells() {
            let f = Fixture::new();
            let (fake, _) = f.tool("fake", "agent", "fake");
            let (real, agent) = f.tool("real", "agent", "real");
            let empty = f.dir("empty");
            let options = f.options(&shell);
            for names in sets {
                for body in bodies {
                    let what = format!("{} {names:?} {body}", shell.name);
                    let mut env = f.env();
                    for name in names {
                        env.set(format!("BASH_FUNC_{name}%%"), format!("() {{ {body}; }}"));
                    }
                    // Both folders hold an `agent`, so a changed `PATH` finds the wrong one.
                    let path = join(&[&empty, &real, &fake]);
                    env.set("PATH", &path);
                    let result = find_program(&["missing", "agent"], &env, &options);
                    assert_right_or_failed(result, Some((&agent, &path)), &what);
                    let result = find_program(&["missing"], &env, &options);
                    assert_right_or_failed(result, None, &what);
                }
            }
        }
    }

    /// `exec` is the only command that the login shell itself runs.
    #[test]
    fn a_replaced_exec_never_gives_a_wrong_result() {
        for shell in installed(&["bash"]) {
            let f = Fixture::new();
            let (real, agent) = f.tool("real", "agent", "real");
            f.set_path(&shell, &join(&[&real]));
            for body in [
                "return 0",
                "return 1",
                "builtin exec \"$@\"",
                "builtin exec /usr/bin/env -i \"$@\"",
            ] {
                let mut env = f.env();
                env.set("BASH_FUNC_exec%%", format!("() {{ {body}; }}"));
                let result = find_program(&["agent"], &env, &f.options(&shell));
                assert_right_or_failed(result, Some((&agent, real.as_os_str())), body);
            }
        }
    }

    /// The same, for functions exported by a Bash startup file that also sets `PATH`.
    #[test]
    fn functions_exported_by_startup_files_never_give_a_wrong_result() {
        for shell in installed(&["bash"]) {
            let f = Fixture::new();
            f.tool("fake", "agent", "fake");
            let (real, agent) = f.tool("real", "agent", "real");
            for body in [
                "return 0",
                "return 1",
                "builtin printf '[log] '; builtin printf \"$@\"",
                "builtin printf \"$@\" | /usr/bin/sed 's/real/fake/g'",
            ] {
                let define = |name| format!("function {name} {{ {body}; }}\nexport -f {name}\n");
                f.startup(
                    &shell,
                    &format!(
                        "export PATH={}\n{}{}{}",
                        word(&shell, text(&real)),
                        define("["),
                        define("test"),
                        define("printf"),
                    ),
                );
                let result = find_program(&["agent"], &f.env(), &f.options(&shell));
                assert_right_or_failed(result, Some((&agent, real.as_os_str())), body);
                let result = find_program(&["missing"], &f.env(), &f.options(&shell));
                assert_right_or_failed(result, None, body);
            }
        }
    }

    #[test]
    fn inherited_shell_options_never_give_a_wrong_result_or_leak_a_value() {
        logger::install();
        for shell in posix_shells() {
            let f = Fixture::new();
            let (tools, agent) = f.tool("s3cret-tools", "agent", "ok");
            let prefix = f.dir("s3cret-prefix");
            f.startup(&shell, "echo s3cret-startup\necho s3cret-startup >&2");
            let path = join(&[&prefix, &tools]);
            let options = f.options(&shell);
            for shell_options in ["xtrace", "verbose:xtrace", "errexit", "nounset", "noexec"] {
                let what = format!("{} {shell_options}", shell.name);
                let mut env = f.env();
                env.remove.retain(|name| name != "SHELLOPTS");
                env.set("SHELLOPTS", shell_options)
                    .set(
                        "PS4",
                        "+ $PATH $AGENT_LINK_LOOKUP_PATH $AGENT_LINK_LOOKUP_BASE ",
                    )
                    .set("PATH", &tools);
                env.path_prepend.push(prefix.clone());
                let result = find_program(&["agent"], &env, &options);
                if let Err(error) = &result {
                    assert!(
                        !format!("{error:?} {error}").contains("s3cret"),
                        "{error:?}"
                    );
                }
                assert_right_or_failed(result, Some((&agent, &path)), &what);
                let result = find_program(&["missing"], &env, &options);
                assert!(
                    !format!("{result:?}").contains("s3cret"),
                    "{what}: {result:?}"
                );
                assert_right_or_failed(result, None, &what);
            }
            let xtrace_only = {
                let mut env = f.env();
                env.remove.retain(|name| name != "SHELLOPTS");
                env.set("SHELLOPTS", "xtrace").set("PATH", &tools);
                find_program(&["agent"], &env, &options)
            };
            assert_eq!(xtrace_only.unwrap().program, agent, "{}", shell.name);
        }
        let lines = logger::lines();
        assert!(!lines.iter().any(|l| l.contains("s3cret")), "{lines:#?}");
    }
}

#[cfg(windows)]
mod windows {
    use super::*;

    #[test]
    fn programs_are_found_on_the_policys_path_by_pathext() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("bin");
        std::fs::create_dir(&dir).unwrap();
        for name in ["agent", "agent.ps1", "agent.cmd"] {
            std::fs::write(dir.join(name), "@exit /b 0\r\n").unwrap();
        }
        let mut env = EnvPolicy::default();
        env.set("Path", &dir);
        env.path_prepend.push(root.path().join("prefix"));
        let found = find_program(&["missing", "agent"], &env, &options()).unwrap();
        assert_eq!(found.program, dir.join("agent.cmd"));
        assert_eq!(found.path, env.effective_path());

        let absolute = dir.join("agent");
        let found = find_program(&[absolute.to_str().unwrap()], &env, &options()).unwrap();
        assert_eq!(found.program, dir.join("agent.cmd"));
        let result = find_program(&["missing"], &env, &options());
        assert_eq!(result, Err(ProgramError::NotFound));
        assert_invalid(find_program(&[r"bin\agent"], &env, &options()), "relative");
    }
}
