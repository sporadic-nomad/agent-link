//! Inspect real temporary files across the staging and deletion crash boundaries.
use super::*;
use std::fs;

#[test]
fn interrupted_file_publication_is_invisible_and_recovery_removes_staging_bytes() {
    let app = App::new(true);
    let active = app.set(MARKER);
    let r = app.reference("interrupted");
    drop(app.repo.reserve_secret(&r, app.clock.now()).unwrap());
    let folder = app._dir.path().join("secrets");
    let staging = folder.join("secret-interrupted.pending");
    let final_path = folder.join(format!("secret-{}.plaintext", active.id));
    fs::copy(&final_path, &staging).unwrap();
    assert_eq!(app.store.read_secret(&r).unwrap_err(), SecretError::Missing);
    assert!(app.backend.put(&r.id, &SecretValue::new("retry")).is_err());
    app.clock.advance(600);
    app.store.start_secret_recovery();
    app.drain();
    assert!(!staging.exists());
    assert_eq!(fs::read_to_string(final_path).unwrap(), MARKER);
    app.backend.delete(&r.id).unwrap();
}
/// Cleanup of a reference saved before version 3 only finishes after a store removed
/// something, so the files must say whether they did. A partly written value counts.
#[test]
fn plaintext_deletion_reports_whether_anything_was_there() {
    let app = App::new(true);
    let root = app._dir.path().canonicalize().unwrap();
    let r = app.set(MARKER);
    assert_eq!(app.backend.delete(&r.id).unwrap(), SecretDeletion::Removed);
    assert_eq!(app.backend.delete(&r.id).unwrap(), SecretDeletion::Absent);
    let staging = root.join("secrets").join("secret-staged.pending");
    fs::write(&staging, MARKER).unwrap();
    let staged = SecretId::new("staged").unwrap();
    assert_eq!(
        app.backend.delete(&staged).unwrap(),
        SecretDeletion::Removed
    );
    assert!(!staging.exists());
    let folder = root.join("missing");
    let missing = SecretBackendConfig::PlaintextFile { folder }.store();
    assert_eq!(missing.delete(&r.id).unwrap(), SecretDeletion::Absent);
}
#[cfg(unix)]
#[test]
fn plaintext_requires_private_modes_and_refuses_folder_staging_and_destination_links() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    let app = App::new(true);
    let r = app.set(MARKER);
    let root = app._dir.path().canonicalize().unwrap();
    let folder = root.join("secrets");
    let path = folder.join(format!("secret-{}.plaintext", r.id));
    assert_eq!(folder.metadata().unwrap().mode() & 0o777, 0o700);
    assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
    let set_mode = |p: &std::path::Path, mode| {
        fs::set_permissions(p, fs::Permissions::from_mode(mode)).unwrap()
    };
    set_mode(&path, 0o644);
    assert_eq!(
        app.backend.get(&r.id).unwrap_err(),
        SecretError::Unavailable
    );
    set_mode(&path, 0o600);
    set_mode(&folder, 0o755);
    assert_eq!(
        app.backend.get(&r.id).unwrap_err(),
        SecretError::Unavailable
    );
    set_mode(&folder, 0o700);
    let target = root.join("untouched");
    fs::rename(&path, &target).unwrap();
    symlink(&target, &path).unwrap();
    assert!(app.backend.get(&r.id).is_err());
    assert!(app.backend.delete(&r.id).is_err());
    assert!(
        app.backend
            .put(&r.id, &SecretValue::new("changed"))
            .is_err()
    );
    fs::remove_file(&path).unwrap();
    let staging = folder.join(format!("secret-{}.pending", r.id));
    symlink(&target, &staging).unwrap();
    assert!(
        app.backend
            .put(&r.id, &SecretValue::new("changed"))
            .is_err()
    );
    assert!(app.backend.delete(&r.id).is_err());
    let alias = root.join("alias");
    symlink(&folder, &alias).unwrap();
    for folder in [alias.clone(), alias.join("."), alias.join("nested")] {
        let backend = SecretBackendConfig::PlaintextFile { folder }.store();
        assert!(
            backend
                .put(&legacy("another").id, &SecretValue::new("other"))
                .is_err()
        );
    }
    assert_eq!(fs::read_to_string(target).unwrap(), MARKER);
}

