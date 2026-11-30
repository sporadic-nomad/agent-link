//! Config folders that the operator chooses, and what a reset restores.

use std::ffi::OsString;

use agent_link_config::{DriverProblem, FolderProblem};

use super::*;

use FolderProblem::{Home, HomeUnknown, Missing, NotAbsolute, NotFolder, Shared};
#[cfg(unix)]
use FolderProblem::{Link, Root, Unavailable};

fn set_folder(instance: &str, value: impl Into<Value>) -> Value {
    json!({
        "type": "set_instance_config_dir", "instance_id": instance, "value": value.into(),
    })
}

fn reset_folder(instance: &str) -> Value {
    set_folder(instance, Value::Null)
}

fn reset(instance: &str) -> Value {
    json!({ "type": "reset_instance", "instance_id": instance })
}

impl Engine {
    /// Creates a folder in this engine's folder, and returns its path.
    fn make(&self, name: &str) -> String {
        let path = self.path(name);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[track_caller]
    fn assert_folder(&self, instance: &str, text: impl Into<Value>, saved: impl Into<Value>) {
        self.change(set_folder(instance, text));
        assert_eq!(self.instance(instance)["config_dir"], saved.into());
    }

    #[track_caller]
    fn assert_no_folder(&self, instance: &str, text: &str, problem: FolderProblem) {
        let error = self.refuse(set_folder(instance, text));
        assert_eq!(error, rejected(instance, "config_dir", problem), "{text}");
    }
}

/// Where other real paths to the same folders start on a Mac. They aren't links, so
/// `canonicalize` doesn't remove them. Only newer releases have `/.nofollow`.
#[cfg(target_os = "macos")]
fn other_starts() -> impl Iterator<Item = &'static str> {
    let no_follow = Some("/.nofollow").filter(|start| Path::new(start).exists());
    ["/System/Volumes/Data"].into_iter().chain(no_follow)
}

/// Another real path to a folder, from one of those.
#[cfg(target_os = "macos")]
fn other_path(start: &str, folder: &str) -> String {
    let real = Path::new(folder).canonicalize().unwrap();
    let other = format!("{start}{}", real.to_str().unwrap());
    let also_real = Path::new(&other).canonicalize().unwrap();
    assert_eq!(also_real, Path::new(&other));
    assert_ne!(also_real, real);
    other
}

/// Whether a path in another case is the same file here, as it usually is on macOS.
fn ignores_case(engine: &Engine) -> bool {
    Path::new(&engine.path("HOME")).exists()
}

#[test]
fn a_chosen_folder_is_saved_as_exactly_that_text() {
    let engine = Engine::new();
    for name in ["work", "with spaces ", "ümlaut", "a/b/c"] {
        let folder = engine.make(name);
        engine.assert_folder("robot", folder.clone(), folder.clone());
        let slash = format!("{folder}/");
        engine.assert_folder("robot", slash.clone(), slash);
        engine.assert_folder(ACCOUNT, engine.make("other"), engine.path("other"));
    }
}

#[cfg(unix)]
#[test]
fn only_the_folder_itself_cannot_be_a_link() {
    let engine = Engine::new();
    engine.make("real/inside");
    std::os::unix::fs::symlink(engine.path("real"), engine.path("link")).unwrap();
    for end in ["", "/", "//", "/.", "/./"] {
        let text = format!("{}{end}", engine.path("link"));
        engine.assert_no_folder("robot", &text, Link);
    }
    let through_link = engine.path("link/inside");
    engine.assert_folder("robot", through_link.clone(), through_link);

    std::os::unix::fs::symlink(engine.path("missing"), engine.path("broken")).unwrap();
    engine.assert_no_folder("robot", &engine.path("broken"), Link);
    std::fs::write(engine.path("file"), "").unwrap();
    std::os::unix::fs::symlink(engine.path("file"), engine.path("to file")).unwrap();
    engine.assert_no_folder("robot", &engine.path("to file"), Link);
}

