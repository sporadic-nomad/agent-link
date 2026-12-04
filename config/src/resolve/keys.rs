//! Hash named, versioned, length-prefixed components. JSON supplies type tags,
//! string escaping and sequence boundaries inside each component; maps are sorted.
use super::*;
use sha2::{Digest, Sha256};

struct Key(Sha256);
impl Key {
    fn new(domain: &str) -> Self {
        let mut key = Self(Sha256::new());
        key.bytes(domain.as_bytes());
        key
    }
    fn bytes(&mut self, bytes: &[u8]) {
        self.0.update((bytes.len() as u64).to_be_bytes());
        self.0.update(bytes);
    }
    fn part(&mut self, name: &str, value: impl Serialize) {
        self.bytes(name.as_bytes());
        self.bytes(&serde_json::to_vec(&value).expect("key components have string map keys"));
    }
    fn finish(self) -> String {
        format!("{:x}", self.0.finalize())
    }
}

/// Treat a secret ID and plain text equal to that ID as different inputs.
#[derive(Serialize)]
enum Identity<'a> {
    Plain(&'a serde_json::Value),
    Secret(&'a crate::SecretRef),
}
impl<'a> From<&'a StoredValue> for Identity<'a> {
    fn from(value: &'a StoredValue) -> Self {
        match value {
            StoredValue::Plain { value } => Self::Plain(value),
            StoredValue::Secret { reference } => Self::Secret(reference),
        }
    }
}

pub(super) fn account(
    instance: &AgentInstanceConfig,
    driver: &DriverDescriptor,
    profile: &dyn AgentProfile,
    inherit: bool,
) -> String {
    let mut key = Key::new("agent-link-config/account/v1");
    key.part("config_dir", &instance.config_dir);
    key.part("inherit_credentials", inherit);
    let routing: BTreeSet<_> = profile
        .routing_env()
        .iter()
        .map(|name| crate::check::variable_key(name))
        .collect();
    let env = instance
        .environment
        .iter()
        .filter(|v| routing.contains(&crate::check::variable_key(&v.name)))
        .map(|v| (&v.name, Identity::from(&v.value)))
        .collect::<BTreeMap<_, _>>();
    key.part("routing_environment", env);
    let fields = driver
        .fields
        .iter()
        .filter(|field| field.routing)
        .filter_map(|field| {
            Some((
                &field.key,
                Identity::from(active_field(instance, &field.key)?),
            ))
        })
        .collect::<BTreeMap<_, _>>();
    key.part("routing_fields", fields);
    key.finish()
}

pub(super) fn launch(
    binding: &ConversationBinding,
    record: &LaunchRecord,
    inputs: &ResolvedInputs,
) -> String {
    let mut key = Key::new("agent-link-config/launch/v1");
    key.part("binding", binding);
    key.part("transport", inputs.transport);
    key.part("launchers", &inputs.launchers);
    key.part("model", &record.model);
    key.part("effort", &record.effort);
    key.part("extra_args", &inputs.extra_args);
    key.part("field_args", &inputs.field_args);
    let environment = inputs
        .environment
        .iter()
        .map(|(name, v)| (name, Identity::from(v)))
        .collect::<BTreeMap<_, _>>();
    key.part("environment", environment);
    key.part("mcp_servers", &record.mcp_server_ids);
    // Names, programs, addresses and plain values, with secret IDs instead of values. Only
    // a launch with servers has it, so other launches keep their keys.
    if let Some(mcp) = &inputs.mcp {
        key.part("mcp_server_settings", &mcp.servers);
    }
    key.finish()
}
