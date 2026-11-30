//! Which versions allow extra accounts, and how accounts and their folders are created and
//! removed.

use agent_link_config::{
    AccountAction, AccountBlock, AccountDecision, FolderProblem, MAX_INSTANCES, account_decision,
};

use super::*;

use AccountBlock::{KnownProblem, NoEvidence, TooOld, UnreadableVersion};
use AccountDecision::{Blocked, Tested, Untested};

const MAC: Platform = Platform::new("macos", "aarch64");

const fn passed(version: &'static str) -> SeparationEvidence {
    SeparationEvidence::passed(version, "macos", "aarch64", "2026-01-01")
}

const fn problem(first: &'static str, last: Option<&'static str>) -> SeparationEvidence {
    SeparationEvidence::known_problem(first, last)
}

#[track_caller]
fn assert_decisions(
    evidence: &[SeparationEvidence],
    platform: Platform,
    cases: &[(&str, AccountDecision)],
) {
    for (version, expected) in cases {
        let decision = account_decision(evidence, platform, Some(version));
        assert_eq!(decision, *expected, "{version:?} on {platform:?}");
    }
}

// The decision

/// Not in order. The first version that passed on macOS is 2.1.10.
const HISTORY: &[SeparationEvidence] = &[
    passed("2.3.0"),
    problem("3.0.0", None),
    passed("2.1.10"),
    SeparationEvidence::passed("1.0.0", "linux", "x86_64", "2026-01-01"),
    problem("2.4.0", Some("2.4.5")),
];

#[test]
fn versions_from_the_first_pass_are_allowed_unless_they_have_a_problem() {
    let cases = [
        ("0.0", Blocked(TooOld)),
        ("1.0.0", Blocked(TooOld)),
        // Numbers, not text.
        ("2.1.9", Blocked(TooOld)),
        ("2.1", Blocked(TooOld)),
        ("2.1.10", Tested),
        ("2.1.11", Untested),
        ("2.2", Untested),
        ("2.3.0", Tested),
        ("2.3.1", Untested),
        ("2.3.99", Untested),
        // A problem after a pass, and its fix.
        ("2.4.0", Blocked(KnownProblem)),
        ("2.4", Blocked(KnownProblem)),
        ("2.4.3", Blocked(KnownProblem)),
        ("2.4.5", Blocked(KnownProblem)),
        ("2.4.6", Untested),
        ("2.10.0", Untested),
        // A problem that hasn't been fixed.
        ("3.0.0", Blocked(KnownProblem)),
        ("3.0.1", Blocked(KnownProblem)),
        ("10.0.0", Blocked(KnownProblem)),
    ];
    assert_decisions(HISTORY, MAC, &cases);
}

#[test]
fn a_missing_number_counts_as_zero() {
    let cases = [
        ("2.3", Tested),
        ("2.3.0.0", Tested),
        ("2.03.0", Tested),
        ("2.3.0.1", Untested),
        ("2.4.5.0", Blocked(KnownProblem)),
        ("2.4.5.1", Untested),
        ("3.0", Blocked(KnownProblem)),
    ];
    assert_decisions(HISTORY, MAC, &cases);
}

#[test]
fn a_pass_counts_only_on_its_own_platform_but_a_problem_counts_everywhere() {
    let linux = Platform::new("linux", "x86_64");
    let cases = [
        ("0.9.9", Blocked(TooOld)),
        ("1.0.0", Tested),
        // Tested only on macOS.
        ("2.1.10", Untested),
        ("2.4.0", Blocked(KnownProblem)),
        ("2.4.6", Untested),
        ("3.0.0", Blocked(KnownProblem)),
    ];
    assert_decisions(HISTORY, linux, &cases);
    for (os, arch) in [
        ("macos", "x86_64"),
        ("linux", "aarch64"),
        ("windows", "x86_64"),
    ] {
        let other = Platform::new(os, arch);
        for version in [
            Some("2.1.10"),
            Some("2.4.0"),
            Some("1.0.0"),
            Some("?"),
            None,
        ] {
            let decision = account_decision(HISTORY, other, version);
            assert_eq!(decision, Blocked(NoEvidence), "{version:?} on {other:?}");
        }
    }
}