#[test]
fn a_leading_tilde_is_expanded_once() {
    let engine = Engine::new();
    engine.make("home/work");
    engine.make("home/~/~");
    // Only the part before the rest can have the system's own separator.
    let home = |rest: &str| {
        let path = engine.folder.join("home").join(rest);
        path.to_str().unwrap().to_owned()
    };
    engine.assert_folder("robot", "~/work", home("work"));
    engine.assert_folder("robot", "~/work/", home("work/"));
    engine.assert_folder("robot", "~/~", home("~"));
    engine.assert_folder("robot", "~/~/~", home("~/~"));
    // It isn't special anywhere else.
    engine.assert_folder("robot", home("~"), home("~"));
    for text in ["~work", "~root/work", "~~", " ~/work", "./~/work"] {
        engine.assert_no_folder("robot", text, NotAbsolute);
    }
    engine.assert_no_folder("robot", "~/missing", Missing);
    // A second separator or a drive must not make the rest an absolute path.
    let work = engine.make("work");
    let problem = if cfg!(windows) { NotAbsolute } else { Missing };
    engine.assert_no_folder("robot", &format!("~/{work}"), problem);
    if cfg!(windows) {
        engine.assert_no_folder("robot", "~/C:work", NotAbsolute);
        engine.assert_no_folder("robot", r"~\C:\", NotAbsolute);
    }
}

#[test]
fn unsuitable_folders_are_refused() {
    let engine = Engine::new();
    std::fs::write(engine.path("file"), "").unwrap();
    engine.make("work");
    for text in ["", " ", "work", "./work", "../work", "~work"] {
        engine.assert_no_folder("robot", text, NotAbsolute);
    }
    for text in ["work/..", "work/../work", "work/../../x"] {
        engine.assert_no_folder("robot", &engine.path(text), NotAbsolute);
    }
    for text in ["missing", "missing/inside", "file/inside"] {
        engine.assert_no_folder("robot", &engine.path(text), Missing);
    }
    // Windows ignores a space at the end.
    if cfg!(unix) {
        engine.assert_no_folder("robot", &engine.path("work "), Missing);
    }
    engine.assert_no_folder("robot", &engine.path("file"), NotFolder);
    let error = engine.refuse(set_folder("robot", format!("{}\0", engine.path("work"))));
    assert_eq!(error, invalid("robot", "config_dir", SettingsProblem::Nul));
    let long = format!("{}/{}", engine.path("work"), "a".repeat(40 * 1024));
    let error = engine.refuse(set_folder("robot", long));
    assert_eq!(
        error,
        invalid("robot", "config_dir", SettingsProblem::TooLarge)
    );
}

#[test]
fn the_home_folder_is_refused_however_it_is_written() {
    let engine = Engine::new();
    let home = engine.path("home");
    let real = Path::new(&home).canonicalize().unwrap();
    for text in [
        "~".to_owned(),
        "~/".to_owned(),
        "~/.".to_owned(),
        format!("{home}/"),
        format!("{home}/."),
        real.to_str().unwrap().to_owned(),
        home.clone(),
    ] {
        engine.assert_no_folder("robot", &text, Home);
        engine.assert_no_folder(ACCOUNT, &text, Home);
    }
    if ignores_case(&engine) {
        engine.assert_no_folder("robot", &engine.path("HOME"), Home);
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&engine.folder, engine.path("link")).unwrap();
        engine.assert_no_folder("robot", &engine.path("link/home"), Home);
    }
}

#[cfg(unix)]
#[test]
fn a_filesystem_root_is_refused() {
    let engine = Engine::new();
    for text in ["/", "//", "/.", "/./"] {
        engine.assert_no_folder("robot", text, Root);
    }
    engine.assert_no_folder("robot", "/..", NotAbsolute);
}

#[cfg(target_os = "macos")]
#[test]
fn another_real_path_to_the_root_or_home_folder_is_refused() {
    let engine = Engine::new();
    for start in other_starts() {
        let home = other_path(start, &engine.path("home"));
        for text in [home.clone(), format!("{home}/")] {
            engine.assert_no_folder("robot", &text, Home);
            engine.assert_no_folder(ACCOUNT, &text, Home);
        }
        // Other folders can still be chosen like this, and the text stays the same.
        let work = other_path(start, &engine.make("home/work"));
        engine.assert_folder("robot", work.clone(), work);
    }
    if Path::new("/.nofollow").exists() {
        for text in ["/.nofollow", "/.nofollow/"] {
            engine.assert_no_folder("robot", text, Root);
        }
    }
}

