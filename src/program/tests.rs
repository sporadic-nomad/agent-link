//! Unit tests: the Windows search rules on every platform, and, on Unix, reading and
//! confirming a result and the script itself. `tests/program_resolution.rs` runs real
//! login shells.

use std::path::Component;

use super::*;
use crate::resolve::candidate_names_for;

/// Writes `name` in `dir` as a file this platform can run.
fn write_exec(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "#!/bin/sh\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    path
}

/// The Windows search, with real files and Windows' own name rules.
#[test]
fn windows_rules_use_pathext_and_only_absolute_entries() {
    let root = tempfile::tempdir().unwrap();
    let [npm, native, shim_only] = ["npm", "native", "shim"].map(|dir| root.path().join(dir));
    // npm writes all three, and only the `.cmd` can be started.
    write_exec(&npm, "agent");
    write_exec(&npm, "agent.ps1");
    let cmd = write_exec(&npm, "agent.cmd");
    let exe = write_exec(&native, "agent.exe");
    let other = write_exec(&native, "other.exe");
    write_exec(&shim_only, "agent");
    let find = |programs: &[&str], dirs: &[&Path]| {
        let path = std::env::join_paths(dirs).unwrap();
        let names = |bin: &str| candidate_names_for(bin, Some(".PS1;.EXE;.CMD"));
        first_match(programs, &path, names)
    };
    assert_eq!(find(&["agent"], &[&npm, &native]), Some(cmd.clone()));
    assert_eq!(find(&["agent"], &[&shim_only, &native]), Some(exe.clone()));
    assert_eq!(find(&["agent"], &[&shim_only]), None);
    assert_eq!(find(&["agent.exe"], &[&npm, &native]), Some(exe.clone()));
    assert_eq!(find(&["agent.ps1"], &[&npm]), None);
    // The order of the programs comes first.
    assert_eq!(find(&["other", "agent"], &[&npm, &native]), Some(other));

    // An absolute program needs no `PATH`, and can leave out its extension.
    for program in [npm.join("agent"), cmd.clone()] {
        assert_eq!(find(&[program.to_str().unwrap()], &[]), Some(cmd.clone()));
    }
    let script = npm.join("agent.ps1");
    assert_eq!(find(&[script.to_str().unwrap()], &[&npm]), None);

    // A relative entry that holds a match from here, and an empty one. On Windows, the
    // temp folder can be on another drive, so no relative path can reach it.
    let here = std::env::current_dir().unwrap();
    let local = tempfile::tempdir().unwrap();
    let is_folder = |part: &Component| matches!(part, Component::Normal(_));
    let mut relative: PathBuf = here.components().filter(is_folder).map(|_| "..").collect();
    let canonical = local.path().canonicalize().unwrap();
    relative.extend(canonical.components().filter(is_folder));
    write_exec(local.path(), "agent.exe");
    let relative = relative.as_path();
    assert!(relative.is_relative());
    assert!(cfg!(windows) || relative.join("agent.exe").is_file());
    let empty = Path::new("");
    assert_eq!(find(&["agent"], &[empty, relative]), None);
    assert_eq!(find(&["agent"], &[relative, &native]), Some(exe));
}

/// The Windows search uses the `PATHEXT` that the policy gives the child, so the same
/// folder can give another launcher than this process's `PATHEXT` would.
#[test]
fn windows_search_uses_the_child_pathext() {
    let dir = tempfile::tempdir().unwrap();
    let exe = write_exec(dir.path(), "agent.exe");
    let cmd = write_exec(dir.path(), "agent.cmd");
    let mut env = EnvPolicy {
        inherit: false,
        ..EnvPolicy::default()
    };
    env.set("PATH", dir.path());
    let found = |env: &EnvPolicy| find_for_child(&["agent"], env).map(|found| found.program);
    env.set("PATHEXT", ".CMD;.EXE");
    assert_eq!(found(&env), Some(cmd.clone()));
    env.set("PATHEXT", ".EXE;.CMD");
    assert_eq!(found(&env), Some(exe.clone()));
    // An absolute program keeps its extension only if the child's `PATHEXT` allows it.
    let absolute = cmd.to_str().unwrap();
    assert_eq!(find_for_child(&[absolute], &env).unwrap().program, cmd);
    env.set("PATHEXT", ".EXE");
    assert_eq!(find_for_child(&[absolute], &env), None);
    // A child without one gets Windows' default, whatever this process has.
    env.remove("PATHEXT");
    assert_eq!(child_pathext(&env), None);
    assert_eq!(found(&env), Some(exe));
    let found = find_for_child(&["agent"], &env).unwrap();
    assert_eq!(found.path, dir.path().as_os_str().to_os_string());
}