#[test]
fn without_a_pass_every_version_is_blocked() {
    for evidence in [&[][..], &[problem("1.0.0", Some("1.0.1"))][..]] {
        for version in [Some("0.1.0"), Some("1.0.0"), Some("9.0.0"), Some(""), None] {
            let decision = account_decision(evidence, MAC, version);
            assert_eq!(decision, Blocked(NoEvidence), "{version:?}");
        }
    }
}

#[test]
fn a_known_problem_always_overrides_a_pass() {
    let evidence = [passed("2.0.0"), problem("2.0.0", Some("2.0.0"))];
    let cases = [
        ("1.9.9", Blocked(TooOld)),
        ("2.0.0", Blocked(KnownProblem)),
        ("2.0.1", Untested),
    ];
    assert_decisions(&evidence, MAC, &cases);

    // Two problems can overlap.
    let evidence = [
        passed("1.0.0"),
        problem("2.0.0", Some("2.5.0")),
        problem("2.3.0", Some("2.9.0")),
    ];
    let cases = [
        ("2.0.0", Blocked(KnownProblem)),
        ("2.4.0", Blocked(KnownProblem)),
        ("2.9.0", Blocked(KnownProblem)),
        ("2.9.1", Untested),
    ];
    assert_decisions(&evidence, MAC, &cases);
}

#[test]
fn a_version_that_is_not_just_numbers_is_blocked() {
    let blocked = Blocked(UnreadableVersion);
    assert_eq!(account_decision(HISTORY, MAC, None), blocked);
    for version in [
        "",
        " ",
        "2",
        ".",
        "2.",
        ".2",
        "2..3",
        "2.3.0.",
        "v2.3.0",
        " 2.3.0",
        "2.3.0\n",
        "2.3.0 (Robot)",
        "robot 2.3.0",
        "+2.3.0",
        "2.+3.0",
        "-2.3.0",
        "2.-3.0",
        "2,3,0",
        "0x2.3",
        "2.3.x",
        "latest",
        "\u{ff12}.3.0",
        "2.3.99999999999999999999999999",
        // A pre-release can have a problem that its release doesn't, or the other way.
        "2.3.0-beta.1",
        "2.3.1-rc1",
        "9.0.0-alpha",
        "2.3.0rc1",
        "2.3.0+build.5",
    ] {
        assert_eq!(
            account_decision(HISTORY, MAC, Some(version)),
            blocked,
            "{version:?}"
        );
    }
}

#[test]
fn evidence_that_cannot_be_read_never_allows_more() {
    // As a pass, it counts for nothing.
    let evidence = [passed("1.0.0-beta"), passed("latest")];
    assert_decisions(&evidence, MAC, &[("1.0.0", Blocked(NoEvidence))]);
    let evidence = [passed("1.0.0-beta"), passed("2.0.0")];
    let cases = [("1.5.0", Blocked(TooOld)), ("2.0.0", Tested)];
    assert_decisions(&evidence, MAC, &cases);

    // As a problem, it covers everything on that side.
    let evidence = [passed("1.0.0"), problem("?", Some("2.0.0"))];
    let cases = [
        ("1.0.0", Blocked(KnownProblem)),
        ("2.0.0", Blocked(KnownProblem)),
        ("2.0.1", Untested),
    ];
    assert_decisions(&evidence, MAC, &cases);
    for last in ["?", "2.0.0-beta", "1.0.0"] {
        let evidence = [passed("1.0.0"), problem("2.0.0", Some(last))];
        let cases = [
            ("1.9.0", Untested),
            ("2.0.0", Blocked(KnownProblem)),
            ("9.0.0", Blocked(KnownProblem)),
        ];
        assert_decisions(&evidence, MAC, &cases);
    }
}

#[test]
fn a_block_never_stops_program_lookup_or_the_version_check() {
    use AccountAction::*;
    let always = [FindProgram, CheckVersion];
    let others = [
        Create,
        SignIn,
        CheckSignIn,
        ListModels,
        OpenTerminal,
        StartAppSession,
    ];
    for action in always.into_iter().chain(others) {
        assert!(Tested.allows(action), "{action:?}");
        assert!(Untested.allows(action), "{action:?}");
        for block in [NoEvidence, UnreadableVersion, TooOld, KnownProblem] {
            let allowed = Blocked(block).allows(action);
            assert_eq!(allowed, always.contains(&action), "{block:?} {action:?}");
        }
    }
}