#[cfg(unix)]
#[test]
fn a_home_that_is_the_root_is_still_expanded_correctly() {
    let mut engine = Engine::new();
    let drivers = engine.store.host().drivers().clone();
    engine.context = MutationContext::new(&drivers, Some("/".into()), |_| None);
    let folder = engine.make("work");
    let text = format!("~{folder}");
    engine.assert_folder("robot", text, folder);
    engine.assert_no_folder("robot", "~", Root);
}

#[test]
fn without_a_usable_home_no_folder_can_be_checked() {
    let engine = Engine::new();
    let drivers = engine.store.host().drivers().clone();
    let work = engine.make("work");
    for home in [None, Some("relative".into()), Some("".into())] {
        let context = MutationContext::new(&drivers, home, |_| None);
        for text in [work.as_str(), "~/work"] {
            let request = engine.request(set_folder("robot", text));
            let error = engine.store.mutate(request, &context).unwrap_err();
            assert_eq!(error, rejected("robot", "config_dir", HomeUnknown));
        }
    }
}

#[test]
fn a_driver_without_a_config_folder_variable_cannot_have_one() {
    let engine = Engine::new();
    let work = engine.make("work");
    let error = engine.refuse(set_folder("antigravity", work));
    let expected = rejected("antigravity", "config_dir", DriverProblem::NoConfigDir);
    assert_eq!(error, expected);
    // Even a saved one can be cleared.
    let engine = Engine::with(|saved| {
        saved["instances"]["antigravity"]["config_dir"] = json!(std::env::temp_dir());
    });
    engine.assert_folder("antigravity", Value::Null, Value::Null);
}

// Shared folders

#[test]
fn two_instances_of_a_driver_never_share_a_folder() {
    let engine = Engine::new();
    let account = engine.account_folder(ACCOUNT);
    let mut same = vec![
        account.clone(),
        format!("{account}/"),
        format!("{account}/."),
    ];
    let real = Path::new(&account).canonicalize().unwrap();
    same.push(real.to_str().unwrap().to_owned());
    if ignores_case(&engine) {
        same.push(engine.path(&format!("ACCOUNTS/{}", ACCOUNT.to_uppercase())));
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&engine.folder, engine.path("link")).unwrap();
        same.push(engine.path(&format!("link/accounts/{ACCOUNT}")));
    }
    for text in &same {
        engine.assert_no_folder("robot", text, Shared);
    }
    // Even while the other one is turned off.
    engine.change(json!({
        "type": "set_instance_enabled", "instance_id": ACCOUNT, "enabled": false,
    }));
    for text in &same {
        engine.assert_no_folder("robot", text, Shared);
    }

    // The same goes for the built-in's folder.
    let work = engine.make("work");
    engine.assert_folder("robot", work.clone(), work.clone());
    engine.assert_no_folder(ACCOUNT, &work, Shared);

    // A folder can be inside another one, or belong to another driver. An instance can
    // also choose its own folder again.
    engine.assert_folder(
        ACCOUNT,
        engine.make("work/inside"),
        engine.path("work/inside"),
    );
    engine.assert_folder("pi", work.clone(), work.clone());
    engine.assert_folder("robot", format!("{work}/"), format!("{work}/"));
}