/// `PATH` is an environment value, so a log of the result mustn't show it.
#[test]
fn debug_output_hides_path() {
    let found = ResolvedProgram {
        program: "/bin/agent".into(),
        path: "/s3cret:/bin".into(),
    };
    let shown = format!("{found:?} {found:#?}");
    assert!(shown.contains("/bin/agent"), "{shown}");
    assert!(!shown.contains("s3cret"), "{shown}");
}

#[test]
fn errors_say_what_failed_without_any_output() {
    for (error, text) in [
        (ProgramError::NotFound, "the program was not found"),
        (
            ProgramError::ShellFailed { code: Some(3) },
            "the login shell failed",
        ),
        (
            ProgramError::OutputTooLarge,
            "the login shell printed more than 64 KiB",
        ),
    ] {
        assert_eq!(error.to_string(), text);
    }
    let options = ProgramOptions::default();
    assert_eq!(options.timeout, Duration::from_secs(8));
    assert_eq!((options.shell, options.cwd), (None, None));
}

#[cfg(unix)]
mod unix {
    use std::os::unix::ffi::OsStringExt;
    use std::process::Command;

    use super::super::unix::*;
    use super::*;
    use crate::agent::ShellKind;
    use crate::proc::capture::{Captured, Stream};

    const MARKER: &str = "0123456789abcdef";