#[test]
fn the_rule_never_applies_to_main_accounts() {
    let drivers = drivers();
    let versions = [None, Some("?"), Some("1.0.0"), Some(PASSED), Some("3.0.0")];
    for driver in ["claude", "codex", "pi", "robot", "gone"] {
        let mut main = AgentInstanceConfig::new(driver);
        for config_dir in [None, Some("/folder".to_owned())] {
            main.config_dir = config_dir;
            for version in versions {
                let decision = main.account_decision(&id(driver), &drivers, version);
                assert_eq!(decision, None, "{driver} {version:?}");
            }
        }
    }
    let account = AgentInstanceConfig::new("robot");
    for (version, expected) in [
        (None, Blocked(UnreadableVersion)),
        (Some("1.0.0"), Blocked(TooOld)),
        (Some(PASSED), Tested),
        (Some("2.0.1"), Untested),
        (Some("3.0.0"), Blocked(KnownProblem)),
        (Some("3.0.6"), Untested),
    ] {
        let decision = account.account_decision(&id(ACCOUNT), &drivers, version);
        assert_eq!(decision, Some(expected), "{version:?}");
        assert_eq!(drivers.account_decision("robot", version), expected);
    }
    // An unknown driver has no evidence.
    let account = AgentInstanceConfig::new("gone");
    let decision = account.account_decision(&id("gone_fedcba9876543210"), &drivers, Some(PASSED));
    assert_eq!(decision, Some(Blocked(NoEvidence)));
}

#[test]
fn a_driver_without_a_config_folder_has_no_accounts() {
    let mut drivers = DriverRegistry::builtin_on(MAC);
    let profile = TestProfile {
        config_dir: None,
        ..robot()
    };
    drivers.register(profile.driver()).unwrap();
    let decision = drivers.account_decision("robot", Some(PASSED));
    assert_eq!(decision, Blocked(NoEvidence));
}

// Creation

/// Returns one fixed ID. **Only for tests.**
fn fixed() -> Option<u64> {
    Some(0x00ab_cdef_0123_4567)
}

/// The account that [`fixed`] leads to.
const FIXED: &str = "robot_00abcdef01234567";

fn with_fixed_id(mut engine: Engine) -> Engine {
    engine.store = engine.store.with_account_ids(fixed);
    engine
}

#[cfg(unix)]
fn mode(path: impl AsRef<Path>) -> u32 {
    use std::os::unix::fs::MetadataExt;
    path.as_ref().symlink_metadata().unwrap().mode() & 0o7777
}

#[test]
fn a_new_account_is_on_unassigned_and_has_its_own_private_folder() {
    let mut engine = Engine::without_accounts();
    // The second version is untested, but allowed.
    let mut ids = Vec::new();
    for version in [PASSED, "2.0.1"] {
        engine.context = engine.context.with_cli_version(version);
        let outcome = engine.change(json!({
            "type": "create_instance", "driver_id": "robot",
            "display_name": "  Second account ", "accent_color": "#3366fF",
        }));
        let created = outcome.created_instance.unwrap();
        let suffix = created.as_str().strip_prefix("robot_").unwrap();
        assert_eq!(suffix.len(), 16);
        assert!(
            suffix
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        );

        let folder = engine.account_folder(created.as_str());
        let mut expected = new_instance("robot");
        expected["display_name"] = json!("Second account");
        expected["accent_color"] = json!("#3366fF");
        expected["config_dir"] = json!(folder);
        assert_eq!(engine.instance(created.as_str()), expected);
        assert_eq!(expected["enabled"], json!(true));
        for role_id in ["reviewer", "editor", "writer", "pilot"] {
            let uses = outcome
                .settings
                .instance_for(&role(role_id), engine.store.host());
            assert_ne!(uses, Some(&created), "{role_id}");
        }
        assert!(outcome.kept_folders.is_empty());

        assert!(Path::new(&folder).symlink_metadata().unwrap().is_dir());
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
        #[cfg(unix)]
        {
            assert_eq!(mode(&folder), 0o700);
            assert_eq!(mode(engine.path("accounts")), 0o700);
        }
        ids.push(created);
    }
    assert_ne!(ids[0], ids[1]);
}

#[test]
fn an_id_keeps_its_leading_zeros() {
    let engine = with_fixed_id(Engine::without_accounts());
    let outcome = engine.change(create("Second"));
    assert_eq!(outcome.created_instance, Some(id(FIXED)));
}