#[test]
fn an_account_cannot_use_the_main_accounts_default_folder() {
    let engine = Engine::new();
    let default = engine.make("home/.robot");
    for text in [default.as_str(), "~/.robot", "~/.robot/"] {
        engine.assert_no_folder(ACCOUNT, text, Shared);
    }
    // The main account itself can choose it.
    engine.assert_folder("robot", "~/.robot", default.clone());
    engine.assert_no_folder(ACCOUNT, "~/.robot", Shared);

    // Nobody uses it while the main account has another one, so that can't be reset until
    // the other account moves.
    let work = engine.make("work");
    engine.assert_folder("robot", work.clone(), work);
    engine.assert_folder(ACCOUNT, "~/.robot", default.clone());
    let shared = rejected("robot", "config_dir", Shared);
    assert_eq!(engine.refuse(reset_folder("robot")), shared);
    assert_eq!(engine.refuse(reset("robot")), shared);
    // It's still the same folder after it's deleted, because the agent would create it.
    std::fs::remove_dir(&default).unwrap();
    assert_eq!(engine.refuse(reset_folder("robot")), shared);
    assert_eq!(engine.refuse(reset("robot")), shared);
    engine.change(reset_folder(ACCOUNT));
    engine.change(reset("robot"));
}

#[test]
fn missing_folders_are_the_same_only_if_they_would_lead_to_the_same_place() {
    // Next to each other, in a folder that exists.
    let engine = Engine::new();
    let other = "robot_1111111111111111";
    engine.edit(|saved| {
        saved["instances"][other] = new_instance("robot");
        saved["instances"][other]["config_dir"] = json!(engine.account_folder(other));
    });
    std::fs::remove_dir(engine.account_folder(ACCOUNT)).unwrap();
    engine.change(reset_folder(ACCOUNT));
    engine.change(reset_folder(other));
}

#[cfg(unix)]
#[test]
fn a_missing_folder_is_found_through_a_link_above_it() {
    let engine = Engine::new();
    let work = engine.make("work");
    engine.assert_folder("robot", work.clone(), work);
    let default = engine.make("home/.robot");
    std::os::unix::fs::symlink(&engine.folder, engine.path("link")).unwrap();
    let through_link = engine.path("link/home/.robot");
    engine.assert_folder(ACCOUNT, through_link.clone(), through_link);
    std::fs::remove_dir(default).unwrap();
    let error = engine.refuse(reset_folder("robot"));
    assert_eq!(error, rejected("robot", "config_dir", Shared));
}

#[cfg(target_os = "macos")]
#[test]
fn two_instances_never_share_a_folder_through_different_real_paths() {
    for start in other_starts() {
        let engine = Engine::new();
        let account = other_path(start, &engine.account_folder(ACCOUNT));
        for text in [account.clone(), format!("{account}/")] {
            engine.assert_no_folder("robot", &text, Shared);
        }
        let default = other_path(start, &engine.make("home/.robot"));
        engine.assert_no_folder(ACCOUNT, &default, Shared);
        // It doesn't matter which one was saved.
        let work = engine.make("work");
        let other_work = other_path(start, &work);
        engine.assert_folder("robot", other_work.clone(), other_work);
        engine.assert_no_folder(ACCOUNT, &work, Shared);

        // Missing folders are still compared, but only the same one counts.
        engine.assert_folder(ACCOUNT, default.clone(), default);
        std::fs::remove_dir(engine.path("home/.robot")).unwrap();
        let shared = rejected("robot", "config_dir", Shared);
        assert_eq!(engine.refuse(reset_folder("robot")), shared, "{start}");
        assert_eq!(engine.refuse(reset("robot")), shared, "{start}");
        let beside = other_path(start, &engine.make("home/.robot2"));
        engine.assert_folder(ACCOUNT, beside.clone(), beside);
        std::fs::remove_dir(engine.path("home/.robot2")).unwrap();
        engine.change(reset("robot"));
    }
}

#[cfg(target_os = "macos")]
#[test]
fn an_accounts_own_folder_is_kept_once_even_with_another_real_path() {
    for start in other_starts() {
        let engine = Engine::new();
        let own = other_path(start, &engine.account_folder(ACCOUNT));
        engine.assert_folder(ACCOUNT, own.clone(), own.clone());
        let outcome = engine.change(json!({
            "type": "remove_instance", "instance_id": ACCOUNT,
        }));
        assert_eq!(outcome.kept_folders, [own]);
    }
}

