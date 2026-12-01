//! Unit tests: the name rules, setting the values directly, and, on Unix, the login-shell
//! command and the script itself, in every installed shell that could be `/bin/sh`. Both
//! name lists are compared with what those shells do. `tests/rpc_roundtrip/final_env.rs`
//! runs real login shells.

use std::collections::BTreeMap;

use super::*;

/// Any existing absolute path.
fn program() -> std::path::PathBuf {
    std::env::current_exe().unwrap()
}

/// A `Command`'s own environment changes: `Some` is set, and `None` is removed.
fn changes(command: &Command) -> BTreeMap<OsString, Option<OsString>> {
    let envs = command.get_envs();
    envs.map(|(name, value)| (name.to_owned(), value.map(OsStr::to_owned)))
        .collect()
}

fn set(value: &str) -> Option<Option<OsString>> {
    Some(Some(value.into()))
}

#[test]
fn the_lists_are_sorted_valid_and_consistent() {
    for list in [CANNOT_SET, CANNOT_REMOVE] {
        assert!(
            list.is_sorted_by(|a, b| a < b),
            "sorted, with no duplicates"
        );
        for name in list {
            assert_eq!(shell_name(OsStr::new(name)), Ok(*name));
        }
    }
    for name in CANNOT_REMOVE {
        assert!(CANNOT_SET.contains(name), "{name}");
    }
    // The ones that the design names.
    for name in [
        "UID", "PPID", "RANDOM", "SECONDS", "LINENO", "OPTIND", "SHLVL",
    ] {
        assert!(CANNOT_SET.contains(&name), "{name}");
    }
}

/// A host combines a profile's lists, so a repeated name would stop every launch.
#[test]
fn every_built_in_profile_works_with_the_step() {
    let registry = crate::agent::ProfileRegistry::builtin();
    let ids = registry.ids();
    assert!(!ids.is_empty());
    for id in ids {
        let profile = registry.get(&id).unwrap();
        let mut policy = EnvPolicy::default();
        if let Some(name) = profile.config_dir_env() {
            policy.set(name, "/accounts/one");
        }
        let final_env = FinalEnv::new("/final")
            .without_inherited(profile.api_key_env())
            .without_inherited(profile.routing_env())
            .without_inherited(profile.login_storage_env())
            .without_inherited(profile.config_dir_env());
        for shell in [None, Some("/bin/sh")] {
            let command = final_env.command(shell, &program(), [], &policy);
            assert!(command.is_ok(), "{id}: {command:?}");
        }
    }
}

/// This is what Windows always does, and so it's tested everywhere.
#[test]
fn without_a_login_shell_the_same_values_are_set_directly() {
    let mut policy = EnvPolicy::default();
    policy
        .set("CONFIGURED", "first")
        .set("CONFIGURED", "last")
        .set("LISTED", "configured")
        .set("REMOVED", "configured")
        .set("PATH", "/configured")
        .remove("REMOVED")
        .remove("PATH");
    policy.path_prepend.push("/prefix".into());
    let final_env = FinalEnv::new("/final").without_inherited(["LISTED", "INHERITED"]);
    let program = program();
    let args = ["--flag", "two words", "a\nb"];
    let command = final_env.command(None, &program, args, &policy).unwrap();
    assert_eq!(command.get_program(), program.as_os_str());
    assert_eq!(command.get_args().collect::<Vec<_>>(), args);
    let changes = changes(&command);
    let get = |name: &str| changes.get(OsStr::new(name)).cloned();
    assert_eq!(get("CONFIGURED"), set("last"));
    assert_eq!(get("LISTED"), set("configured"));
    assert_eq!(get("REMOVED"), Some(None));
    assert_eq!(get("INHERITED"), Some(None));
    assert_eq!(get("PATH"), set("/final"));
    assert_eq!(changes.len(), 5, "{changes:?}");
}

/// No shell has to keep these names, so only what no process can have is refused.
#[test]
fn without_a_login_shell_only_impossible_names_are_refused() {
    let program = program();
    let build = |policy: &EnvPolicy, final_env: FinalEnv| {
        let command = final_env.command(None, &program, [], policy);
        command.map(|command| changes(&command))
    };
    for name in ["UID", "SHLVL", "A-B", "ProgramFiles(x86)", "é", "1"] {
        let mut policy = EnvPolicy::default();
        policy.set(name, "value");
        let changes = build(&policy, FinalEnv::new("/final")).unwrap();
        assert_eq!(changes.get(OsStr::new(name)).cloned(), set("value"));
        let listed = FinalEnv::new("/final").without_inherited([name]);
        let changes = build(&EnvPolicy::default(), listed).unwrap();
        assert_eq!(changes.get(OsStr::new(name)), Some(&None));
        let twice = FinalEnv::new("/final").without_inherited([name, name]);
        let error = build(&EnvPolicy::default(), twice).unwrap_err();
        assert!(error.to_string().contains(name), "{error}");
        let duplicate = matches!(error, Error::EnvName(EnvNameError::Duplicate { .. }));
        assert!(duplicate, "{error}");
    }
    for name in ["", "=", "KEY=s3cret", "A\0"] {
        let mut setting = EnvPolicy::default();
        setting.set(name, "s3cret");
        let mut removing = EnvPolicy::default();
        removing.remove(name);
        let listed = || FinalEnv::new("/final").without_inherited([name, name]);
        for error in [
            build(&setting, FinalEnv::new("/final")).unwrap_err(),
            build(&removing, FinalEnv::new("/final")).unwrap_err(),
            build(&EnvPolicy::default(), listed()).unwrap_err(),
        ] {
            let invalid = matches!(error, Error::EnvName(EnvNameError::Invalid { .. }));
            assert!(invalid, "{name:?}: {error}");
            assert!(!format!("{error} {error:?}").contains("s3cret"), "{error}");
        }
    }
}

#[test]
fn names_differ_only_by_case_on_windows() {
    let program = program();
    let mut policy = EnvPolicy::default();
    policy.set("Path", "/configured").set("Key", "configured");
    let final_env = FinalEnv::new("/final").without_inherited(["KEY"]);
    let command = final_env.command(None, &program, [], &policy).unwrap();
    let changes = changes(&command);
    let path: Vec<_> = changes
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("PATH"))
        .map(|(_, value)| value.clone().unwrap())
        .collect();
    let key_is_removed = changes.get(OsStr::new("KEY")) == Some(&None);
    if cfg!(windows) {
        assert_eq!(path, ["/final"]);
        assert!(!key_is_removed, "the configured value wins");
    } else {
        assert_eq!(path, ["/final", "/configured"]);
        assert!(key_is_removed);
    }
    let twice = FinalEnv::new("/final").without_inherited(["Key", "KEY"]);
    let result = twice.command(None, &program, [], &EnvPolicy::default());
    assert_eq!(result.is_err(), cfg!(windows));
}

#[test]
fn a_relative_program_is_refused_with_or_without_a_shell() {
    let final_env = FinalEnv::new("/final");
    for program in ["", "agent", "./agent", "bin/agent"] {
        for shell in [None, Some("/bin/sh")] {
            let result = final_env.command(shell, Path::new(program), [], &EnvPolicy::default());
            let error = result.unwrap_err();
            assert!(
                matches!(error, Error::InvalidInput(_)),
                "{program}: {error}"
            );
        }
    }
}

