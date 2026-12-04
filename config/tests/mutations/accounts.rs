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
fn a_shared_login_creates_nothing() {
    let mut engine = with_fixed_id(Engine::without_accounts());
    let home = engine.folder.join("home");
    // A file on the way: nothing can be there, so it doesn't count.
    std::fs::write(home.join(".shared"), "").unwrap();
    let outcome = engine.change(create("Second"));
    assert_eq!(outcome.created_instance, Some(id(FIXED)));
    engine.change(json!({ "type": "remove_instance", "instance_id": FIXED }));
    std::fs::remove_dir(engine.account_folder(FIXED)).unwrap();
    std::fs::remove_file(home.join(".shared")).unwrap();

    std::fs::create_dir_all(home.join(".shared/login")).unwrap();
    let error = engine.refuse(create("Second"));
    assert_eq!(
        error,
        MutationError::AccountFolder(FolderProblem::SharedLogin)
    );
    assert!(
        Path::new(&engine.account_folder(FIXED))
            .symlink_metadata()
            .is_err()
    );
    // Without a home, it can't be checked.
    engine.context = MutationContext::new(engine.store.host().drivers(), None, |_| None)
        .with_cli_version(PASSED);
    let error = engine.refuse(create("Second"));
    assert_eq!(
        error,
        MutationError::AccountFolder(FolderProblem::HomeUnknown)
    );
}

#[cfg(unix)]
#[test]
fn an_accounts_folder_inside_a_shared_login_creates_nothing() {
    let engine = Engine::without_accounts();
    let home = engine.folder.join("home");
    std::fs::create_dir(home.join(".shared")).unwrap();
    let alias = engine.folder.join("alias");
    std::os::unix::fs::symlink(home.join(".shared"), &alias).unwrap();
    // Directly, and through a link to a folder on the way.
    for accounts in [
        home.join(".shared/login/accounts"),
        alias.join("login/accounts"),
    ] {
        let host = host(&accounts, drivers());
        let mut other = Engine::at(&engine.folder);
        other.store = test_store(host, other.repository.clone());
        other.store.load().unwrap();
        let error = other.refuse(create("Second"));
        assert_eq!(
            error,
            MutationError::AccountFolder(FolderProblem::SharedLogin)
        );
        assert!(home.join(".shared/login").symlink_metadata().is_err());
    }
}

/// On a disk that ignores case, creating `.SHARED/login` creates `.shared/login`. The
/// missing names keep the case that was written, so they're compared without it. Whether
/// `.shared` exists decides which names are missing.
#[test]
fn an_accounts_folder_that_is_a_shared_login_in_another_case_creates_nothing() {
    let engine = Engine::without_accounts();
    let home = engine.folder.join("home");
    std::fs::write(engine.folder.join("case-probe"), "").unwrap();
    let ignores_case = engine.folder.join("CASE-PROBE").symlink_metadata().is_ok();
    // Only macOS can tell, so other systems always refuse.
    let refused = ignores_case || !cfg!(target_os = "macos");
    for shared_exists in [false, true] {
        if shared_exists {
            std::fs::create_dir(home.join(".shared")).unwrap();
        }
        for accounts in [
            ".SHARED/login/accounts",
            ".shared/LOGIN/accounts",
            ".Shared/Login",
        ] {
            let accounts = home.join(accounts);
            let mut other = Engine::at(&engine.folder);
            other.store = test_store(host(&accounts, drivers()), other.repository.clone());
            other.store.load().unwrap();
            let shown = format!("{accounts:?}, .shared exists: {shared_exists}");
            if refused {
                let error = other.refuse(create("Second"));
                let shared_login = MutationError::AccountFolder(FolderProblem::SharedLogin);
                assert_eq!(error, shared_login, "{shown}");
                assert!(accounts.symlink_metadata().is_err(), "{shown}");
            } else {
                other.change(create("Second"));
            }
            assert!(
                home.join(".shared/login").symlink_metadata().is_err(),
                "{shown}"
            );
        }
    }
}