/// This path has the folder's device and inode numbers instead of its name.
#[cfg(target_os = "macos")]
#[test]
fn a_default_folder_without_a_real_path_is_still_compared() {
    use std::os::unix::fs::MetadataExt;

    let mut engine = Engine::new();
    let account = engine.account_folder(ACCOUNT);
    let about = Path::new(&account).metadata().unwrap();
    let numbers = format!("/.vol/{}/{}", about.dev(), about.ino());
    assert!(Path::new(&numbers).is_dir());
    assert!(Path::new(&numbers).canonicalize().is_err());

    let work = engine.make("work");
    engine.assert_folder("robot", work.clone(), work);
    let drivers = engine.store.host().drivers().clone();
    let home = Some(engine.folder.join("home"));
    let env = |name: &str| (name == "ROBOT_HOME").then(|| numbers.clone().into());
    engine.context = MutationContext::new(&drivers, home, env);
    let shared = rejected("robot", "config_dir", Shared);
    assert_eq!(engine.refuse(reset("robot")), shared);
}

#[cfg(unix)]
#[test]
fn a_default_folder_that_is_a_link_counts_as_the_real_one() {
    let engine = Engine::new();
    let real = engine.make("dotfiles/robot");
    std::os::unix::fs::symlink(&real, engine.path("home/.robot")).unwrap();
    engine.assert_no_folder(ACCOUNT, &real, Shared);
}

#[test]
fn the_apps_own_variable_changes_the_default_folder() {
    let mut engine = Engine::new();
    let drivers = engine.store.host().drivers().clone();
    let usual = engine.make("home/.robot");
    let moved = engine.make("moved");
    let mut set = |value: &str| {
        let value = OsString::from(value);
        let env = |name: &str| (name == "ROBOT_HOME").then(|| value.clone());
        let home = Some(engine.folder.join("home"));
        engine.context = MutationContext::new(&drivers, home, env);
        let is_free = |folder: &str| {
            let request = engine.request(set_folder(ACCOUNT, folder));
            match engine.store.mutate(request, &engine.context) {
                Ok(_) => true,
                Err(error) => {
                    assert_eq!(error, rejected(ACCOUNT, "config_dir", Shared));
                    false
                }
            }
        };
        (is_free(&usual), is_free(&moved))
    };
    assert_eq!(set(&moved), (true, false));
    assert_eq!(set(""), (false, true), "blank is the same as missing");
    // Where this leads depends on the working folder, so it isn't known. From this test's
    // own working folder, it would lead to the same place.
    let up = "../".repeat(std::env::current_dir().unwrap().components().count());
    let real = Path::new(&moved).canonicalize().unwrap();
    let relative = format!("{up}{}", real.to_str().unwrap().trim_start_matches('/'));
    if cfg!(unix) {
        assert_eq!(Path::new(&relative).canonicalize().unwrap(), real);
    }
    assert_eq!(set(&relative), (true, true));
}

#[test]
fn builtin_drivers_know_their_default_folders() {
    let engine = Engine::new();
    for (driver, default) in [
        ("claude", ".claude"),
        ("codex", ".codex"),
        ("pi", ".pi/agent"),
    ] {
        let account = format!("{driver}_0123456789abcdef");
        let folder = engine.make(&account);
        engine.edit(|saved| {
            saved["instances"][&account] = new_instance(driver);
            saved["instances"][&account]["config_dir"] = json!(folder);
        });
        engine.make(&format!("home/{default}"));
        engine.assert_no_folder(&account, &format!("~/{default}"), Shared);
    }
}

// Resets

#[test]
fn a_reset_restores_the_accounts_own_folder_or_the_system_default() {
    let engine = Engine::new();
    let own = engine.account_folder(ACCOUNT);
    for instance in [ACCOUNT, "robot"] {
        let work = engine.make(&format!("work {instance}"));
        engine.assert_folder(instance, work.clone(), work);
    }
    engine.assert_folder(ACCOUNT, Value::Null, own.clone());
    engine.assert_folder("robot", Value::Null, Value::Null);
    // Again, when there's nothing left to reset. A missing field means the same as null.
    engine.assert_folder(ACCOUNT, Value::Null, own.clone());
    engine.change(json!({ "type": "set_instance_config_dir", "instance_id": ACCOUNT }));
    assert_eq!(engine.instance(ACCOUNT)["config_dir"], json!(own));

    // A reset never creates the folder, and launches say that it's missing.
    let work = engine.make("work");
    engine.assert_folder(ACCOUNT, work.clone(), work);
    std::fs::remove_dir(&own).unwrap();
    engine.assert_folder(ACCOUNT, Value::Null, own.clone());
    assert!(!Path::new(&own).exists());
}