#[cfg(unix)]
mod unix {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    use std::time::Duration;

    use super::*;
    use crate::agent::ShellKind;
    use crate::proc::capture::{Captured, capture};

    #[test]
    fn the_script_is_one_line_of_special_builtins_that_every_shell_kind_can_carry() {
        assert!(!SCRIPT.contains(char::is_control));
        // csh expands `!` even in quotes.
        assert!(!SCRIPT.contains('!'));
        for shell in [ShellKind::Posix, ShellKind::Fish] {
            shell.quote(SCRIPT).unwrap();
        }
        // Nothing else runs, apart from words in messages. `printf` would be one, and so
        // would a working variable.
        let code: String = SCRIPT.split('?').step_by(1).collect::<Vec<_>>().join("?");
        for ordinary in [
            "[", "test ", "printf", "echo", "read ", "command", "local", "env ",
        ] {
            assert!(!code.contains(ordinary), "{ordinary}");
        }
        let assigned: Vec<&str> = SCRIPT
            .match_indices('=')
            .map(|(end, _)| {
                let name = |c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$');
                &SCRIPT[..end][SCRIPT[..end].rfind(name).map_or(0, |i| i + 1)..]
            })
            .collect();
        for name in assigned {
            // The locale variables get their own values back.
            let locale = ["LC_ALL", "LC_CTYPE", "LANG"].contains(&name);
            let known = locale || ["POSIXLY_CORRECT", "$1", "SHELLOPTS"].contains(&name);
            assert!(known, "a working variable: {name}");
        }
    }

    #[test]
    fn the_login_shell_gets_names_as_arguments_and_values_as_temporary_variables() {
        let mut policy = EnvPolicy::default();
        policy
            .set("KEY", "replaced")
            .set("KEY", "s3cret")
            .set("LISTED", "s3cret too")
            .remove("REMOVED")
            .remove("PATH");
        policy.path_prepend.push("/prefix".into());
        let final_env = FinalEnv::new("/s3cret-path").without_inherited(["LISTED", "GONE"]);
        let program = Path::new("/my agents/agent");
        let build = |shell| {
            let args = ["plain", "it's", "これは; touch /tmp/x"];
            final_env
                .command(Some(shell), program, args, &policy)
                .unwrap()
        };
        for shell in ["/bin/zsh", "/usr/bin/fish", "/bin/sh"] {
            let mut seen = Vec::new();
            for _ in 0..2 {
                let command = build(shell);
                assert_eq!(command.get_program(), shell);
                let args: Vec<&str> = command.get_args().map(|a| a.to_str().unwrap()).collect();
                let (line, flags) = args.split_last().unwrap();
                let expected: &[&str] = match shell {
                    "/bin/sh" => &["-c"],
                    _ => &["-l", "-i", "-c"],
                };
                assert_eq!(flags, expected);
                assert!(!line.contains("s3cret"), "{line}");
                // No shell can misread ASCII, whatever its locale.
                assert!(line.is_ascii(), "{line}");
                for text in ["my agents", "plain", "it's", "touch"] {
                    assert!(!line.contains(text), "{text} is in the line: {line}");
                }

                let kind = ShellKind::for_unix_shell(Path::new(shell));
                let script = kind.quote_always(SCRIPT).unwrap();
                let start = format!(
                    "exec /usr/bin/env '-u' 'SHELLOPTS' '/bin/sh' '-c' {script} 'agent-link' "
                );
                let rest = line.strip_prefix(&start).expect("the fixed script");
                let changes = changes(&command);
                let mut temporary: Vec<&str> = changes
                    .keys()
                    .filter_map(|name| name.to_str())
                    .filter(|name| name.starts_with("AGENT_LINK_FINAL_"))
                    .collect();
                temporary.sort_by_key(|name| rest.find(name).expect("an argument"));
                let [key, listed, path, program, plain, its, code] = temporary[..] else {
                    panic!("{temporary:?}");
                };
                // The locale's name shares their random part, and is never set here.
                let prefix = key.rsplit_once('_').unwrap().0;
                let locale = format!("{prefix}_LOCALE");
                assert_eq!(changes.get(OsStr::new(&locale)), None);
                let command = [program, plain, its, code];
                for (i, name) in command.iter().enumerate() {
                    assert_eq!(*name, format!("{prefix}_ARG_{i}"));
                }
                let words = command_words_text(&command.map(String::from));
                let lost = "?agent-link: an argument was lost}";
                assert_eq!(
                    words,
                    format!(
                        "\"${{{program}{lost}\" \"${{{plain}{lost}\" \"${{{its}{lost}\" \"${{{code}{lost}\""
                    )
                );
                let words = kind.quote_always(&words).unwrap();
                let expected = format!(
                    "'REMOVED' 'GONE' '--' 'KEY' '{key}' 'LISTED' '{listed}' 'PATH' '{path}' \
                     '--' '{locale}' {words} '{program} {plain} {its} {code}'"
                );
                assert_eq!(rest, expected);
                let get = |name: &str| changes.get(OsStr::new(name)).cloned();
                assert_eq!(get(program), set("/my agents/agent"));
                assert_eq!(get(plain), set("plain"));
                assert_eq!(get(its), set("it's"));
                assert_eq!(get(code), set("これは; touch /tmp/x"));
                assert_eq!(get(key), set("s3cret"));
                assert_eq!(get(listed), set("s3cret too"));
                assert_eq!(get(path), set("/s3cret-path"));
                // Startup files get the policy as before, without the listed names.
                assert_eq!(get("KEY"), set("s3cret"));
                assert_eq!(get("LISTED"), set("s3cret too"));
                assert_eq!(get("REMOVED"), Some(None));
                assert_eq!(get("GONE"), Some(None));
                assert_eq!(get("PATH"), set("/prefix"));
                assert_eq!(get("SHELLOPTS"), Some(None));
                assert_eq!(changes.len(), 13, "{changes:?}");
                for name in [key, listed, path, program, plain, its, code] {
                    assert!(shell_name(OsStr::new(name)).is_ok() && !name.ends_with("PATH"));
                    assert!(!seen.contains(&name.to_owned()), "{name} was used before");
                    seen.push(name.to_owned());
                }
            }
        }

        // Only the final `PATH` gets a temporary variable, not the configured one.
        let mut configured = EnvPolicy::default();
        configured.set("PATH", "/configured");
        let command = final_env.command(Some("/bin/sh"), program, [], &configured);
        let changes = changes(&command.unwrap());
        assert_eq!(
            changes.get(OsStr::new("PATH")),
            Some(&Some("/configured".into()))
        );
        let temporary: Vec<_> = changes
            .iter()
            .filter(|(name, _)| name.to_string_lossy().starts_with("AGENT_LINK_FINAL_"))
            .map(|(_, value)| value.clone().unwrap())
            .collect();
        // The other one holds the program's path.
        assert_eq!(temporary, ["/s3cret-path", "/my agents/agent"]);

        let not_utf8 = OsString::from_vec(b"/agent\xff".to_vec());
        let result = final_env.command(Some("/bin/sh"), Path::new(&not_utf8), [], &policy);
        assert!(matches!(result, Err(Error::InvalidInput(_))));
        // Control characters are refused, as they were when arguments were on the line.
        for (program, arg) in [("/agent\n", "x"), ("/agent", "a\nb"), ("/agent", "\u{1b}")] {
            let result = final_env.command(Some("/bin/sh"), Path::new(program), [arg], &policy);
            assert!(matches!(result, Err(Error::InvalidInput(_))), "{arg:?}");
            assert!(
                final_env
                    .command(None, Path::new(program), [arg], &policy)
                    .is_ok()
            );
        }
        let direct = final_env.command(None, Path::new(&not_utf8), [], &policy);
        assert_eq!(direct.unwrap().get_program(), not_utf8);
    }