#[test]
fn a_blocked_version_creates_nothing() {
    let mut engine = Engine::without_accounts();
    for (version, block) in [
        (Some("1.9.9"), TooOld),
        (Some("3.0.0"), KnownProblem),
        (Some("3.0.5"), KnownProblem),
        (Some("2.0.0-beta"), UnreadableVersion),
        (None, UnreadableVersion),
    ] {
        let home = Some(engine.folder.join("home"));
        engine.context = MutationContext::new(engine.store.host().drivers(), home, |_| None);
        if let Some(version) = version {
            engine.context = engine.context.with_cli_version(version);
        }
        let error = engine.refuse(create("Second"));
        assert_eq!(error, MutationError::AccountBlocked(block), "{version:?}");
    }
    // After the fix.
    engine.context = engine.context.with_cli_version("3.0.6");
    engine.change(create("Second"));

    let error = engine.refuse(json!({
        "type": "create_instance", "driver_id": "cursor", "display_name": "A",
    }));
    assert_eq!(error, MutationError::AccountBlocked(NoEvidence));
    for unknown in ["gone", "", "Not an ID", ACCOUNT] {
        let error = engine.refuse(json!({
            "type": "create_instance", "driver_id": unknown, "display_name": "A",
        }));
        assert_eq!(error, MutationError::NotFound(MissingItem::Driver));
    }
}

#[test]
fn an_invalid_account_creates_nothing() {
    let engine = with_fixed_id(Engine::without_accounts());
    let with_color = |color| {
        let mut create = create("Second");
        create["accent_color"] = json!(color);
        create
    };
    for (mutation, field, problem) in [
        (create(" \n"), "display_name", SettingsProblem::Blank),
        (create("a\0b"), "display_name", SettingsProblem::Nul),
        (
            with_color("red"),
            "accent_color",
            SettingsProblem::InvalidColor,
        ),
    ] {
        assert_eq!(engine.refuse(mutation), invalid(FIXED, field, problem));
    }

    let engine = Engine::with(|saved| {
        let instances = saved["instances"].as_object_mut().unwrap();
        for n in instances.len()..MAX_INSTANCES {
            instances.insert(format!("other{n}"), new_instance(&format!("other{n}")));
        }
    });
    let too_many = InvalidSettings {
        place: SettingsPlace::Document,
        problem: SettingsProblem::TooMany,
    };
    let error = engine.refuse(create("Second"));
    assert_eq!(error, MutationError::Invalid(too_many));
}

#[test]
fn an_existing_path_is_refused_and_never_changed() {
    type Make = fn(&Path, &Path);
    let cases: &[(&str, Make)] = &[
        ("an empty folder", |path, _| {
            std::fs::create_dir(path).unwrap();
        }),
        ("a folder with a login", |path, _| {
            std::fs::create_dir(path).unwrap();
            std::fs::write(path.join("login"), "old").unwrap();
        }),
        ("a file", |path, _| std::fs::write(path, "old").unwrap()),
        #[cfg(unix)]
        ("a link to a folder", |path, home| {
            std::os::unix::fs::symlink(home, path).unwrap();
        }),
        #[cfg(unix)]
        ("a broken link", |path, home| {
            std::os::unix::fs::symlink(home.join("missing"), path).unwrap();
        }),
    ];
    for (what, make) in cases {
        let engine = with_fixed_id(Engine::new());
        let path = engine.account_folder(FIXED);
        make(Path::new(&path), &engine.folder.join("home"));
        let error = engine.refuse(create("Second"));
        assert_eq!(
            error,
            MutationError::AccountFolder(FolderProblem::Exists),
            "{what}"
        );
    }
}

#[test]
fn an_id_is_never_used_twice() {
    let exists = MutationError::AccountFolder(FolderProblem::Exists);
    let engine = with_fixed_id(Engine::new());
    engine.change(create("Second"));
    let folder = engine.account_folder(FIXED);

    // While the account is there, even if its folder isn't.
    assert_eq!(engine.refuse(create("Third")), exists);
    std::fs::remove_dir(&folder).unwrap();
    assert_eq!(engine.refuse(create("Third")), exists);
    std::fs::create_dir(&folder).unwrap();

    // Or after it's removed, because its folder stays.
    engine.change(json!({ "type": "remove_instance", "instance_id": FIXED }));
    assert_eq!(engine.refuse(create("Third")), exists);
}