#[cfg(not(all(target_os = "macos", feature = "keychain")))]
#[test]
fn unsupported_keychain_never_falls_back_and_ordinary_settings_save() {
    let mut app = App::new(false);
    let mut config = app.store.host().config().clone();
    config.secret_backend = SecretBackendConfig::OsKeychain {
        service: "offline-test".into(),
    };
    let host = Host::new(config, DriverRegistry::builtin()).unwrap();
    app.store = SettingsStore::new(host.clone(), app.repo.clone());
    let initial = app.repo.row();
    assert_eq!(
        app.change(env("API", true, json!({"op":"set","value":MARKER})))
            .unwrap_err(),
        MutationError::SecretStoreUnavailable
    );
    assert_eq!(app.repo.row(), initial);
    assert!(app.repo.journal_rows().is_empty());
    app.change(json!({"type":"set_instance_display_name","instance_id":"claude","value":"Name"}))
        .unwrap();
    // A reference saved by a supported build can still be removed on this build.
    let unsupported = app.store.clone();
    app.store =
        SettingsStore::new(host, app.repo.clone()).with_secret_store(memory(), app.clock.clone());
    let old = app.set(MARKER);
    app.store = unsupported;
    app.change(json!({"type":"remove_instance_env","instance_id":"claude","name":"API"}))
        .unwrap();
    app.store.start_secret_recovery();
    assert_eq!(
        app.store.read_secret(&old).unwrap_err(),
        SecretError::Unavailable
    );
    assert_eq!(app.repo.journal_rows(), vec![old]);
    assert_eq!(app.repo.sweeps(), 0);
    assert!(!app._dir.path().join("secrets").exists());
}

#[cfg(windows)]
#[test]
fn plaintext_refuses_a_directory_or_file_readable_by_everyone() {
    let app = App::new(true);
    let r = app.set(MARKER);
    let folder = app._dir.path().join("secrets");
    let file = folder.join(format!("secret-{}.plaintext", r.id));
    let grant_read = |path: &std::path::Path| {
        // Well-known Everyone SID is independent of the OS language.
        assert!(
            std::process::Command::new("icacls.exe")
                .arg(path)
                .args(["/grant", "*S-1-1-0:(R)"])
                .status()
                .unwrap()
                .success()
        );
    };
    grant_read(&file);
    assert_eq!(
        app.backend.get(&r.id).unwrap_err(),
        SecretError::Unavailable
    );
    app.backend.delete(&r.id).unwrap();
    assert!(!file.exists());
    grant_read(&folder);
    assert_eq!(
        app.backend
            .put(&legacy("unused").id, &SecretValue::new(MARKER))
            .unwrap_err(),
        SecretError::Unavailable
    );
}

#[cfg(unix)]
#[test]
fn replacing_an_unreadable_file_unlinks_only_the_retired_name() {
    use std::os::unix::fs::PermissionsExt;
    for hard_link in [false, true] {
        let app = App::new(true);
        let old = app.set(MARKER);
        let path = app
            ._dir
            .path()
            .join("secrets")
            .join(format!("secret-{}.plaintext", old.id));
        let backup = app._dir.path().join("backup");
        if hard_link {
            fs::hard_link(&path, &backup).unwrap();
        } else {
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        }
        assert_eq!(
            app.store.read_secret(&old).unwrap_err(),
            SecretError::Unavailable
        );
        let new = app.set("replacement");
        app.drain();
        assert!(!path.exists());
        assert!(app.repo.journal_rows().is_empty());
        assert_eq!(app.store.read_secret(&new).unwrap().expose(), "replacement");
        if hard_link {
            assert_eq!(fs::read_to_string(backup).unwrap(), MARKER);
        }
    }
}