    /// `/bin/sh` never gets `SHELLOPTS`, so the script has nothing to remove, which Bash
    /// would refuse. A launch can remove it, as a lookup can, but never set it.
    #[test]
    fn shellopts_can_be_removed_but_never_set() {
        let program = program();
        let mut removing = EnvPolicy::default();
        removing.remove("SHELLOPTS");
        let plain = EnvPolicy::default();
        let listed = || FinalEnv::new("/final").without_inherited(["SHELLOPTS"]);
        for (policy, final_env) in [(&removing, FinalEnv::new("/final")), (&plain, listed())] {
            for shell in ["/bin/zsh", "/bin/sh"] {
                let command = final_env.command(Some(shell), &program, [], policy);
                let command = command.unwrap();
                let line = command.get_args().last().unwrap().to_str().unwrap();
                let kind = ShellKind::for_unix_shell(Path::new(shell));
                let script = kind.quote_always(SCRIPT).unwrap();
                let start = format!(
                    "exec /usr/bin/env '-u' 'SHELLOPTS' '/bin/sh' '-c' {script} 'agent-link' "
                );
                let rest = line.strip_prefix(&start).expect("the fixed script");
                assert!(rest.starts_with("'--' 'PATH' "), "a removal: {rest}");
                let removed = changes(&command).get(OsStr::new("SHELLOPTS")).cloned();
                assert_eq!(removed, Some(None), "{shell}");
            }
            let direct = final_env.command(None, &program, [], policy).unwrap();
            assert_eq!(changes(&direct).get(OsStr::new("SHELLOPTS")), Some(&None));
        }
        let mut setting = EnvPolicy::default();
        setting.set("SHELLOPTS", "xtrace");
        for final_env in [FinalEnv::new("/final"), listed()] {
            let result = final_env.command(Some("/bin/sh"), &program, [], &setting);
            let refused = EnvNameError::CannotSet {
                name: "SHELLOPTS".into(),
            };
            assert!(
                matches!(&result, Err(Error::EnvName(error)) if *error == refused),
                "{result:?}"
            );
        }
    }

    /// `Command` doesn't show that its environment was cleared, so this starts one.
    #[test]
    fn setting_the_values_directly_follows_the_whole_policy() {
        let mut policy = EnvPolicy {
            inherit: false,
            ..EnvPolicy::default()
        };
        policy.set("KEY", "a value\n").set("LISTED", "configured");
        let final_env = FinalEnv::new("/final").without_inherited(["LISTED"]);
        let env = Path::new("/usr/bin/env");
        let mut command = final_env.command(None, env, ["-0"], &policy).unwrap();
        let expected = [
            ("KEY", &b"a value\n"[..]),
            ("LISTED", b"configured"),
            ("PATH", b"/final"),
        ];
        let expected = expected.map(|(name, value)| (name.to_owned(), value.to_vec()));
        assert_eq!(run(&mut command), Some(expected.into()));

        policy.inherit = true;
        let mut command = final_env.command(None, env, ["-0"], &policy).unwrap();
        let got = run(&mut command).unwrap();
        assert!(got.contains_key("CARGO_PKG_NAME"), "inherited from Cargo");
        assert_eq!(got["PATH"], b"/final");
    }