#[test]
fn without_random_numbers_nothing_is_created() {
    let mut engine = Engine::without_accounts();
    engine.store = engine.store.with_account_ids(|| None);
    let error = engine.refuse(create("Second"));
    assert_eq!(error, MutationError::RandomUnavailable);
}

#[cfg(unix)]
#[test]
fn the_accounts_folder_must_be_a_real_folder_that_others_cannot_change() {
    let unsafe_root = MutationError::AccountFolder(FolderProblem::UnsafeRoot);
    for other_mode in [0o720, 0o702, 0o777, 0o1777, 0o775] {
        let engine = Engine::new();
        set_mode(engine.path("accounts"), other_mode);
        let error = engine.refuse(create("Second"));
        assert_eq!(error, unsafe_root, "{other_mode:o}");
    }
    for other_mode in [0o700, 0o755, 0o750] {
        let engine = Engine::new();
        set_mode(engine.path("accounts"), other_mode);
        engine.change(create("Second"));
        assert_eq!(mode(engine.path("accounts")), other_mode);
    }

    let engine = Engine::without_accounts();
    let elsewhere = engine.path("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, engine.path("accounts")).unwrap();
    assert_eq!(engine.refuse(create("Second")), unsafe_root);

    // A `/` at the end must not hide the link.
    let slash = format!("{}/", engine.path("accounts"));
    let host = host(Path::new(&slash), drivers());
    let store = SettingsStore::new(host, engine.repository.clone());
    let engine = Engine { store, ..engine };
    assert_eq!(engine.refuse(create("Second")), unsafe_root);
}

#[test]
fn an_accounts_folder_that_cannot_be_used_is_an_error() {
    let engine = Engine::without_accounts();
    std::fs::write(engine.path("accounts"), "a file").unwrap();
    let error = engine.refuse(create("Second"));
    assert_eq!(
        error,
        MutationError::AccountFolder(FolderProblem::Unavailable)
    );
}

/// Tells the test below that it's the second process, and which folder to use.
#[cfg(unix)]
const UMASK_FOLDER: &str = "AGENT_LINK_CONFIG_TEST_UMASK_FOLDER";

/// Runs itself again, because a process has only one umask.
#[cfg(unix)]
#[test]
fn a_folder_without_exactly_the_right_permissions_is_removed() {
    if let Some(folder) = std::env::var_os(UMASK_FOLDER) {
        let engine = Engine::at(Path::new(&folder));
        let error = engine.fail(create("Second"));
        assert_eq!(
            error,
            MutationError::AccountFolder(FolderProblem::NotPrivate)
        );
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    for folder in ["home", "accounts"] {
        std::fs::create_dir(temp.path().join(folder)).unwrap();
    }
    set_mode(temp.path().join("accounts"), 0o700);
    let output = std::process::Command::new("/bin/sh")
        .args(["-c", "umask 0177 && exec \"$0\" \"$@\""])
        .arg(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "accounts::a_folder_without_exactly_the_right_permissions_is_removed",
        ])
        .env(UMASK_FOLDER, temp.path())
        .output()
        .unwrap();
    let shown = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{shown}");
    assert!(shown.contains("1 passed"), "{shown}");
    let left = std::fs::read_dir(temp.path().join("accounts")).unwrap();
    assert_eq!(left.count(), 0);
}

// Cleanup

#[test]
fn after_a_failed_save_only_an_empty_folder_is_removed() {
    let failed = || Fault::Fails(RepositoryError::Unavailable);
    let unavailable = MutationError::Repository(RepositoryError::Unavailable);

    let engine = with_fixed_id(Engine::new());
    engine.repository.next_write(Some(failed()));
    assert_eq!(engine.fail(create("Second")), unavailable);

    // Something was put there before the save failed.
    let folder = PathBuf::from(engine.account_folder(FIXED));
    let file = folder.join("login");
    engine.repository.next_write(Some(failed()));
    engine.repository.before_write({
        let file = file.clone();
        move || std::fs::write(file, "new").unwrap()
    });
    let error = engine.try_change(create("Second")).unwrap_err();
    assert_eq!(error, unavailable);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "new");

    // It's still never used again.
    let exists = MutationError::AccountFolder(FolderProblem::Exists);
    assert_eq!(engine.refuse(create("Third")), exists);
}