#[test]
fn an_accounts_own_folder_cannot_be_restored_while_another_one_uses_it() {
    let engine = Engine::new();
    let own = engine.account_folder(ACCOUNT);
    let work = engine.make("work");
    engine.assert_folder(ACCOUNT, work.clone(), work);
    engine.assert_folder("robot", own.clone(), own.clone());
    let error = engine.refuse(reset_folder(ACCOUNT));
    assert_eq!(error, rejected(ACCOUNT, "config_dir", Shared));
    engine.change(reset_folder("robot"));
    engine.assert_folder(ACCOUNT, Value::Null, own);
}

#[test]
fn other_broken_folders_never_stop_a_change() {
    let engine = Engine::new();
    let accounts = ["1111111111111111", "2222222222222222", "3333333333333333"];
    let accounts = accounts.map(|suffix| format!("robot_{suffix}"));
    std::fs::write(engine.path("file"), "").unwrap();
    let broken = ["missing", "file/inside", "file"];
    engine.edit(|saved| {
        for (account, folder) in accounts.iter().zip(broken) {
            saved["instances"][account] = new_instance("robot");
            saved["instances"][account]["config_dir"] = json!(engine.path(folder));
        }
    });
    engine.change(rename("robot", "Name"));
    let work = engine.make("work");
    engine.assert_folder("robot", work.clone(), work);
    // Each one can be fixed alone.
    for account in &accounts {
        engine.change(rename(account, "Name"));
        let fixed = engine.make(&format!("fixed {account}"));
        engine.assert_folder(account, fixed.clone(), fixed);
    }
}

#[test]
fn a_very_long_saved_path_never_stops_a_change() {
    let long = format!("{}{}", std::env::temp_dir().display(), "/a".repeat(16_000));
    let engine = Engine::with(|saved| {
        saved["instances"][ACCOUNT]["config_dir"] = json!(long);
    });
    let work = engine.make("work");
    // Test threads have a small stack.
    engine.assert_folder("robot", work.clone(), work);
}

#[cfg(unix)]
#[test]
fn a_folder_that_cannot_be_read_is_refused_but_stops_nothing_else() {
    let engine = Engine::new();
    let inside = engine.make("closed/inside");
    let other = "robot_1111111111111111";
    engine.edit(|saved| {
        saved["instances"][other] = new_instance("robot");
        saved["instances"][other]["config_dir"] = json!(inside);
    });
    set_mode(engine.path("closed"), 0o000);
    // `refuse` can't list this folder.
    let refused = engine.try_change(set_folder("robot", inside.as_str()));
    let work = std::fs::create_dir(engine.path("work"));
    let changed = engine.try_change(set_folder("robot", engine.path("work")));
    set_mode(engine.path("closed"), 0o700);

    let error = refused.unwrap_err();
    assert_private(&error);
    assert_eq!(error, rejected("robot", "config_dir", Unavailable));
    work.unwrap();
    changed.unwrap();
}

#[test]
fn a_reset_ignores_a_shared_folder_that_it_does_not_change() {
    // After an earlier save, the app was started with the main account in this folder.
    let mut engine = Engine::new();
    let drivers = engine.store.host().drivers().clone();
    let account = OsString::from(engine.account_folder(ACCOUNT));
    let home = Some(engine.folder.join("home"));
    let env = |name: &str| (name == "ROBOT_HOME").then(|| account.clone());
    engine.context = MutationContext::new(&drivers, home, env);
    engine.change(json!({
        "type": "set_instance_program", "instance_id": "robot", "value": "broken",
    }));
    engine.change(reset("robot"));
    assert_eq!(engine.instance("robot"), new_instance("robot"));

    // A reset that would move it there is still refused.
    let work = engine.make("work");
    engine.assert_folder("robot", work.clone(), work);
    let error = engine.refuse(reset("robot"));
    assert_eq!(error, rejected("robot", "config_dir", Shared));
}