    /// Adds `script` and its arguments for `programs`, which it reads from variables. Call
    /// it after `env_clear`.
    fn look_up<'a>(command: &'a mut Command, script: &str, programs: &[&str]) -> &'a mut Command {
        command.args(["-c", script, "agent-link", MARKER]);
        for (i, program) in programs.iter().enumerate() {
            let name = format!("{PROGRAM_VAR}_{i}");
            command.arg(&name).env(name, program);
        }
        command
    }

    fn joined(fields: &[&[u8]]) -> Vec<u8> {
        fields.join(&0)
    }

    /// A complete result, with the separators at both ends.
    fn record(program: &[u8], path: &[u8]) -> Vec<u8> {
        let marker = MARKER.as_bytes();
        joined(&[b"", marker, program, path, program, path, marker, b""])
    }

    fn reported(program: &[u8], path: &[u8]) -> Reported {
        let text = |bytes: &[u8]| OsString::from_vec(bytes.to_vec());
        Reported {
            program: (!program.is_empty()).then(|| text(program).into()),
            path: text(path),
        }
    }

    #[test]
    fn one_complete_result_is_read_from_among_other_output() {
        for (program, path) in [
            (&b"/bin/agent"[..], &b"/bin:/usr/bin"[..]),
            (b"", b"/bin"),
            (b"/bin/agent", b""),
            (b"", b""),
            (b"/a b/it's\n\xff", b":/new\nline:\xfe::"),
        ] {
            let record = record(program, path);
            for (before, after) in [
                (&b""[..], &b""[..]),
                (b"noise without a newline", b"more\n"),
                (b"a\0b\0\0", b"\0\0c\0"),
                (
                    b"0123456789abcde\0x0123456789abcdef",
                    b"0123456789abcdef0\0",
                ),
            ] {
                let stdout = [before, &record, after].concat();
                assert_eq!(parse(&stdout, MARKER), Ok(reported(program, path)));
            }
        }
    }

    #[test]
    fn anything_but_one_complete_result_is_refused() {
        let good = record(b"/bin/agent", b"/bin");
        let no_result: [&[u8]; 4] = [
            b"",
            b"/bin/agent\n",
            b"\0\0\0\0\0\0\0\0",
            &MARKER.as_bytes()[1..],
        ];
        for stdout in no_result {
            assert_eq!(parse(stdout, MARKER), Err(ProgramError::NoResult));
        }
        assert_eq!(parse(&good, "another marker"), Err(ProgramError::NoResult));

        let m = MARKER.as_bytes();
        let (a, p): (&[u8], &[u8]) = (b"/bin/agent", b"/bin");
        let mut invalid = vec![
            // No separator before the first marker, or after the last one.
            joined(&[m, a, p, a, p, m, b""]),
            joined(&[b"", m, a, p, a, p, m]),
            // Too few or too many fields.
            joined(&[b"", m, m, b""]),
            joined(&[b"", m, a, p, m, b""]),
            joined(&[b"", m, a, p, a, m, b""]),
            joined(&[b"", m, a, p, a, p, p, m, b""]),
            // The two copies differ.
            joined(&[b"", m, a, p, b"/evil/agent", p, m, b""]),
            joined(&[b"", m, a, p, a, b"/bin noise", m, b""]),
            joined(&[b"", m, a, p, b"", p, m, b""]),
            // More than one result, even if they are the same.
            [good.clone(), good.clone()].concat(),
            [record(b"", b"/evil"), good.clone()].concat(),
            [good.clone(), joined(&[b"", m, b""])].concat(),
            // The marker as a whole field outside the result.
            [m, &good].concat(),
            [&good, m].concat(),
        ];
        // Cut off at any point after the first marker, or with a byte missing or added
        // anywhere between the markers.
        let first_marker_end = MARKER.len() + 2;
        invalid.extend((first_marker_end..good.len()).map(|end| good[..end].to_vec()));
        for i in first_marker_end..good.len() - MARKER.len() - 2 {
            let mut changed = good.clone();
            changed.remove(i);
            invalid.push(changed);
            let mut changed = good.clone();
            changed.insert(i, b'!');
            invalid.push(changed);
        }
        for stdout in invalid {
            let result = parse(&stdout, MARKER);
            let shown = String::from_utf8_lossy(&stdout).replace('\0', "|");
            assert_eq!(result, Err(ProgramError::InvalidResult), "{shown}");
        }
    }

    #[test]
    fn a_missing_path_is_reported_only_by_a_complete_result() {
        let m = MARKER.as_bytes();
        let good = joined(&[b"", m, b"no PATH", m, b""]);
        let stdout = [b"noise", &good[..], b"noise"].concat();
        assert_eq!(parse(&stdout, MARKER), Err(ProgramError::NoPath));
        for stdout in [
            good[1..].to_vec(),
            good[..good.len() - 1].to_vec(),
            joined(&[b"", m, b"no PATH", b"no PATH", m, b""]),
            joined(&[b"", m, b"no  PATH", m, b""]),
            [&good[..], &good].concat(),
            [record(b"", b"/bin"), good.clone()].concat(),
        ] {
            let result = parse(&stdout, MARKER);
            assert_eq!(result, Err(ProgramError::InvalidResult));
        }
    }

    #[test]
    fn only_complete_output_from_a_successful_shell_is_read() {
        let output = |code, stdout_truncated, stderr_truncated| Captured {
            code,
            stdout: Stream {
                bytes: record(b"/bin/agent", b"/bin"),
                truncated: stdout_truncated,
            },
            stderr: Stream {
                bytes: Vec::new(),
                truncated: stderr_truncated,
            },
            // A result is only read between its markers, so this doesn't matter.
            cut_short: true,
        };
        let expected = reported(b"/bin/agent", b"/bin");
        assert_eq!(read(&output(Some(0), false, false), MARKER), Ok(expected));
        for code in [Some(1), Some(127), None] {
            let result = read(&output(code, false, false), MARKER);
            assert_eq!(result, Err(ProgramError::ShellFailed { code }));
        }
        for (stdout, stderr) in [(true, false), (false, true)] {
            let result = read(&output(Some(0), stdout, stderr), MARKER);
            assert_eq!(result, Err(ProgramError::OutputTooLarge));
        }
        assert_eq!(OUTPUT_LIMIT, 65_536);
    }

    #[test]
    fn a_result_must_match_a_second_search_and_the_callers_path() {
        let root = tempfile::tempdir().unwrap();
        let [first, second, empty] = ["first", "second", "empty"].map(|dir| root.path().join(dir));
        let agent = write_exec(&first, "agent");
        let later = write_exec(&second, "agent");
        std::fs::create_dir(&empty).unwrap();
        let join = |dirs: &[&Path]| std::env::join_paths(dirs).unwrap();
        let path = join(&[&empty, &first, &second]);
        let confirm = |programs: &[&str], program: Option<&Path>, path: &OsStr| {
            let expected = Expected {
                programs,
                configured: None,
                prefix: None,
                home: None,
            };
            expected.confirm(Reported {
                program: program.map(Path::to_path_buf),
                path: path.to_owned(),
            })
        };
        let found = confirm(&["missing", "agent"], Some(&agent), &path).unwrap();
        assert_eq!((&found.program, &found.path), (&agent, &path));
        assert_eq!(
            confirm(&["missing"], None, &path),
            Err(ProgramError::NotFound)
        );
        // `PATH` can end a folder with a slash.
        let slash = OsString::from(format!("{}/", first.display()));
        let doubled = PathBuf::from(format!("{}//agent", first.display()));
        let found = confirm(&["agent"], Some(&doubled), &slash).unwrap();
        assert_eq!(found.program.as_os_str(), agent.as_os_str());

        for (programs, program) in [
            (&["agent"][..], None),
            (&["agent"], Some(later.as_path())),
            (&["agent"], Some(&empty.join("agent"))),
            (&["agent"], Some(Path::new("agent"))),
            (&["missing"], Some(&agent)),
            (&[agent.to_str().unwrap()], Some(&later)),
        ] {
            let result = confirm(programs, program, &path);
            assert_eq!(result, Err(ProgramError::InvalidResult), "{program:?}");
        }
    }

    #[test]
    fn a_returned_path_must_hold_the_configured_path_and_prefixes() {
        let confirm = |configured: Option<&str>, prefix: Option<&str>, path: &str| {
            let expected = Expected {
                programs: &["agent-link-test-missing"],
                configured: configured.map(OsStr::new),
                prefix: prefix.map(OsStr::new),
                home: None,
            };
            expected.confirm(reported(b"", path.as_bytes()))
        };
        for (configured, prefix, path) in [
            (None, None, "/any"),
            (None, None, ""),
            (Some("/set"), None, "/set"),
            (Some(""), None, ""),
            (Some("/set"), Some("/a:/b"), "/a:/b:/set"),
            (Some(""), Some("/a"), "/a"),
            (None, Some("/a:/b"), "/a:/b:/any"),
            (None, Some("/a"), "/a"),
        ] {
            let result = confirm(configured, prefix, path);
            assert_eq!(result, Err(ProgramError::NotFound), "{path}");
        }
        for (configured, prefix, path) in [
            (Some("/set"), None, "/any"),
            (Some("/set"), None, "/set:"),
            (Some("/set"), None, ""),
            (Some(""), None, "/any"),
            (Some("/set"), Some("/a"), "/set"),
            (Some("/set"), Some("/a"), "/a:/any"),
            (Some("/set"), Some("/a"), "/a:/set:/more"),
            (Some(""), Some("/a"), "/a:"),
            (None, Some("/a"), "/any"),
            (None, Some("/a"), "/any:/a"),
            (None, Some("/a"), "/ab:/any"),
            (None, Some("/a"), ""),
        ] {
            let result = confirm(configured, prefix, path);
            assert_eq!(result, Err(ProgramError::InvalidResult), "{path}");
        }
    }

    #[test]
    fn the_script_is_one_line_that_every_shell_kind_can_carry() {
        assert!(!SCRIPT.contains(char::is_control));
        assert!(SCRIPT.starts_with("set +x; "));
        assert!(!SCRIPT.contains("command -v"));
        for shell in [ShellKind::Posix, ShellKind::Fish] {
            shell.quote(SCRIPT).unwrap();
        }
    }

    /// Every installed shell that could be `/bin/sh`.
    fn sh_commands() -> Vec<Command> {
        let mut commands = Vec::new();
        for (shell, args) in [
            ("/bin/sh", &[][..]),
            ("/bin/bash", &["--posix"]),
            ("/bin/dash", &[]),
            ("/bin/ksh", &[]),
            ("/bin/zsh", &["--emulate", "sh"]),
            ("/bin/busybox", &["sh"]),
        ] {
            if Path::new(shell).exists() {
                let mut command = Command::new(shell);
                command.args(args);
                commands.push(command);
            } else {
                eprintln!("skipped: {shell} is not installed");
            }
        }
        commands
    }

    #[test]
    fn the_script_works_in_every_sh_and_removes_its_variables() {
        let root = tempfile::tempdir().unwrap();
        let tools = root.path().join("my [tools]*");
        let agent = write_exec(&tools, "agent");
        let check = format!(
            "{SCRIPT}; printf %s \"${{{PATH_VAR}-gone}},${{{PREFIX_VAR}-gone}}\"; export -p"
        );
        for mut command in sh_commands() {
            let path = format!(":.:/missing:{}::", tools.display());
            let output = look_up(&mut command, &check, &["missing", "agent"])
                .env(PATH_VAR, &path)
                .env(PREFIX_VAR, "/a:/b")
                .output()
                .unwrap();
            assert!(output.status.success(), "{command:?}: {output:?}");
            let path = format!("/a:/b:{path}");
            let expected = reported(agent.to_str().unwrap().as_bytes(), path.as_bytes());
            assert_eq!(parse(&output.stdout, MARKER), Ok(expected), "{command:?}");
            let after = output.stdout.rsplit(|byte| *byte == 0).next().unwrap();
            let after = String::from_utf8_lossy(after);
            assert!(after.starts_with("gone,gone"), "{command:?}: {after}");
            assert!(!after.contains("AGENT_LINK_LOOKUP"), "{command:?}: {after}");
        }
    }

    /// In some locales, a shell reads half of a character and the `:` after it as one.
    /// Locales that aren't installed act like `C`.
    #[test]
    fn the_script_splits_path_by_bytes_in_every_locale() {
        let root = tempfile::tempdir().unwrap();
        let agent = write_exec(root.path(), "agent");
        let agent = agent.to_str().unwrap().as_bytes();
        for locale in [
            "C",
            "en_US.UTF-8",
            "ja_JP.SJIS",
            "zh_TW.Big5",
            "zh_CN.GB18030",
        ] {
            for half in [&b"\xff"[..], b"\xe3", b"\x81", b"\xf0\x9f"] {
                for mut command in sh_commands() {
                    let dir = root.path().to_str().unwrap().as_bytes();
                    let path = [b"/x", half, b":", dir].concat();
                    let output = look_up(&mut command, SCRIPT, &["agent"])
                        .env("LC_ALL", locale)
                        .env(PATH_VAR, OsString::from_vec(path.clone()))
                        .env_remove(PREFIX_VAR)
                        .output()
                        .unwrap();
                    let result = parse(&output.stdout, MARKER);
                    assert_eq!(result, Ok(reported(agent, &path)), "{command:?}");
                }
            }
        }
    }

    /// Other variables can look like an exported `PATH`.
    #[test]
    fn the_script_uses_only_an_exported_path() {
        let root = tempfile::tempdir().unwrap();
        let agent = write_exec(root.path(), "agent");
        let dir = root.path().to_str().unwrap();
        for mut command in sh_commands() {
            command.env_clear();
            look_up(&mut command, SCRIPT, &["agent", "ls"])
                .env("OTHER", format!("x\nexport PATH=\"{dir}\"\nPATH={MARKER}"));
            let output = command.output().unwrap();
            let result = parse(&output.stdout, MARKER);
            assert_eq!(result, Err(ProgramError::NoPath), "{command:?}");

            for (path, program) in [(dir, agent.to_str().unwrap()), ("", "")] {
                let output = command.env("PATH", path).output().unwrap();
                let expected = reported(program.as_bytes(), path.as_bytes());
                assert_eq!(parse(&output.stdout, MARKER), Ok(expected), "{command:?}");
            }
        }
    }

    /// If `allexport` stayed on, giving `PATH` a value would also export it. Only Bash
    /// reads `SHELLOPTS`. With `noexec`, it runs nothing, so there is no result.
    #[test]
    fn no_inherited_option_makes_up_a_path() {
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
            for mut command in sh_commands() {
                command.env_clear();
                let output = look_up(&mut command, SCRIPT, &["ls"])
                    .env("SHELLOPTS", option)
                    .output()
                    .unwrap();
                let result = parse(&output.stdout, MARKER);
                let is_empty = option == "noexec" && result == Err(ProgramError::NoResult);
                assert!(
                    is_empty || result == Err(ProgramError::NoPath),
                    "{command:?} {option}: {result:?}"
                );
            }
        }
    }

    /// `bash --posix` ignores an inherited `SHELLOPTS`, so this checks plain Bash, and
    /// that `xtrace` really was on.
    #[test]
    fn plain_bash_shows_nothing_to_xtrace() {
        if !Path::new("/bin/bash").exists() {
            eprintln!("skipped: /bin/bash is not installed");
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let agent = write_exec(&root.path().join("s3cret"), "agent");
        let path = agent.parent().unwrap().to_str().unwrap();
        for variable in [PATH_VAR, "PATH"] {
            let output = look_up(
                &mut Command::new("/bin/bash"),
                SCRIPT,
                &["missing", "agent"],
            )
            .env("SHELLOPTS", "xtrace")
            .env(variable, path)
            .env(PREFIX_VAR, "/s3cret-prefix")
            .output()
            .unwrap();
            let path = format!("/s3cret-prefix:{path}");
            let expected = reported(agent.to_str().unwrap().as_bytes(), path.as_bytes());
            assert_eq!(parse(&output.stdout, MARKER), Ok(expected), "{variable}");
            let shown = String::from_utf8_lossy(&output.stderr);
            assert!(shown.contains("set +x"), "xtrace was off: {shown}");
            assert!(!shown.contains("s3cret"), "{variable}: {shown}");
        }
    }

    /// Only Bash reads these variables. Elsewhere, this shows that they do no harm.
    #[test]
    fn the_script_works_with_inherited_functions_and_shows_nothing_to_xtrace() {
        let root = tempfile::tempdir().unwrap();
        let agent = write_exec(&root.path().join("s3cret"), "agent");
        let path = agent.parent().unwrap().to_str().unwrap();
        for body in [
            "return 0",
            "return 1",
            "builtin printf '[log] '; builtin printf \"$@\"",
            "builtin printf \"$@\" | /usr/bin/sed 's/s3cret/fake/g'",
        ] {
            let prefix = "/s3cret-prefix";
            for with_path_var in [true, false] {
                let mut commands: Vec<_> = sh_commands()
                    .into_iter()
                    .map(|command| (command, SCRIPT.to_owned(), false))
                    .collect();
                if Path::new("/bin/bash").is_file() {
                    // Enter POSIX mode after import. Bash refuses to import function
                    // names that are special builtins if it starts in that mode.
                    commands.push((
                        Command::new("/bin/bash"),
                        format!("POSIXLY_CORRECT=y; {SCRIPT}"),
                        true,
                    ));
                }
                for (mut command, script, imported_specials) in commands {
                    look_up(&mut command, &script, &["missing", "agent"])
                        .env("SHELLOPTS", "xtrace")
                        .env(if with_path_var { PATH_VAR } else { "PATH" }, path)
                        .env(PREFIX_VAR, prefix);
                    let specials = ["set", "unset", "export", "exit"]
                        .into_iter()
                        .filter(|_| imported_specials);
                    for name in ["[", "test", "printf"].into_iter().chain(specials) {
                        let name = format!("BASH_FUNC_{name}%%");
                        command.env(name, format!("() {{ {body}; }}"));
                    }
                    let output = command.output().unwrap();
                    let path = format!("{prefix}:{path}");
                    let expected = reported(agent.to_str().unwrap().as_bytes(), path.as_bytes());
                    let result = parse(&output.stdout, MARKER);
                    assert_eq!(result, Ok(expected), "{command:?}");
                    let shown = String::from_utf8_lossy(&output.stderr);
                    assert!(!shown.contains("s3cret"), "{command:?}: {shown}");
                }
            }
        }
    }
}
