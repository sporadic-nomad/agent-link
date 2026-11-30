//! Agent settings for applications built on [`agent_link`].
//!
//! For now, this crate describes agents and checks the host's configuration. It doesn't
//! load, save or launch anything, and starts no processes.
//!
//! - [`DriverRegistry`] describes each agent: what it supports on each [`Transport`], how to
//!   sign in, whether extra accounts are possible, and its own form fields
//!   ([`FieldDescriptor`]). Most of this comes from its
//!   [`AgentProfile`](agent_link::agent::AgentProfile), and a [`Driver`] adds the rest. A
//!   UI can build the whole form from a [`DriverDescriptor`], without knowing the agent.
//! - [`Host`] checks an application's [roles](RoleDescriptor), accounts folder and secret
//!   store before anything uses them. **The application chooses all of these.** This crate
//!   has no roles of its own.
//!
//! Errors never repeat labels, paths, values or invalid IDs.
//!
//! ```
//! use agent_link_config::{
//!     DriverRegistry, Host, HostConfig, InstanceId, RoleDefault, RoleDescriptor, RoleId,
//!     SecretBackendConfig, Transport,
//! };
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let writer = RoleId::new("writer")?;
//! let claude = InstanceId::new("claude")?;
//! let roles = vec![
//!     RoleDescriptor::new(writer.clone(), "Writer", RoleDefault::Instance(claude)),
//!     // Uses the same agent as the writer until it's assigned one.
//!     RoleDescriptor::new(
//!         RoleId::new("reviewer")?,
//!         "Reviewer",
//!         RoleDefault::FollowRole(writer),
//!     ),
//! ];
//! let data = std::env::temp_dir().join("example-app");
//! let secrets = SecretBackendConfig::OsKeychain {
//!     service: "example-app".into(),
//! };
//! let config = HostConfig::new(roles, data.join("accounts"), secrets);
//! let host = Host::new(config, DriverRegistry::builtin())?;
//!
//! let cursor = host.drivers().get("cursor").expect("a built-in driver");
//! assert!(cursor.untested && cursor.transport(Transport::AppSession).is_none());
//! # Ok(())
//! # }
//! ```

#![warn(missing_docs)]

/// Runs the README's example as a doc test.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

mod driver;
mod field;
mod host;
mod id;

pub use driver::{
    Driver, DriverDescriptor, DriverError, DriverRegistry, Platform, SignInSupport, Transport,
    TransportSupport,
};
pub use field::{
    FieldControl, FieldDescriptor, FieldProblem, FieldTarget, SelectOption, TextFormat,
    VisibilityRule,
};
pub use host::{Host, HostConfig, HostError, RoleDefault, RoleDescriptor, SecretBackendConfig};
pub use id::{InstanceId, InvalidId, MAX_DRIVER_ID, RoleId};
