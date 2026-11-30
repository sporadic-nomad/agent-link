//! Which host configurations can start.

mod common;

use std::path::PathBuf;

use agent_link_config::{
    DriverRegistry, Host, HostConfig, HostError, InstanceId, RoleDefault, RoleDescriptor, RoleId,
    SecretBackendConfig,
};
use common::TestProfile;

fn role_id(id: &str) -> RoleId {
    RoleId::new(id).unwrap()
}

fn instance(id: &str) -> InstanceId {
    InstanceId::new(id).unwrap()
}

/// A role that uses this instance by default.
fn uses(role: &str, id: &str) -> RoleDescriptor {
    RoleDescriptor::new(role_id(role), "Label", RoleDefault::Instance(instance(id)))
}

/// A role that follows another one by default.
fn follows(role: &str, other: &str) -> RoleDescriptor {
    RoleDescriptor::new(
        role_id(role),
        "Label",
        RoleDefault::FollowRole(role_id(other)),
    )
}

/// An absolute path on every platform. Nothing is created there.
fn folder(name: &str) -> PathBuf {
    std::env::temp_dir().join(name)
}

fn keychain() -> SecretBackendConfig {
    SecretBackendConfig::OsKeychain {
        service: "test-service".into(),
    }
}

fn start(roles: Vec<RoleDescriptor>) -> Result<Host, HostError> {
    let config = HostConfig::new(roles, folder("accounts"), keychain());
    Host::new(config, DriverRegistry::builtin())
}

#[test]
fn a_valid_host_keeps_its_roles_settings_and_drivers() {
    let roles = vec![
        follows("reviewer", "editor"),
        follows("editor", "writer"),
        uses("writer", "claude").with_description("Writes the text"),
        uses("checker", "codex"),
    ];
    let host = start(roles.clone()).unwrap();
    assert_eq!(host.config().roles, roles);
    assert_eq!(host.config().accounts_root, folder("accounts"));
    assert_eq!(host.config().secret_backend, keychain());
    assert_eq!(host.role(&role_id("editor")), Some(&roles[1]));
    assert_eq!(host.role(&role_id("missing")), None);
    assert_eq!(roles[2].description, "Writes the text");
    assert!(host.drivers().get("claude").is_some());
    // A host may only use terminals, and so need no roles.
    assert!(start(vec![]).is_ok());
}

#[test]
fn every_builtin_that_runs_app_sessions_can_be_a_default() {
    for driver in DriverRegistry::builtin().descriptors() {
        let result = start(vec![uses("writer", &driver.id)]).map(|_| ());
        let expected = match driver.id.as_str() {
            "cursor" => Err(HostError::NoAppSessions {
                role: role_id("writer"),
                instance: instance("cursor"),
            }),
            _ => Ok(()),
        };
        assert_eq!(result, expected, "{}", driver.id);
    }
}

#[test]
fn host_drivers_can_be_defaults_if_they_run_app_sessions() {
    for (profile, works) in [
        (TestProfile::full("robot"), true),
        (TestProfile::new("robot"), false),
    ] {
        let mut drivers = DriverRegistry::builtin();
        drivers.register(profile.driver()).unwrap();
        let roles = vec![uses("writer", "robot")];
        let config = HostConfig::new(roles, folder("accounts"), keychain());
        assert_eq!(Host::new(config, drivers).is_ok(), works);
    }
}

#[test]
fn duplicate_roles_are_refused() {
    let error = start(vec![
        uses("writer", "claude"),
        uses("reviewer", "claude"),
        uses("writer", "codex"),
    ])
    .unwrap_err();
    assert_eq!(error, HostError::DuplicateRole(role_id("writer")));
}

#[test]
fn defaults_must_name_a_known_role_or_builtin_instance() {
    let error = start(vec![
        uses("writer", "claude"),
        follows("reviewer", "editor"),
    ])
    .unwrap_err();
    let expected = HostError::MissingRole {
        role: role_id("reviewer"),
        follows: role_id("editor"),
    };
    assert_eq!(error, expected);

    // An extra account isn't a built-in instance, even for a known driver.
    for missing in ["robot", "claude_0123456789abcdef"] {
        let error = start(vec![uses("writer", missing)]).unwrap_err();
        let expected = HostError::MissingInstance {
            role: role_id("writer"),
            instance: instance(missing),
        };
        assert_eq!(error, expected);
    }
}

#[test]
fn role_loops_are_refused() {
    let loops = [
        vec![follows("writer", "writer")],
        vec![follows("writer", "reviewer"), follows("reviewer", "writer")],
        // The first role leads into a loop that it isn't part of.
        vec![
            follows("writer", "reviewer"),
            follows("reviewer", "editor"),
            follows("editor", "reviewer"),
            uses("checker", "claude"),
        ],
    ];
    for roles in loops {
        let error = start(roles).unwrap_err();
        assert_eq!(error, HostError::RoleLoop(role_id("writer")));
    }
}