#[test]
fn an_existing_accounts_parent_cannot_create_a_case_variant_of_a_shared_login() {
    let engine = Engine::without_accounts();
    let home = engine.folder.join("home");
    std::fs::create_dir(home.join(".SHARED")).unwrap();
    let ignores_case = home.join(".shared").symlink_metadata().is_ok();
    let accounts = home.join(".SHARED/LOGIN/accounts");
    let mut other = Engine::at(&engine.folder);
    other.store = test_store(host(&accounts, drivers()), other.repository.clone());
    other.store.load().unwrap();
    if ignores_case || !cfg!(target_os = "macos") {
        assert_eq!(
            other.refuse(create("Second")),
            MutationError::AccountFolder(FolderProblem::SharedLogin)
        );
        assert!(accounts.symlink_metadata().is_err());
    } else {
        other.change(create("Second"));
    }
    assert!(home.join(".shared/login").symlink_metadata().is_err());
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

    let mut engine = Engine::without_accounts();
    let elsewhere = engine.path("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, engine.path("accounts")).unwrap();
    assert_eq!(engine.refuse(create("Second")), unsafe_root);

    // A `/` at the end must not hide the link.
    let slash = format!("{}/", engine.path("accounts"));
    engine.set_root(&slash);
    assert_eq!(engine.refuse(create("Second")), unsafe_root);
}

/// Creates these folders in order. With any umask, only this user can change them.
#[cfg(unix)]
fn make_private(engine: &Engine, folders: &[&str]) {
    for folder in folders {
        std::fs::create_dir(engine.path(folder)).unwrap();
        set_mode(engine.path(folder), 0o700);
    }
}

/// Anyone who can rename a folder could put their own in its place, and the saved path
/// would then lead there.
#[cfg(unix)]
#[test]
fn others_must_not_be_able_to_replace_a_folder_above_an_account() {
    let unsafe_root = MutationError::AccountFolder(FolderProblem::UnsafeRoot);
    for folders in [
        ["top", "top/middle"].as_slice(),
        &["top", "top/middle", "top/middle/root"],
    ] {
        for changed in ["top", "top/middle"] {
            let mut engine = Engine::without_accounts();
            make_private(&engine, folders);
            let root = engine.path("top/middle/root");
            engine.set_root(&root);
            // If the accounts folder is missing, this doesn't create it.
            for mode in [0o707, 0o777, 0o770, 0o702, 0o720] {
                set_mode(engine.path(changed), mode);
                let error = engine.refuse(create("Second"));
                assert_eq!(error, unsafe_root, "{mode:o} {changed} {folders:?}");
            }
            // Others can look. With a sticky bit, as for `/tmp`, they can also add files, but
            // can't rename anyone else's.
            for mode in [0o700, 0o755, 0o1777, 0o1770] {
                set_mode(engine.path(changed), mode);
                engine.change(create("Second"));
            }
        }
    }
}

/// The saved path keeps its links, so they're followed again each time it's used.
#[cfg(unix)]
#[test]
fn others_must_not_be_able_to_replace_a_link_above_an_account() {
    use std::os::unix::fs::symlink;

    let unsafe_root = MutationError::AccountFolder(FolderProblem::UnsafeRoot);
    let folders = ["links", "hops", "target", "target/inner"];
    let mut engine = Engine::without_accounts();
    make_private(&engine, &folders);
    let inner = engine.path("target/inner");
    symlink("../target/inner", engine.path("links/relative")).unwrap();
    symlink(&inner, engine.path("links/absolute")).unwrap();
    // This one leads through another link. The `/` at the end must not hide that.
    symlink("../hops/last/", engine.path("links/first")).unwrap();
    symlink(&inner, engine.path("hops/last")).unwrap();

    for (link, unused) in [
        ("relative", Some("hops")),
        ("absolute", Some("hops")),
        ("first", None),
    ] {
        let root = engine.path(&format!("links/{link}/{link}"));
        engine.set_root(&root);
        // First without the accounts folder, and then with it.
        for _ in 0..2 {
            for folder in folders.into_iter().filter(|it| unused != Some(*it)) {
                set_mode(engine.path(folder), 0o777);
                let error = engine.refuse(create("Second"));
                assert_eq!(error, unsafe_root, "{link} {folder}");
                set_mode(engine.path(folder), 0o700);
            }
            engine.change(create("Second"));
        }

        // A sticky bit is enough, and a folder that isn't in the path doesn't matter.
        for folder in folders {
            let mode = if unused == Some(folder) {
                0o777
            } else {
                0o1777
            };
            set_mode(engine.path(folder), mode);
        }
        engine.change(create("Second"));
        for folder in folders {
            set_mode(engine.path(folder), 0o700);
        }
    }
}

#[cfg(unix)]
#[test]
fn a_broken_link_above_the_accounts_folder_is_an_error() {
    let mut engine = Engine::without_accounts();
    make_private(&engine, &["links"]);
    for (link, target) in [("broken", "../missing"), ("loop", "loop")] {
        let link = engine.path(&format!("links/{link}"));
        std::os::unix::fs::symlink(target, &link).unwrap();
        engine.set_root(&format!("{link}/accounts"));
        let error = engine.refuse(create("Second"));
        let unavailable = MutationError::AccountFolder(FolderProblem::Unavailable);
        assert_eq!(error, unavailable, "{target}");
    }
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
    let temp = temp_folder();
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

/// Any engine can choose the new folder as soon as it exists, and then save before this one
/// does. So removing it could leave saved settings with a missing folder.
#[test]
fn a_failed_save_never_removes_a_folder_that_another_engine_chose() {
    #[derive(Clone, Copy, Debug)]
    enum Case {
        Conflict,
        Fails,
        UnknownThenConflict,
    }
    for case in [Case::Conflict, Case::Fails, Case::UnknownThenConflict] {
        let engine = with_fixed_id(Engine::new());
        let folder = engine.account_folder(FIXED);
        let current_revision = engine.revision() + 1;
        let choose = {
            let (other, folder) = (engine.another(), folder.clone());
            move || {
                other.change(json!({
                    "type": "set_instance_config_dir", "instance_id": "robot", "value": folder,
                }));
            }
        };
        let repository = &engine.repository;
        let mut expected = MutationError::Conflict { current_revision };
        match case {
            Case::Conflict => repository.before_write(choose),
            Case::Fails => {
                let error = RepositoryError::Unavailable;
                expected = MutationError::Repository(error);
                let faults = repository.clone();
                repository.before_write(move || {
                    choose();
                    faults.next_write(Some(Fault::Fails(error)));
                });
            }
            Case::UnknownThenConflict => {
                repository.next_write(Some(Fault::UnknownNotSaved));
                repository.before_load(2, choose);
            }
        }
        let before = tree(&engine.folder);
        let error = engine.try_change(create("Second")).unwrap_err();
        assert_eq!(error, expected, "{case:?}");
        assert!(engine.instance(FIXED).is_null(), "{case:?}");
        assert_eq!(engine.revision(), current_revision, "{case:?}");
        assert_eq!(engine.instance("robot")["config_dir"], json!(folder));
        engine.assert_files(&before, true);

        // Even once nothing uses the folder, its ID is never used again.
        engine.change(json!({ "type": "set_instance_config_dir", "instance_id": "robot" }));
        let exists = MutationError::AccountFolder(FolderProblem::Exists);
        assert_eq!(engine.refuse(create("Third")), exists, "{case:?}");
    }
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
