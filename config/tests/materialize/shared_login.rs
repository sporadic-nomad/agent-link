//! A login folder that every config folder shares, such as Claude's Anthropic profiles,
//! blocks extra accounts while it exists, as a shared folder does. Main accounts still work.
use super::launches::{EXTRA, Fixture, assert_folder_blocked};
use super::*;
use std::fs;

#[test]
fn a_shared_login_folder_blocks_every_extra_account_action_while_it_exists() {
    let f = Fixture::new();
    let resolved = f.resolve(EXTRA, Transport::Terminal, "2.0.0");
    let shared = f.root.path().join(".shared/login");
    // A file, a folder or a link: anything there could hold a login.
    fs::create_dir(f.root.path().join(".shared")).unwrap();
    fs::write(&shared, "").unwrap();
    assert_folder_blocked(&f, &resolved);
    fs::remove_file(&shared).unwrap();
    std::os::unix::fs::symlink(f.root.path().join("nowhere"), &shared).unwrap();
    assert_folder_blocked(&f, &resolved);
    fs::remove_file(&shared).unwrap();
    fs::create_dir(&shared).unwrap();
    assert_folder_blocked(&f, &resolved);
    fs::remove_dir(&shared).unwrap();
    // Every listed folder counts, not only the first.
    let second = f.root.path().join(".second-login");
    fs::create_dir(&second).unwrap();
    assert_folder_blocked(&f, &resolved);
    fs::remove_dir(&second).unwrap();
    // Once they're gone, the account works again.
    let Ok(MaterializedLaunch::Status(probe)) =
        f.store
            .materialize(&resolved, LaunchAction::Version, &f.context)
    else {
        panic!("the account is still blocked")
    };
    assert_eq!(probe.run().unwrap().cli_version.as_deref(), Some("2.0.0"));
}

#[test]
fn a_shared_login_folder_made_after_preparation_stops_the_next_command() {
    let f = Fixture::new();
    let resolved = f.resolve(EXTRA, Transport::Terminal, "2.0.0");
    let checks = [LaunchAction::Status, LaunchAction::Models]
        .map(|action| f.store.materialize(&resolved, action, &f.context).unwrap());
    fs::create_dir_all(f.root.path().join(".shared/login")).unwrap();
    for check in checks {
        let result = match check {
            MaterializedLaunch::Models(lookup) => lookup.run().map(|_| ()),
            MaterializedLaunch::Status(probe) => probe.run().map(|_| ()),
            _ => panic!(),
        };
        assert!(matches!(result, Err(MaterializeError::MissingFolder)));
    }
    assert!(f.capture().is_empty());
}

/// Set in the child that [`a_startup_file_cannot_move_the_home_where_the_shared_login_was_checked`]
/// starts.
const CHILD: &str = "SHARED_LOGIN_TEST_CHILD";

#[test]
fn a_startup_file_cannot_move_the_home_where_the_shared_login_was_checked() {
    // HOME must be inherited, and the fake agent saves its whole environment. So this runs
    // again in a child with only a temporary HOME and a marker, and none of the test
    // runner's values, such as tokens, can be saved.
    if std::env::var_os(CHILD).is_none() {
        let home = tempfile::tempdir().unwrap();
        let name =
            "shared_login::a_startup_file_cannot_move_the_home_where_the_shared_login_was_checked";
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([name, "--exact", "--test-threads=1"])
            .env_clear()
            .env("HOME", home.path())
            .env(CHILD, "1")
            .output()
            .unwrap();
        let shown = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{shown}");
        assert!(shown.contains("1 passed"), "{shown}");
        return;
    }
    let f = Fixture::new();
    let root = f.root.path();
    // As in the app: HOME is inherited, not set, and a startup file moves it.
    let shell = root.join("moving-shell");
    fs::write(
        &shell,
        format!(
            "#!/bin/sh\nexport PATH='{}' HOME=/moved-home\nexec /bin/sh -c \"$4\"\n",
            root.display()
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&shell, fs::Permissions::from_mode(0o700)).unwrap();
    let mut context = LaunchContext::new(root);
    context.shell = Some(shell.to_str().unwrap().into());
    context.env.set("CAPTURE", root.join("capture"));
    let home = std::env::var("HOME").unwrap();
    for id in [EXTRA, "robot"] {
        let resolved = f.resolve(id, Transport::Terminal, "2.0.0");
        let Ok(MaterializedLaunch::Status(probe)) =
            f.store
                .materialize(&resolved, LaunchAction::Version, &context)
        else {
            panic!("{id} was blocked")
        };
        probe.run().unwrap();
    }
    let calls = f.capture();
    // The extra account keeps the home that was checked. The main account isn't pinned.
    assert_eq!(calls[0].var("HOME"), home);
    assert_eq!(calls[1].var("HOME"), "/moved-home");
}

#[test]
fn a_relative_home_blocks_extra_accounts_that_check_a_shared_login() {
    let mut f = Fixture::new();
    // Checked from here, but used from the agent's own folder, so it can't be checked.
    f.context.env.set.retain(|(name, _)| name != "HOME");
    f.context.env.set("HOME", ".");
    let context = &f.context;
    let extra = f.resolve(EXTRA, Transport::Terminal, "2.0.0");
    let result = f.store.materialize(&extra, LaunchAction::Version, context);
    assert!(matches!(result, Err(MaterializeError::MissingFolder)));
    // The main account doesn't check it. (The fixture's agent is found through `$HOME`, so
    // its lookup fails here instead.)
    let main = f.resolve("robot", Transport::Terminal, "2.0.0");
    let result = f.store.materialize(&main, LaunchAction::Version, context);
    assert!(matches!(result, Err(MaterializeError::Program(_))));
}