#[test]
fn a_followed_default_must_run_app_sessions_too() {
    let error = start(vec![
        follows("reviewer", "writer"),
        uses("writer", "cursor"),
    ])
    .unwrap_err();
    let expected = HostError::NoAppSessions {
        role: role_id("writer"),
        instance: instance("cursor"),
    };
    assert_eq!(error, expected);
}

#[test]
fn roles_need_a_label() {
    for label in ["", " \n"] {
        let default = RoleDefault::Instance(instance("claude"));
        let role = RoleDescriptor::new(role_id("writer"), label, default);
        let error = start(vec![role]).unwrap_err();
        assert_eq!(error, HostError::BlankLabel(role_id("writer")));
    }
}

#[test]
fn folders_must_be_absolute_and_the_service_named() {
    let start = |root: PathBuf, secrets| {
        let config = HostConfig::new(vec![], root, secrets);
        Host::new(config, DriverRegistry::builtin()).map(|_| ())
    };
    let file = |folder| SecretBackendConfig::PlaintextFile { folder };
    let service = |service: &str| SecretBackendConfig::OsKeychain {
        service: service.into(),
    };
    assert_eq!(start(folder("accounts"), file(folder("secrets"))), Ok(()));
    for relative in ["", "accounts", "./accounts"] {
        let result = start(relative.into(), keychain());
        assert_eq!(result, Err(HostError::AccountsRoot));
        let result = start(folder("accounts"), file(relative.into()));
        assert_eq!(result, Err(HostError::SecretBackend));
    }
    for blank in ["", "  ", "a\0b"] {
        let result = start(folder("accounts"), service(blank));
        assert_eq!(result, Err(HostError::SecretBackend));
    }
}

#[test]
fn folders_must_be_usable_as_saved_text() {
    let start = |root: PathBuf, secrets| {
        let config = HostConfig::new(vec![], root, secrets);
        Host::new(config, DriverRegistry::builtin()).map(|_| ())
    };
    let file = |folder| SecretBackendConfig::PlaintextFile { folder };
    let nul = || folder("a\0b");
    assert_eq!(start(nul(), keychain()), Err(HostError::AccountsRoot));
    let result = start(folder("accounts"), file(nul()));
    assert_eq!(result, Err(HostError::SecretBackend));

    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        let name = std::ffi::OsString::from_vec(vec![b'a', 0xff]);
        let not_utf8 = || std::env::temp_dir().join(&name);
        // Account paths are saved as text, but the secrets folder never is.
        assert_eq!(start(not_utf8(), keychain()), Err(HostError::AccountsRoot));
        assert_eq!(start(folder("accounts"), file(not_utf8())), Ok(()));
    }
}

#[test]
fn ids_are_checked_when_made_and_when_read() {
    let longest = "a".repeat(64);
    for good in ["a", "writer", "my-role_2", longest.as_str()] {
        let role: RoleId = serde_json::from_value(good.into()).unwrap();
        assert_eq!(role, role_id(good));
        assert_eq!((role.as_str(), role.to_string()), (good, good.to_string()));
        assert_eq!(serde_json::to_value(&role).unwrap(), good);
        assert_eq!(instance(good).as_str(), good);
    }
    let too_long = "a".repeat(65);
    for bad in [
        "",
        "Private",
        "2private",
        "-private",
        "private text",
        &too_long,
    ] {
        let error = RoleId::new(bad).unwrap_err();
        assert!(!error.to_string().contains("rivate"), "{error}");
        assert!(InstanceId::new(bad).is_err());
        let error = serde_json::from_value::<RoleId>(bad.into()).unwrap_err();
        assert!(!error.to_string().contains("rivate"), "{error}");
        assert!(serde_json::from_value::<InstanceId>(bad.into()).is_err());
    }
}

#[test]
fn debug_output_and_errors_hide_paths_and_the_service() {
    let private = folder("private-folder");
    for secrets in [
        SecretBackendConfig::PlaintextFile {
            folder: private.clone(),
        },
        SecretBackendConfig::OsKeychain {
            service: "private-service".into(),
        },
    ] {
        let config = HostConfig::new(vec![uses("writer", "claude")], private.clone(), secrets);
        let host = Host::new(config.clone(), DriverRegistry::builtin()).unwrap();
        for shown in [
            format!("{config:?}"),
            format!("{:?}", config.secret_backend),
            format!("{host:?}"),
        ] {
            assert!(!shown.contains("private"), "{shown}");
        }
        assert!(format!("{host:?}").contains("writer"));
    }
    let config = HostConfig::new(vec![], "private-root".into(), keychain());
    let error = Host::new(config, DriverRegistry::builtin()).unwrap_err();
    assert!(!format!("{error} {error:?}").contains("private"));
}