#[cfg(unix)]
#[test]
fn cleanup_never_follows_a_link() {
    let engine = with_fixed_id(Engine::new());
    let folder = PathBuf::from(engine.account_folder(FIXED));
    let target = engine.folder.join("empty");
    std::fs::create_dir(&target).unwrap();
    let fault = Fault::Fails(RepositoryError::Unavailable);
    engine.repository.next_write(Some(fault));
    engine.repository.before_write({
        let (folder, target) = (folder.clone(), target.clone());
        move || {
            std::fs::remove_dir(&folder).unwrap();
            std::os::unix::fs::symlink(target, folder).unwrap();
        }
    });
    engine.try_change(create("Second")).unwrap_err();
    assert!(target.is_dir());
    assert!(folder.symlink_metadata().unwrap().is_symlink());
}

#[test]
fn a_conflict_after_an_unknown_save_keeps_a_folder_that_is_not_empty() {
    let engine = with_fixed_id(Engine::new());
    let (revision, theirs) = engine.row();
    let file = PathBuf::from(engine.account_folder(FIXED)).join("login");
    engine.repository.next_write(Some(Fault::UnknownNotSaved));
    engine.repository.before_load(2, {
        let (repository, file) = (engine.repository.clone(), file.clone());
        move || {
            std::fs::write(file, "new").unwrap();
            repository.put(revision + 1, theirs.to_string());
        }
    });
    let error = engine.try_change(create("Second")).unwrap_err();
    let current_revision = revision + 1;
    assert_eq!(error, MutationError::Conflict { current_revision });
    assert!(file.is_file());
}

#[test]
fn removing_an_account_keeps_its_folder_and_says_where_it_is() {
    let engine = Engine::new();
    let folder = engine.account_folder(ACCOUNT);
    std::fs::write(Path::new(&folder).join("login"), "saved").unwrap();
    let before = tree(&engine.folder);
    let outcome = engine.change(json!({ "type": "remove_instance", "instance_id": ACCOUNT }));
    assert_eq!(outcome.kept_folders, [folder.as_str()]);
    assert!(!outcome.settings.instances.contains_key(&id(ACCOUNT)));
    assert!(engine.instance(ACCOUNT).is_null());
    assert_eq!(tree(&engine.folder), before);

    let shown = format!("{outcome:?}");
    assert!(
        !shown.contains(&folder) && !shown.contains("login"),
        "{shown}"
    );
}

#[test]
fn removing_an_account_also_reports_its_own_folder_if_it_has_moved() {
    let remove = json!({ "type": "remove_instance", "instance_id": ACCOUNT });
    let choose = |folder: &str| {
        json!({
            "type": "set_instance_config_dir", "instance_id": ACCOUNT, "value": folder,
        })
    };
    // Its first login is still in its own folder.
    let engine = Engine::new();
    let own = engine.account_folder(ACCOUNT);
    let work = engine.path("work");
    std::fs::create_dir(&work).unwrap();
    engine.change(choose(&work));
    let before = tree(&engine.folder);
    let outcome = engine.change(remove.clone());
    assert_eq!(outcome.kept_folders, [work.as_str(), own.as_str()]);
    assert_eq!(tree(&engine.folder), before);
    let shown = format!("{outcome:?}");
    assert!(!shown.contains(&work) && !shown.contains(&own), "{shown}");

    // There's nothing to report if it's gone.
    let engine = Engine::new();
    let work = engine.path("work");
    std::fs::create_dir(&work).unwrap();
    engine.change(choose(&work));
    std::fs::remove_dir(engine.account_folder(ACCOUNT)).unwrap();
    let outcome = engine.change(remove.clone());
    assert_eq!(outcome.kept_folders, [work]);

    // The same folder is reported once, however it was written.
    let engine = Engine::new();
    let own = format!("{}/", engine.account_folder(ACCOUNT));
    engine.change(choose(&own));
    assert_eq!(engine.change(remove.clone()).kept_folders, [own]);

    // The folder it used is reported even if it's missing.
    let engine = Engine::new();
    let own = engine.account_folder(ACCOUNT);
    std::fs::remove_dir(&own).unwrap();
    assert_eq!(engine.change(remove).kept_folders, [own]);
}
