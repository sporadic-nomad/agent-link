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