#[test]
fn the_apps_own_variable_counts_even_if_the_home_folder_is_unknown() {
    let mut engine = Engine::new();
    let work = engine.make("work");
    engine.assert_folder("robot", work.clone(), work);
    let drivers = engine.store.host().drivers().clone();
    let account = OsString::from(engine.account_folder(ACCOUNT));
    let env = |name: &str| (name == "ROBOT_HOME").then(|| account.clone());
    engine.context = MutationContext::new(&drivers, None, env);
    let shared = rejected("robot", "config_dir", Shared);
    assert_eq!(engine.refuse(reset_folder("robot")), shared);
    assert_eq!(engine.refuse(reset("robot")), shared);
}

#[test]
fn a_tilde_in_the_apps_own_variable_means_the_home_folder() {
    for (value, is_home) in [("~/moved", true), ("~//moved", true), ("~moved", false)] {
        let mut engine = Engine::new();
        let drivers = engine.store.host().drivers().clone();
        let moved = engine.make("home/moved");
        let home = Some(engine.folder.join("home"));
        let env = |name: &str| (name == "ROBOT_HOME").then(|| value.into());
        engine.context = MutationContext::new(&drivers, home, env);
        if is_home {
            engine.assert_no_folder(ACCOUNT, &moved, Shared);
        } else {
            // This is relative, so it isn't known.
            engine.assert_folder(ACCOUNT, moved.clone(), moved);
        }
    }
}

#[cfg(unix)]
#[test]
fn a_broken_link_counts_as_the_folder_that_it_would_lead_to() {
    use std::os::unix::fs::symlink;

    type Make = fn(&Engine);
    let cases: [(&str, Make); 5] = [
        ("absolute", |engine| {
            symlink(engine.path("disk/robot"), engine.path("home/.robot")).unwrap();
        }),
        ("relative", |engine| {
            symlink("../disk/robot", engine.path("home/.robot")).unwrap();
        }),
        ("two links", |engine| {
            symlink(engine.path("second"), engine.path("home/.robot")).unwrap();
            symlink("disk/robot", engine.path("second")).unwrap();
        }),
        ("ten links", |engine| {
            symlink(engine.path("link 1"), engine.path("home/.robot")).unwrap();
            for n in 1..9 {
                let next = engine.path(&format!("link {}", n + 1));
                symlink(next, engine.path(&format!("link {n}"))).unwrap();
            }
            symlink(engine.path("disk/robot"), engine.path("link 9")).unwrap();
        }),
        ("a link earlier in the path", |engine| {
            symlink(engine.path("second/robot"), engine.path("home/.robot")).unwrap();
            symlink("disk", engine.path("second")).unwrap();
        }),
    ];
    for (what, make) in cases {
        let engine = Engine::new();
        let on_disk = engine.make("disk/robot");
        make(&engine);
        let work = engine.make("work");
        engine.assert_folder("robot", work.clone(), work);
        engine.assert_folder(ACCOUNT, on_disk.clone(), on_disk);
        // Until it's mounted again.
        std::fs::rename(engine.path("disk"), engine.path("unmounted")).unwrap();
        let shared = rejected("robot", "config_dir", Shared);
        assert_eq!(engine.refuse(reset_folder("robot")), shared, "{what}");
        assert_eq!(engine.refuse(reset("robot")), shared, "{what}");
    }
}

#[cfg(unix)]
#[test]
fn links_in_a_loop_never_stop_a_change() {
    let engine = Engine::new();
    let (first, second) = (engine.path("home/.robot"), engine.path("second"));
    std::os::unix::fs::symlink(&second, &first).unwrap();
    std::os::unix::fs::symlink(&first, &second).unwrap();
    // With a time limit, so that a loop can't make this test hang.
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let work = engine.make("work");
        engine.assert_folder("robot", work.clone(), work);
        engine.change(reset("robot"));
        drop(engine);
        done.send(()).unwrap();
    });
    let result = finished.recv_timeout(Duration::from_secs(30));
    result.expect("the changes must succeed in time");
}