    /// A shell that could be `/bin/sh`.
    struct Sh {
        path: &'static str,
        args: &'static [&'static str],
        kind: &'static str,
    }

    /// Every one that is installed, including each Bash, started as `sh`.
    fn shells() -> Vec<Sh> {
        let all = [
            ("/bin/sh", &[][..], "sh"),
            ("/bin/bash", &[], "bash"),
            ("/opt/homebrew/bin/bash", &[], "bash"),
            ("/usr/local/bin/bash", &[], "bash"),
            ("/bin/dash", &[], "dash"),
            ("/bin/ksh", &[], "ksh"),
            ("/bin/zsh", &["--emulate", "sh"], "zsh"),
            ("/bin/busybox", &["sh"], "busybox"),
        ];
        let mut shells = Vec::new();
        for (path, args, kind) in all {
            if Path::new(path).exists() {
                shells.push(Sh { path, args, kind });
            } else {
                eprintln!("skipped: {path} is not installed");
            }
        }
        shells
    }

    /// Runs `check` for every installed shell at the same time, because these tests start
    /// thousands of processes.
    fn in_every_shell<T: Send>(check: impl Fn(&Sh) -> T + Sync) -> Vec<T> {
        let (check, shells) = (&check, &shells());
        std::thread::scope(|scope| {
            let threads: Vec<_> = shells
                .iter()
                .map(|sh| scope.spawn(move || check(sh)))
                .collect();
            let results = threads.into_iter().map(|thread| thread.join());
            results
                .map(|result| result.unwrap_or_else(|panic| std::panic::resume_unwind(panic)))
                .collect()
        })
    }

    fn bashes() -> impl Iterator<Item = Sh> {
        shells().into_iter().filter(|sh| sh.kind == "bash")
    }

    type Vars = BTreeMap<String, Vec<u8>>;

    impl Sh {
        fn command(&self) -> Command {
            let mut command = Command::new(self.path);
            if self.kind == "bash" {
                command.arg0("sh");
            }
            command.args(self.args).env_clear();
            command
        }

        /// The script, with `/usr/bin/env -0` as its program, and nothing checked first.
        fn script(&self, remove: &[&str], set: &[(&str, &[u8])]) -> Command {
            let args = ["/usr/bin/env", "-0"].map(String::from);
            self.script_with(remove, set, &args)
        }

        /// The script, with any program and arguments.
        fn script_with(
            &self,
            remove: &[&str],
            set: &[(&str, &[u8])],
            program: &[String],
        ) -> Command {
            self.under_script(SCRIPT, remove, set, program)
        }

        fn under_script(
            &self,
            script: &str,
            remove: &[&str],
            set: &[(&str, &[u8])],
            program: &[String],
        ) -> Command {
            let mut command = self.command();
            // With nothing else left, "no variables" would look like "didn't start".
            command.env("STARTED", "yes");
            command.args(["-c", script, "agent-link"]).args(remove);
            command.arg("--");
            for (i, (name, value)) in set.iter().enumerate() {
                let temporary = format!("TEMPORARY_{i}");
                command.args([name, temporary.as_str()]);
                command.env(temporary, OsStr::from_bytes(value));
            }
            command.args(["--", "TEMPORARY_LOCALE"]);
            // The program and its arguments are never words of the line.
            let names: Vec<String> = (0..program.len())
                .map(|i| format!("TEMPORARY_ARG_{i}"))
                .collect();
            command.args([command_words_text(&names), names.join(" ")]);
            command.envs(names.iter().zip(program));
            command
        }
    }

    /// Runs the command. A shell that gets stuck fails the test.
    fn output(command: &mut Command) -> Captured {
        let what = format!("{:?}", command.get_program());
        let mut command = std::mem::replace(command, Command::new(""));
        command.stdin(Stdio::null());
        let output = capture(command, Duration::from_secs(60), 1024 * 1024).unwrap();
        output.unwrap_or_else(|| panic!("{what} didn't finish"))
    }

    fn stderr(output: &Captured) -> String {
        String::from_utf8_lossy(&output.stderr.bytes).into_owned()
    }

    /// What the program got, or `None` if it didn't start.
    fn vars(output: &Captured) -> Option<Vars> {
        let stdout = &output.stdout.bytes;
        let entries = stdout.split(|b| *b == 0).filter(|e| !e.is_empty());
        let vars: Vars = entries
            .map(|entry| {
                let end = entry.iter().position(|b| *b == b'=').expect("a name");
                let name = String::from_utf8_lossy(&entry[..end]).into_owned();
                (name, entry[end + 1..].to_vec())
            })
            .collect();
        (output.code == Some(0) && !vars.is_empty()).then_some(vars)
    }

    fn run(command: &mut Command) -> Option<Vars> {
        vars(&output(command))
    }

    /// Each byte on its own, and next to others that matter, and text that shells could
    /// read as syntax.
    fn values() -> Vec<Vec<u8>> {
        let mut values: Vec<Vec<u8>> = [
            &b""[..],
            b"two words \n\n",
            b"it's \"quoted\" $HOME $(echo x) `echo x` \\",
            b"* ? [a-z] [!a]* ~ ~/x a=~/x:~ {a,b}",
            b"--",
            b"\x01\x7f\x01",
        ]
        .map(<[u8]>::to_vec)
        .into();
        for b in 1..=255 {
            values.extend([
                vec![b],
                vec![b'a', b, b'*'],
                vec![b, b],
                vec![b'\\', b],
                vec![b, b'\\'],
                vec![0xe3, b],
            ]);
        }
        values
    }

    /// In some locales, Bash 3.2 compares some of these values wrongly, and ksh can't parse
    /// what comes next. Locales that aren't installed act like `C`.
    #[test]
    fn every_byte_is_kept_in_every_shell_and_locale() {
        let values = values();
        in_every_shell(|sh| {
            for locale in [
                "C",
                "en_US.UTF-8",
                "ja_JP.SJIS",
                "zh_TW.Big5",
                "zh_CN.GB18030",
            ] {
                for chunk in values.chunks(100) {
                    let names: Vec<String> = (0..chunk.len()).map(|i| format!("V{i}")).collect();
                    let names = names.iter().map(String::as_str);
                    let mut set: Vec<(&str, &[u8])> =
                        names.zip(chunk.iter().map(Vec::as_slice)).collect();
                    // Some values come before the locale changes, and some after.
                    set.insert(chunk.len() / 2, ("LC_ALL", locale.as_bytes()));
                    for inherited in [locale, "C"] {
                        let what = format!("{} {locale} from {inherited}", sh.path);
                        let output = output(sh.script(&[], &set).env("LC_ALL", inherited));
                        let got =
                            vars(&output).unwrap_or_else(|| panic!("{what}: {}", stderr(&output)));
                        for (name, value) in &set {
                            let got = got.get(*name).map(Vec::as_slice);
                            assert_eq!(got, Some(*value), "{what} {name}");
                        }
                        let left = got.keys().find(|name| name.starts_with("TEMPORARY"));
                        assert_eq!(left, None, "{what}");
                    }
                }
            }
        });
    }

    /// Every variable that `sh` itself has, without any from outside.
    fn own_variables(sh: &Sh) -> Vec<String> {
        let output = output(sh.command().args(["-c", "set"]));
        let text = String::from_utf8_lossy(&output.stdout.bytes).into_owned();
        let names = text.lines().filter_map(|line| line.split_once('='));
        names
            .map(|(name, _)| name.to_owned())
            .filter(|name| shell_name(OsStr::new(name)).is_ok())
            .collect()
    }

    /// Names with a special meaning in at least one shell, which `set` might not show.
    const OTHERS: &[&str] = &[
        "BASH_ARGV0",
        "BASH_COMPAT",
        "BASH_ENV",
        "BASH_TRAPSIG",
        "CDPATH",
        "CHILD_MAX",
        "COLUMNS",
        "COMP_WORDBREAKS",
        "EDITOR",
        "ENV",
        "ERRNO",
        "FCEDIT",
        "FIGNORE",
        "FPATH",
        "FUNCNEST",
        "GLOBIGNORE",
        "GLOBSORT",
        "HISTCHARS",
        "HISTCONTROL",
        "HISTFILE",
        "HISTSIZE",
        "HOME",
        "HOSTNAME",
        "IFS",
        "IGNOREEOF",
        "JOBMAX",
        "KEYBOARD_HACK",
        "LANG",
        "LC_ALL",
        "LC_COLLATE",
        "LC_CTYPE",
        "LC_MESSAGES",
        "LC_NUMERIC",
        "LC_TIME",
        "LINES",
        "LOGNAME",
        "MAIL",
        "MAILCHECK",
        "MAILPATH",
        "MAPFILE",
        "MODULE_PATH",
        "NULLCMD",
        "OLDPWD",
        "OPTARG",
        "OPTERR",
        "PATH",
        "POSIXLY_CORRECT",
        "PS1",
        "PS2",
        "PS3",
        "PS4",
        "PWD",
        "REPLY",
        "SAVEHIST",
        "SHELL",
        "TERM",
        "TIMEFMT",
        "TIMEFORMAT",
        "TMOUT",
        "TMPDIR",
        "TRY_BLOCK_ERROR",
        "TRY_BLOCK_INTERRUPT",
        "TZ",
        "USER",
        "VISUAL",
        "ZLE_RPROMPT_INDENT",
        "argv",
        "cdpath",
        "histchars",
        "i",
        "path",
        "pipestatus",
        "prompt",
        "status",
    ];

    /// Setting these has a side effect instead, which the next tests check.
    const SIDE_EFFECTS: &[&str] = &[
        "BASH_XTRACEFD",
        "HISTFILESIZE",
        "IFS",
        "REPORTMEMORY",
        "REPORTTIME",
    ];

    /// What one shell does with every name that is special in any of them.
    #[derive(Default)]
    struct Found {
        /// Names that a list should have had.
        wrong: Vec<String>,
        not_set: Vec<String>,
        not_removed: Vec<String>,
    }

    fn check_names(sh: &Sh) -> Found {
        let mut found = Found::default();
        let mut names = own_variables(sh);
        names.extend(OTHERS.iter().chain(CANNOT_SET).map(|name| name.to_string()));
        names.sort();
        names.dedup();
        names.retain(|name| !SIDE_EFFECTS.contains(&name.as_str()));
        for name in names {
            for value in ["7", "x", "007"] {
                let got = run(&mut sh.script(&[], &[(&name, value.as_bytes())]));
                let kept = got.as_ref().and_then(|vars| vars.get(&name));
                if kept.is_some_and(|kept| kept == value.as_bytes()) {
                    continue;
                }
                found.not_set.push(name.clone());
                // Only numbers and locales, only in these shells, and the program never
                // starts with a changed one.
                let is_locale = name == "LANG" || name.starts_with("LC_");
                let is_rare = ["zsh", "ksh"].contains(&sh.kind);
                let is_stopped = got.is_none() && is_rare && (value != "7" || is_locale);
                if !is_stopped && !CANNOT_SET.contains(&name.as_str()) {
                    let text = format!("{}: {name}={value}: {got:?}", sh.path);
                    found.wrong.push(text);
                }
            }
            for inherited in [None, Some("7")] {
                let mut command = sh.script(&[&name], &[]);
                if let Some(value) = inherited {
                    command.env(&name, value);
                }
                if run(&mut command).is_some_and(|vars| !vars.contains_key(&name)) {
                    continue;
                }
                found.not_removed.push(name.clone());
                if !CANNOT_REMOVE.contains(&name.as_str()) {
                    let text = format!("{}: removing {name}={inherited:?}", sh.path);
                    found.wrong.push(text);
                }
            }
        }
        found
    }

    /// The main check of both lists, against every installed shell:
    /// - A name that isn't listed keeps its value and can be removed, or the launch stops.
    /// - A listed name can't be set or removed in at least one shell, so each one belongs.
    #[test]
    fn the_lists_match_what_every_installed_shell_does() {
        let found = in_every_shell(check_names);
        let wrong: Vec<&String> = found.iter().flat_map(|found| &found.wrong).collect();
        assert!(wrong.is_empty(), "not listed: {wrong:#?}");

        // Some names have a meaning only in one of these.
        let has_all = ["zsh", "ksh"]
            .iter()
            .all(|kind| shells().iter().any(|sh| sh.kind == *kind));
        let has_bash_5 = bashes().any(|sh| own_variables(&sh).iter().any(|n| n == "BASHOPTS"));
        let not_set: Vec<&String> = found.iter().flat_map(|found| &found.not_set).collect();
        let not_removed: Vec<&String> = found.iter().flat_map(|found| &found.not_removed).collect();
        for (list, not_kept) in [(CANNOT_SET, not_set), (CANNOT_REMOVE, not_removed)] {
            for name in list.iter().filter(|name| !SIDE_EFFECTS.contains(name)) {
                if !not_kept.iter().any(|other| other == name) {
                    assert!(!has_all || !has_bash_5, "no shell needs {name} in the list");
                    eprintln!("not checked: no installed shell needs {name} in the list");
                }
            }
        }
    }

    /// Why `HISTFILESIZE` is listed. Removing it is safe.
    #[test]
    fn bash_would_cut_down_the_users_history_file() {
        let dir = tempfile::tempdir().unwrap();
        let history = dir.path().join("history");
        let text = "one\ntwo\nthree\n";
        for sh in bashes() {
            std::fs::write(&history, text).unwrap();
            let mut command = sh.script(&[], &[("HISTFILESIZE", b"1")]);
            output(command.env("HISTFILE", &history));
            let left = std::fs::read_to_string(&history).unwrap();
            assert_eq!(left, "three\n", "{}: it's no longer needed", sh.path);

            std::fs::write(&history, text).unwrap();
            let mut command = sh.script(&["HISTFILESIZE"], &[("HISTSIZE", b"1")]);
            command.env("HISTFILE", &history).env("HISTFILESIZE", "1");
            assert!(run(&mut command).is_some(), "{}", sh.path);
            assert_eq!(std::fs::read_to_string(&history).unwrap(), text);
        }
    }

    /// Why `BASH_XTRACEFD` is listed.
    #[test]
    fn some_bash_versions_would_close_the_programs_output() {
        let mut closed = false;
        let mut any_new = false;
        for sh in bashes() {
            any_new |= own_variables(&sh).iter().any(|name| name == "BASHOPTS");
            let mut command = sh.script(&["BASH_XTRACEFD"], &[]);
            closed |= run(command.env("BASH_XTRACEFD", "1")).is_none();
        }
        if any_new {
            assert!(closed, "BASH_XTRACEFD is no longer needed");
        } else {
            eprintln!("not checked: only older versions of Bash are installed");
        }
    }

    /// Why `IFS` is listed: Bash 3.2 splits arguments by some values. Shells ignore an
    /// inherited one, and removing it is safe.
    #[test]
    fn ifs_would_split_arguments_and_is_never_inherited() {
        let program = ["/usr/bin/env", "-0", "A=don't stop' --extra", "B=b"].map(String::from);
        let mut split = false;
        for sh in shells() {
            let mut command = sh.script_with(&[], &[("IFS", b"'")], &program);
            let got = run(&mut command);
            split |=
                got.is_none_or(|vars| vars.get("A").is_none_or(|a| a != b"don't stop' --extra"));

            let mut command = sh.script_with(&["IFS"], &[("KEY", b"final")], &program);
            let got = run(command.env("IFS", "'")).expect(sh.path);
            assert_eq!(got["A"], b"don't stop' --extra", "{}", sh.path);
            assert_eq!(got["B"], b"b", "{}", sh.path);

            let mut command = sh.command();
            command
                .args(["-c", "x=a:b; set -- $x; echo $#"])
                .env("IFS", ":");
            let inherited = output(&mut command).stdout.bytes;
            assert_eq!(inherited, b"1\n", "{} uses an inherited IFS", sh.path);
        }
        let has_bash_3 = bashes().any(|sh| !own_variables(&sh).iter().any(|n| n == "BASHOPTS"));
        if has_bash_3 {
            assert!(split, "IFS is no longer needed in the list");
        } else {
            eprintln!("not checked: Bash 3 isn't installed");
        }
    }

    /// Why `REPORTMEMORY` and `REPORTTIME` are listed: Zsh prints values that it can't read
    /// as numbers, after the script has stopped hiding errors. Removing them is safe.
    #[test]
    fn zsh_would_print_report_values() {
        for sh in shells() {
            for name in ["REPORTMEMORY", "REPORTTIME"] {
                for value in ["/s3cret", "1 s3cret"] {
                    let printed = output(&mut sh.script(&[], &[(name, value.as_bytes())]));
                    let shown = stderr(&printed).contains("s3cret");
                    assert_eq!(shown, sh.kind == "zsh", "{} {name}={value}", sh.path);
                }
                let mut command = sh.script(&[name], &[("KEY", b"final")]);
                let removed = output(command.env(name, "1000000"));
                let got = vars(&removed).expect(sh.path);
                assert!(!got.contains_key(name), "{} {name}", sh.path);
            }
        }
    }

    /// Text that Bash joins, splits or changes in some locales when it expands `"$@"`: each
    /// letter alone, before another one, and before an ASCII letter. `env` sets each
    /// argument as a variable, so a joined or changed one shows up there.
    #[test]
    fn every_argument_is_kept_in_every_shell_and_locale() {
        let letters = ['\u{a1}'..='\u{17f}', '\u{800}'..='\u{13ff}', 'ぁ'..='ヺ']
            .into_iter()
            .chain(['一'..='凿', '가'..='꿿'])
            .flatten();
        let letters: Vec<char> = letters.collect();
        let mut texts = ["", "これはテストです", "--resume=id", "it's \"q\" $HOME *"]
            .map(String::from)
            .to_vec();
        texts.extend(
            letters
                .iter()
                .flat_map(|c| [format!("{c}"), format!("{c}x")]),
        );
        texts.extend(
            letters
                .windows(2)
                .map(|pair| format!("{}{}", pair[0], pair[1])),
        );
        // Small enough for Linux, where one argument of a process can't be over 128 KiB:
        // the text that reads the variables is one argument.
        let chunks: Vec<Vec<String>> = texts
            .chunks(1000)
            .map(|chunk| {
                let args = chunk.iter().enumerate();
                let start = ["/usr/bin/env", "-0"].map(String::from);
                start
                    .into_iter()
                    .chain(args.map(|(i, text)| format!("A{i}={text}")))
                    .collect()
            })
            .collect();
        in_every_shell(|sh| {
            for locale in [
                "C",
                "en_US.UTF-8",
                "ja_JP.SJIS",
                "ja_JP.eucJP",
                "zh_TW.Big5",
                "zh_CN.GB18030",
                "ko_KR.eucKR",
            ] {
                for (name, configured) in [("LC_ALL", true), ("LC_CTYPE", false), ("LANG", false)] {
                    for program in &chunks {
                        let what = format!("{} {name}={locale}", sh.path);
                        let set = [(name, locale.as_bytes())];
                        let set = if configured { &set[..] } else { &[] };
                        let mut command = sh.script_with(&[], set, program);
                        if !configured {
                            command.env(name, locale);
                        }
                        let output = output(&mut command);
                        let got =
                            vars(&output).unwrap_or_else(|| panic!("{what}: {}", stderr(&output)));
                        for arg in &program[2..] {
                            let (arg, text) = arg.split_once('=').unwrap();
                            let kept = got.get(arg).map(Vec::as_slice);
                            assert_eq!(kept, Some(text.as_bytes()), "{what} {arg}");
                        }
                        let is_arg = |name: &String| {
                            let number = name.strip_prefix('A');
                            number.is_some_and(|number| number.parse::<usize>().is_ok())
                        };
                        let count = got.keys().filter(|name| is_arg(name)).count();
                        assert_eq!(count, program.len() - 2, "{what}");
                    }
                }
            }
        });
    }

    /// Only the variable that decides the locale changes, and only while `"$@"` is expanded.
    #[test]
    fn the_locale_variables_are_never_changed_or_printed() {
        const NAMES: [&str; 3] = ["LC_ALL", "LC_CTYPE", "LANG"];
        let values = [
            None,
            Some(""),
            Some("C"),
            Some("ja_JP.SJIS"),
            Some("/s3cret"),
        ];
        let mut states = Vec::new();
        for all in values {
            for ctype in values {
                states.extend(values.map(|lang| [all, ctype, lang]));
            }
        }
        in_every_shell(|sh| {
            for state in &states {
                for configured in [false, true] {
                    for options in ["", "allexport"] {
                        let state: Vec<(&str, &str)> = NAMES
                            .into_iter()
                            .zip(*state)
                            .filter_map(|(name, value)| Some((name, value?)))
                            .collect();
                        let what = format!("{} {state:?} {configured} {options}", sh.path);
                        let set: Vec<(&str, &[u8])> =
                            state.iter().map(|(n, v)| (*n, v.as_bytes())).collect();
                        let mut command = sh.script(&[], if configured { &set } else { &[] });
                        if !configured {
                            command.envs(state.iter().copied());
                        }
                        if !options.is_empty() {
                            command.env("SHELLOPTS", options);
                        }
                        let printed = output(&mut command);
                        let unusable = state.iter().any(|(_, value)| value.contains("s3cret"));
                        // A shell can print an inherited one as it starts, before the script.
                        assert!(
                            !configured || !stderr(&printed).contains("s3cret"),
                            "{what}: {}",
                            stderr(&printed)
                        );
                        let Some(got) = vars(&printed) else {
                            // ksh refuses to set some locales, which stops the launch.
                            let refused = sh.kind == "ksh" && configured && unusable;
                            assert!(refused, "{what}: {}", stderr(&printed));
                            continue;
                        };
                        if sh.kind == "ksh" && unusable {
                            continue;
                        }
                        let kept: Vec<(&str, &str)> = NAMES
                            .into_iter()
                            .filter_map(|n| Some((n, std::str::from_utf8(got.get(n)?).unwrap())))
                            .collect();
                        assert_eq!(kept, state, "{what}");
                        let left = got.keys().find(|name| name.starts_with("TEMPORARY"));
                        assert_eq!(left, None, "{what}");
                    }
                }
            }
        });
    }

    /// If a shell can't use a new locale, it can keep the one that it had, which can change
    /// arguments. It still mustn't print the new one.
    #[test]
    fn an_unusable_locale_after_a_usable_one_changes_no_argument() {
        let texts = ["これはテストです", "--resume=id", "\u{80f}x", "end"];
        let start = ["/usr/bin/env", "-0"].map(String::from);
        let args = texts
            .iter()
            .enumerate()
            .map(|(i, text)| format!("A{i}={text}"));
        let program: Vec<String> = start.into_iter().chain(args).collect();
        for sh in shells() {
            for locale in ["ja_JP.SJIS", "ja_JP.eucJP"] {
                for inherited in ["LC_ALL", "LC_CTYPE", "LANG"] {
                    for configured in ["LC_ALL", "LC_CTYPE", "LANG"] {
                        for options in ["", "allexport"] {
                            let what = format!("{} {inherited}={locale} {configured}", sh.path);
                            let set: [(&str, &[u8]); 1] = [(configured, b"/s3cret")];
                            let mut command = sh.script_with(&[], &set, &program);
                            command.env(inherited, locale);
                            if !options.is_empty() {
                                command.env("SHELLOPTS", options);
                            }
                            let output = output(&mut command);
                            assert!(!stderr(&output).contains("s3cret"), "{what}");
                            let Some(got) = vars(&output) else {
                                assert_eq!(sh.kind, "ksh", "{what}: {}", stderr(&output));
                                continue;
                            };
                            for (i, text) in texts.iter().enumerate() {
                                let kept = got.get(&format!("A{i}")).map(Vec::as_slice);
                                assert_eq!(kept, Some(text.as_bytes()), "{what} A{i}");
                            }
                            assert_eq!(got[configured], b"/s3cret", "{what}");
                            let left = got.keys().find(|name| name.starts_with("TEMPORARY"));
                            assert_eq!(left, None, "{what}");
                        }
                    }
                }
            }
        }
    }

    /// With `execfail`, Bash doesn't exit if `exec` fails. The script must not go on and
    /// run the program's first argument instead.
    #[test]
    fn a_failed_exec_never_runs_an_argument() {
        let program = ["/nowhere/agent", "/usr/bin/env", "-0"].map(String::from);
        for sh in shells() {
            for locale in ["", "C", "en_US.UTF-8", "ja_JP.SJIS"] {
                for bash_options in ["", "execfail"] {
                    let mut command = sh.script_with(&[], &[("KEY", b"final")], &program);
                    if !locale.is_empty() {
                        command.env("LANG", locale);
                    }
                    if !bash_options.is_empty() {
                        command.env("BASHOPTS", bash_options);
                    }
                    let failed = output(&mut command);
                    let what = format!("{} {locale:?} {bash_options:?}", sh.path);
                    assert_eq!(vars(&failed), None, "{what}");
                    assert!(
                        matches!(failed.code, Some(126 | 127)),
                        "{what}: {:?}",
                        failed.code
                    );
                    assert!(stderr(&failed).contains("/nowhere/agent"), "{what}");
                }
            }
        }
    }

    /// A value that a shell would change, and a temporary variable that is gone.
    #[test]
    fn the_program_never_starts_with_a_changed_or_lost_value() {
        for sh in shells() {
            let changed: &[(&str, &[u8])] = match sh.kind {
                "zsh" => &[("COLUMNS", b"007"), ("LINES", b"s3cret")],
                "ksh" => &[("LC_ALL", b"s3cret"), ("LANG", b"s3cret"), ("TMOUT", b"x")],
                _ => &[],
            };
            for value in changed {
                let set = &[("KEY", &b"s3cret"[..]), *value];
                let output = output(&mut sh.script(&[], set));
                assert_eq!(vars(&output), None, "{}", sh.path);
                let stderr = stderr(&output);
                let name = set[1].0;
                let message = format!("agent-link: /bin/sh cannot keep {name}");
                assert!(stderr.contains(&message), "{}: {stderr}", sh.path);
                assert!(!stderr.contains("s3cret"), "{}: {stderr}", sh.path);
            }
            for lost in ["TEMPORARY_0", "TEMPORARY_1"] {
                let mut command = sh.script(&[], &[("KEY", b"s3cret"), ("OTHER", b"")]);
                let output = output(command.env_remove(lost));
                assert_eq!(vars(&output), None, "{} {lost}", sh.path);
                let stderr = stderr(&output);
                let message = stderr.contains("agent-link: the value of ");
                assert!(
                    message && !stderr.contains("s3cret"),
                    "{}: {stderr}",
                    sh.path
                );
            }
            // The program's path or an argument is gone, with or without a locale.
            for lost in ["TEMPORARY_ARG_0", "TEMPORARY_ARG_1"] {
                for locale in [None, Some("ja_JP.SJIS"), Some("/unusable")] {
                    let mut command = sh.script(&[], &[("KEY", b"s3cret")]);
                    if let Some(locale) = locale {
                        command.env("LC_ALL", locale);
                    }
                    let output = output(command.env_remove(lost));
                    let what = format!("{} {lost} {locale:?}", sh.path);
                    assert_eq!(vars(&output), None, "{what}");
                    assert_ne!(output.code, Some(0), "{what}");
                    let stderr = stderr(&output);
                    let message = stderr.contains("agent-link: an argument was lost");
                    assert!(message && !stderr.contains("s3cret"), "{what}: {stderr}");
                }
            }
            // This can't happen with the lists, but the program still mustn't start.
            if sh.kind == "bash" {
                let output = output(&mut sh.script(&["SHELLOPTS"], &[]));
                assert_eq!(vars(&output), None, "{}", sh.path);
                let message = "agent-link: /bin/sh cannot remove SHELLOPTS";
                assert!(stderr(&output).contains(message), "{}", sh.path);
            }
        }
    }

    /// A host that ignores `SIGCHLD` passes that on. The checks need a subshell's status.
    #[test]
    fn an_ignored_sigchld_changes_nothing() {
        for sh in shells() {
            let ignoring = |set: &[(&str, &[u8])]| {
                let mut command = sh.script(&[], set);
                // SAFETY: `signal` is async-signal-safe.
                unsafe {
                    command.pre_exec(|| {
                        libc::signal(libc::SIGCHLD, libc::SIG_IGN);
                        Ok(())
                    });
                }
                command
            };
            let set: [(&str, &[u8]); 2] = [("KEY", b"a value"), ("LC_ALL", b"C")];
            let got = run(&mut ignoring(&set)).unwrap_or_else(|| panic!("{}", sh.path));
            assert_eq!(got["KEY"], b"a value", "{}", sh.path);
            let lost = run(ignoring(&set).env_remove("TEMPORARY_1"));
            assert_eq!(lost, None, "{}", sh.path);
        }
    }

    /// Bash and ksh print some values that they can't use.
    #[test]
    fn values_are_never_printed() {
        for sh in shells() {
            for name in [
                "LC_ALL",
                "LANG",
                "LC_CTYPE",
                "BASH_COMPAT",
                "TMOUT",
                "COLUMNS",
                "KEY",
            ] {
                for also_remove in [&[][..], &["LC_ALL"]] {
                    let remove = if name == "LC_ALL" { &[] } else { also_remove };
                    let output = output(&mut sh.script(remove, &[(name, b"s3cret")]));
                    let stderr = stderr(&output);
                    assert!(!stderr.contains("s3cret"), "{} {name}: {stderr}", sh.path);
                }
            }
        }
    }

    /// The trace of `set +x` itself expands `PS4`.
    #[test]
    fn an_inherited_xtrace_shows_nothing() {
        for sh in bashes() {
            for trace_to in [None, Some("1"), Some("2")] {
                let mut command = sh.script(&["REMOVED"], &[("KEY", b"s3cret")]);
                command
                    .env("SHELLOPTS", "xtrace:verbose")
                    .env("PS4", "+ $KEY $TEMPORARY_0 ")
                    .env("KEY", "s3cret")
                    .env("REMOVED", "s3cret");
                if let Some(fd) = trace_to {
                    command.env("BASH_XTRACEFD", fd);
                }
                let traced = output(&mut command);
                let what = format!("{} {trace_to:?}", sh.path);
                let shown = stderr(&traced);
                assert!(!shown.contains("s3cret"), "{what}: {shown}");
                let vars = vars(&traced).expect("the program");
                assert_eq!(vars["KEY"], b"s3cret", "{what}");
                // The program prints `PS4` itself, as one of its variables.
                let stdout = String::from_utf8_lossy(&traced.stdout.bytes);
                let shown = stdout.replace("PS4=+ ", "");
                assert!(!shown.contains("+ "), "{what}: {shown}");

                // The trace really was on: without the script, it shows the value.
                let mut plain = sh.command();
                plain.args(["-c", "set +x"]).env("SHELLOPTS", "xtrace");
                plain.env("PS4", "+ $KEY ").env("KEY", "s3cret");
                let stderr = plain.output().unwrap().stderr;
                assert!(
                    String::from_utf8_lossy(&stderr).contains("s3cret"),
                    "{what}"
                );
            }
        }
    }

    /// The result is right with every option, and `SHELLOPTS` still lists it, except for
    /// `xtrace`, and `posix`, which Bash always adds here. With `noexec`, nothing runs.
    #[test]
    fn no_inherited_option_changes_the_result_or_what_the_program_inherits() {
        for option in [
            "allexport",
            "braceexpand",
            "emacs",
            "errexit",
            "errtrace",
            "functrace",
            "hashall",
            "histexpand",
            "history",
            "ignoreeof",
            "interactive-comments",
            "keyword",
            "monitor",
            "noclobber",
            "noexec",
            "noglob",
            "nolog",
            "notify",
            "nounset",
            "onecmd",
            "physical",
            "pipefail",
            "posix",
            "privileged",
            "verbose",
            "vi",
            "xtrace",
            "allexport:errexit:nounset:xtrace",
        ] {
            for sh in shells() {
                let what = format!("{} {option}", sh.path);
                let set: [(&str, &[u8]); 2] = [("KEY", b"a=b"), ("IFS", b"=")];
                let mut command = sh.script(&["REMOVED"], &set);
                command
                    .env("SHELLOPTS", option)
                    .env("REMOVED", "x")
                    .env("OTHER", "kept");
                let Some(vars) = run(&mut command) else {
                    assert_eq!(option, "noexec", "{what}");
                    continue;
                };
                // A program that Bash starts without the script.
                let mut plain = sh.command();
                plain.args(["-c", "exec /usr/bin/env -0"]);
                plain.env("SHELLOPTS", option).env("OTHER", "kept");
                plain.env("STARTED", "yes");
                let mut expected = run(&mut plain).unwrap();
                expected.insert("KEY".into(), b"a=b".to_vec());
                expected.insert("IFS".into(), b"=".to_vec());
                // Bash adds this itself with `allexport`, only because it runs as `sh`.
                expected.remove("POSIXLY_CORRECT");
                let mut vars = vars;
                for vars in [&mut vars, &mut expected] {
                    vars.remove("_");
                    vars.remove("A__z");
                    let options = vars.get("SHELLOPTS").cloned().unwrap_or_default();
                    let options = String::from_utf8(options).unwrap();
                    let options = options
                        .split(':')
                        .filter(|o| !["xtrace", "posix"].contains(o));
                    let options: Vec<&str> = options.collect();
                    vars.insert("SHELLOPTS".into(), options.join(":").into_bytes());
                }
                assert_eq!(vars, expected, "{what}");
            }
        }
    }

    /// Bash as `sh` adds `posix`, and the next Bash would turn POSIX mode on.
    #[test]
    fn posix_mode_is_passed_on_only_if_it_was_asked_for() {
        for sh in bashes() {
            let options = |command: &mut Command| {
                let vars = run(command.env("SHELLOPTS", "errexit")).expect(sh.path);
                let options = String::from_utf8(vars["SHELLOPTS"].clone()).unwrap();
                let posix = options.split(':').any(|option| option == "posix");
                (posix, vars.contains_key("POSIXLY_CORRECT"))
            };
            assert_eq!(options(&mut sh.script(&[], &[])), (false, false));
            let inherited = &mut sh.script(&[], &[]);
            assert_eq!(options(inherited.env("POSIXLY_CORRECT", "1")), (true, true));
            let configured = &mut sh.script(&[], &[("POSIXLY_CORRECT", b"")]);
            assert_eq!(options(configured), (true, true));
            let removed = &mut sh.script(&["POSIXLY_CORRECT"], &[]);
            assert_eq!(options(removed.env("POSIXLY_CORRECT", "1")), (false, false));
        }
    }

    /// `unset` needs `-v`, or it could remove one. Only leaving POSIX mode removes `exec`,
    /// so that happens only if `SHELLOPTS` is exported.
    #[test]
    fn exported_functions_are_passed_on() {
        for sh in bashes() {
            let names = ["BASH_FUNC_REMOVED%%", "BASH_FUNC_exec%%"];
            let mut command = sh.script(&["REMOVED"], &[("KEY", b"final")]);
            for name in names {
                command.env(name, "() { :; }");
            }
            let got = run(&mut command).expect(sh.path);
            for name in names {
                assert!(got.contains_key(name), "{} {name}", sh.path);
            }
        }
    }

    #[test]
    fn probe_marker_distinguishes_confirmed_exec_failure_from_a_program_exit() {
        let marker = "AGENT_LINK_EXEC_MARKER";
        for sh in shells() {
            let run_probe = |words: &[&str]| {
                let args = words.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
                let mut cmd = sh.under_script(PROBE_SCRIPT, &[], &[], &args);
                cmd.env("BASH_FUNC_command%%", "() { :; }");
                output(&mut cmd)
            };
            let missing = run_probe(&["/no-such-agent-link-fixture/program"]);
            assert_ne!(missing.code, Some(0), "{}", sh.path);
            if matches!(sh.kind, "bash" | "dash") {
                assert!(
                    stderr(&missing).lines().any(|line| line == marker),
                    "{}",
                    sh.path
                );
            }
            let real = run_probe(&["/bin/sh", "-c", "exit 127"]);
            assert_eq!(real.code, Some(127), "{}", sh.path);
            assert!(!stderr(&real).contains(marker), "{}", sh.path);
            let env = run_probe(&["/usr/bin/env", "-0"]);
            let vars = vars(&env).unwrap();
            if sh.kind == "bash" {
                assert!(vars.contains_key("BASH_FUNC_command%%"), "{}", sh.path);
            }
        }
    }

    /// The script's first command must not replace an inherited value. Bash does that
    /// itself as it starts.
    #[test]
    fn other_shells_keep_an_inherited_posixly_correct() {
        for sh in shells() {
            if ["sh", "bash"].contains(&sh.kind) {
                continue;
            }
            for value in ["mine", ""] {
                let mut command = sh.script(&["REMOVED"], &[("KEY", b"final")]);
                let got = run(command.env("POSIXLY_CORRECT", value)).expect(sh.path);
                let kept = got.get("POSIXLY_CORRECT").map(Vec::as_slice);
                assert_eq!(kept, Some(value.as_bytes()), "{}", sh.path);
            }
            let got = run(&mut sh.script(&["REMOVED"], &[("KEY", b"final")])).expect(sh.path);
            assert!(!got.contains_key("POSIXLY_CORRECT"), "{}", sh.path);
        }
    }

    /// Without the script's first command, Bash wouldn't be in POSIX mode when its name
    /// isn't `sh`. No body may call a replaced name.
    #[test]
    fn functions_never_replace_a_command_even_if_bash_is_not_called_sh() {
        let names = [
            ":",
            "break",
            "case",
            "eval",
            "exec",
            "exit",
            "export",
            "set",
            "shift",
            "unset",
            "[",
            "test",
            "printf",
            "command",
            "KEY",
            "REMOVED",
            "POSIXLY_CORRECT",
        ];
        for sh in shells() {
            let mut ran = 0;
            for arg0 in ["sh", "sh without POSIXLY_CORRECT", "other"] {
                for body in ["return 0", "return 1", "builtin echo fake"] {
                    for remove in [&["REMOVED"][..], &["POSIXLY_CORRECT", "REMOVED"]] {
                        for options in ["", "errexit", "allexport"] {
                            let what = format!("{} {arg0} {body} {remove:?} {options}", sh.path);
                            let mut command = sh.script(remove, &[("KEY", b"final")]);
                            if (sh.kind, arg0) == ("bash", "other") {
                                command.arg0(arg0);
                            }
                            for name in names {
                                let name = format!("BASH_FUNC_{name}%%");
                                command.env(name, format!("() {{ {body}; }}"));
                            }
                            command.env("REMOVED", "x");
                            if arg0 == "sh" {
                                command.env("POSIXLY_CORRECT", "1");
                            }
                            if !options.is_empty() {
                                command.env("SHELLOPTS", options);
                            }
                            let mut plain = sh.command();
                            plain.args(["-c", "exec /usr/bin/env -0"]);
                            for (name, value) in changes(&command) {
                                plain.env(name, value.unwrap_or_default());
                            }
                            if (sh.kind, arg0) == ("bash", "other") {
                                plain.arg0(arg0);
                            }
                            let output = output(&mut command);
                            let Some(got) = vars(&output) else {
                                // With `POSIXLY_CORRECT`, Bash 5 refuses to start with a
                                // function named after a special builtin.
                                let started = run(&mut plain).is_some();
                                assert!(!started, "{what}: {}", stderr(&output));
                                continue;
                            };
                            ran += 1;
                            assert_eq!(got["KEY"], b"final", "{what}");
                            assert!(!got.contains_key("REMOVED"), "{what}");
                            if remove.len() == 2 {
                                assert!(!got.contains_key("POSIXLY_CORRECT"), "{what}");
                            }
                        }
                    }
                }
            }
            assert!(ran >= 36, "{}: most cases must run, not {ran}", sh.path);
        }
    }
}
