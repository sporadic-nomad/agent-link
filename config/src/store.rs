//! Loads the settings document, and also creates, upgrades or locks it.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;

use serde::Deserialize;
use serde::de::{Deserializer, Error as _, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value, json};

use crate::check::{self, InvalidSettings, MAX_DOCUMENT_BYTES};
use crate::host::Host;
use crate::id::InstanceId;
use crate::instance::AgentInstanceConfig;
use crate::repository::{
    CommitOutcome, RepositoryError, SettingsCommit, SettingsRepository, StoredSettings,
};
use crate::settings::AgentSettings;

/// Changes a document from one schema version to the next, except for `schema_version`,
/// which is set afterwards. If something isn't as expected, leave it. The document is
/// checked after the last step, and nothing is saved if it isn't valid.
///
/// It's public only for this crate's tests.
#[doc(hidden)]
pub type UpgradeStep = fn(&mut Map<String, Value>);

/// The steps, in order. The first one upgrades version 1.
pub(crate) const UPGRADES: &[UpgradeStep] =
    &[join_model_choices, record_secret_stores, keep_mcp_settings];

/// Version 1 had a `model`, and `model_options` with at most its `effort`. Version 2 has
/// one `model_choice` instead, **which it needs.** An instance that version 1 doesn't
/// allow never gets one, even if it already had that field, so its document still locks.
fn join_model_choices(document: &mut Map<String, Value>) {
    let Some(Value::Object(instances)) = document.get_mut("instances") else {
        return;
    };
    for instance in instances.values_mut().filter_map(Value::as_object_mut) {
        let Some(choice) = joined_choice(instance) else {
            instance.remove("model_choice");
            continue;
        };
        instance.remove("model");
        instance.remove("model_options");
        instance.insert("model_choice".into(), choice);
    }
}

/// The choice in a version 1 instance, or `None` if version 1 doesn't allow it.
fn joined_choice(instance: &Map<String, Value>) -> Option<Value> {
    if instance.contains_key("model_choice") {
        return None;
    }
    let options = instance.get("model_options")?.as_object()?;
    let effort = options.get("effort");
    match (instance.get("model")?, effort, options.len()) {
        (Value::Null, None, 0) => Some(Value::Null),
        (model @ Value::String(_), None, 0) => Some(json!({ "model": model, "effort": null })),
        (model @ Value::String(_), Some(effort @ Value::String(_)), 1) => {
            Some(json!({ "model": model, "effort": effort }))
        }
        _ => None,
    }
}

/// Version 3 secret references name the exact store that has them, as `store`, **which
/// they need.** A version 2 reference doesn't know its store, so it gets `null`, and any
/// store of its kind can still read and delete it. One that already has a `store`, which
/// version 2 doesn't allow, loses it, so its document still locks.
///
/// Only the places that hold a saved value are changed. A plain value can hold any JSON,
/// even JSON that looks like a secret, so it's never searched.
fn record_secret_stores(document: &mut Map<String, Value>) {
    for (key, items) in document.iter_mut() {
        let Value::Object(items) = items else {
            continue;
        };
        for item in items.values_mut().filter_map(Value::as_object_mut) {
            match key.as_str() {
                "instances" => {
                    for (field, values) in item.iter_mut() {
                        match (field.as_str(), values) {
                            ("environment", Value::Array(named)) => {
                                named.iter_mut().for_each(record_named_store);
                            }
                            ("driver_fields", Value::Object(fields)) => {
                                fields.values_mut().for_each(record_store);
                            }
                            _ => {}
                        }
                    }
                }
                "mcp_servers" => {
                    let Some(Value::Object(transport)) = item.get_mut("transport") else {
                        continue;
                    };
                    for (field, values) in transport.iter_mut() {
                        if let ("environment" | "headers", Value::Array(named)) =
                            (field.as_str(), values)
                        {
                            named.iter_mut().for_each(record_named_store);
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

fn record_named_store(named: &mut Value) {
    if let Some(value) = named.get_mut("value") {
        record_store(value);
    }
}

fn record_store(value: &mut Value) {
    let Some(value) = value.as_object_mut() else {
        return;
    };
    if value.get("kind").and_then(Value::as_str) != Some("secret") {
        return;
    }
    let Some(Value::Object(reference)) = value.get_mut("reference") else {
        return;
    };
    if reference.remove("store").is_none() {
        reference.insert("store".into(), Value::Null);
    }
}

/// Version 4 keeps MCP data as saved. Shared attachment checks belong to MCP edits
/// and launches, so older values can be repaired without locking the whole document.
fn keep_mcp_settings(_: &mut Map<String, Value>) {}

/// The version that all these steps lead to.
pub(crate) const fn current_version(upgrades: &[UpgradeStep]) -> u32 {
    // There will never be that many steps.
    upgrades.len() as u32 + 1
}

/// How many times one load tries to save, if other engines keep changing the row first.
const MAX_SAVES: usize = 3;

/// One host's saved settings. Several engines can share a repository.
#[derive(Clone)]
pub struct SettingsStore {
    pub(crate) worker: Arc<crate::secret_worker::Worker>,
    host: Host,
    pub(crate) repository: Arc<dyn SettingsRepository>,
    upgrades: Vec<UpgradeStep>,
    /// Random bits for a new account's ID, or `None` if there aren't any.
    pub(crate) account_ids: fn() -> Option<u64>,
}

/// What a load found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadedSettings {
    /// Settings that can be used and changed.
    Ready {
        /// The saved revision, which a change must be based on.
        revision: u64,
        /// The settings, including [`added`](Self::Ready::added). Those can put it over a
        /// limit, so use [`SettingsStore::json_to_save`] to check and save a change.
        settings: AgentSettings,
        /// Instances that aren't saved, because their drivers are newly registered.
        added: BTreeSet<InstanceId>,
    },
    /// Settings that can't be used.
    Locked(LockedSettings),
}

/// Saved settings that this release can't use, without any of their contents. **Don't save
/// anything, create or delete secrets, or launch agents.** The row stays as it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LockedSettings {
    /// The document's schema version, if it has one that can be read.
    pub schema_version: Option<u32>,
    /// The saved revision.
    pub revision: u64,
    /// Why the settings are locked.
    pub reason: LockReason,
}

/// Why settings are locked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum LockReason {
    /// The document isn't JSON.
    InvalidJson,
    /// It's JSON, but it isn't valid, or saving it would change it. Or it can't be
    /// upgraded.
    Invalid,
    /// A newer release saved it.
    NewerSchema,
}

/// Why settings can't be loaded. It never holds a value.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum LoadError {
    /// The repository failed. **This is never a first start**, and never replaces a row.
    #[error(transparent)]
    Repository(#[from] RepositoryError),
    /// The settings for a first start aren't valid, for example because the host has
    /// registered too many drivers. Nothing was saved.
    #[error("the default agent settings aren't valid: {0}")]
    Defaults(InvalidSettings),
    /// Nobody knows if the first or upgraded document was saved. After another read, it
    /// still wasn't there. It isn't sent again, but a later load can start over.
    #[error("it isn't known whether the agent settings were saved")]
    UnknownResult,
    /// Other engines kept changing the row before it could be saved.
    #[error("the agent settings kept changing")]
    Contended,
}

/// What reading the row led to.
enum Read {
    Done(LoadedSettings),
    /// Save this first.
    Save(Unsaved),
}

/// A valid document for a first start, or after an upgrade.
struct Unsaved {
    /// The row's revision. `None` means that there isn't a row yet.
    expected_revision: Option<u64>,
    settings: AgentSettings,
    json: String,
}

impl SettingsStore {
    /// The settings in `repository`, checked against the host's drivers. This doesn't read
    /// anything yet.
    pub fn new(host: Host, repository: Arc<dyn SettingsRepository>) -> Self {
        let worker = crate::secret_worker::Worker::new(
            host.config().secret_backend.store(),
            Arc::new(crate::SystemSecretClock),
        );
        Self {
            worker: Arc::new(worker),
            host,
            repository,
            upgrades: UPGRADES.to_vec(),
            account_ids: random_bits,
        }
    }

    /// Replaces the upgrade steps, which also changes the current version. **This is only
    /// for this crate's tests.** In an app, it would lock settings for everyone else.
    #[doc(hidden)]
    #[must_use]
    pub fn with_upgrades(mut self, upgrades: Vec<UpgradeStep>) -> Self {
        self.upgrades = upgrades;
        self
    }

    /// Replaces the random numbers for new accounts' IDs. **This is only for this crate's
    /// tests.** In an app, IDs that can be guessed or repeated aren't safe.
    #[doc(hidden)]
    #[must_use]
    pub fn with_account_ids(mut self, account_ids: fn() -> Option<u64>) -> Self {
        self.account_ids = account_ids;
        self
    }

    /// The host that this is for.
    pub fn host(&self) -> &Host {
        &self.host
    }

    /// Reads the latest settings. If there's no row, this saves the defaults as revision 1.
    /// If the row is from an older release, it upgrades it. Otherwise, it only reads.
    /// Repository calls can block.
    ///
    /// - If another engine saves first, its row is read instead.
    /// - If nobody knows whether a save worked, the row is read once more, and the save is
    ///   never sent again.
    pub fn load(&self) -> Result<LoadedSettings, LoadError> {
        let mut error = LoadError::Contended;
        for _ in 0..MAX_SAVES {
            let unsaved = match self.read()? {
                Read::Done(loaded) => return Ok(loaded),
                Read::Save(unsaved) => unsaved,
            };
            let json = &unsaved.json;
            let (outcome, revision) = match unsaved.expected_revision {
                None => (self.repository.initialize(json)?, 1),
                Some(expected_revision) => {
                    let commit = SettingsCommit {
                        expected_revision,
                        json,
                    };
                    let outcome = self.repository.commit(commit)?;
                    (outcome, expected_revision.saturating_add(1))
                }
            };
            match outcome {
                CommitOutcome::Saved => return Ok(self.ready(revision, unsaved.settings)),
                CommitOutcome::Conflict => {}
                CommitOutcome::Unknown => {
                    error = LoadError::UnknownResult;
                    break;
                }
            }
        }
        // The last save may have worked after all, or another engine's did.
        match self.read()? {
            Read::Done(loaded) => Ok(loaded),
            Read::Save(_) => Err(error),
        }
    }

    /// Checks the document and returns the text to save. **Never save any other
    /// text.** This doesn't save it. `added` must be from the load that the change was
    /// based on.
    ///
    /// The text leaves out each added instance that hasn't changed, unless a saved role
    /// uses it, and the next load adds it again. So however many drivers are new, they can't
    /// put other changes over a limit.
    ///
    /// The document check accepts legacy MCP settings for repair. Use
    /// [`SettingsStore::mutate`] for MCP changes that must satisfy attachment rules.
    pub fn json_to_save(
        &self,
        settings: &AgentSettings,
        added: &BTreeSet<InstanceId>,
    ) -> Result<String, InvalidSettings> {
        let used: BTreeSet<_> = settings.roles.values().collect();
        let left_out = added.iter().filter(|id| {
            let new = AgentInstanceConfig::new(id.as_str());
            !used.contains(id) && settings.instances.get(id) == Some(&new)
        });
        let version = current_version(&self.upgrades);
        check::to_json(settings, &left_out.collect(), version)
    }

    /// Reads the row once, and saves nothing.
    fn read(&self) -> Result<Read, LoadError> {
        let drivers = self.host.drivers();
        let version = current_version(&self.upgrades);
        let Some(row) = self.repository.load()? else {
            let mut settings = AgentSettings::new(drivers);
            settings.schema_version = version;
            let json = check::to_json(&settings, &BTreeSet::new(), version)
                .map_err(LoadError::Defaults)?;
            return Ok(Read::Save(Unsaved {
                expected_revision: None,
                settings,
                json,
            }));
        };
        Ok(match self.decode(&row) {
            Err(locked) => Read::Done(LoadedSettings::Locked(locked)),
            Ok((settings, None)) => Read::Done(self.ready(row.revision, settings)),
            Ok((settings, Some(json))) => Read::Save(Unsaved {
                expected_revision: Some(row.revision),
                settings,
                json,
            }),
        })
    }

    /// Adds an instance for each newly registered driver. This comes after the document's
    /// checks and any save. So the new instances can't put it over a limit and lock it, and
    /// engines with different drivers never compete.
    fn ready(&self, revision: u64, mut settings: AgentSettings) -> LoadedSettings {
        let added = settings.add_builtins(self.host.drivers());
        LoadedSettings::Ready {
            revision,
            settings,
            added,
        }
    }

    /// The settings in a row that another engine saved, if they can be used. This saves
    /// nothing, so a later load still does any upgrade.
    pub(crate) fn settings_in(&self, row: &StoredSettings) -> Option<AgentSettings> {
        let (mut settings, _) = self.decode(row).ok()?;
        settings.add_builtins(self.host.drivers());
        Some(settings)
    }

    /// Returns the current document, and the text to save if it had to be upgraded.
    ///
    /// The version comes first, because nothing else in a newer document can be relied on.
    fn decode(
        &self,
        row: &StoredSettings,
    ) -> Result<(AgentSettings, Option<String>), LockedSettings> {
        let mut locked = LockedSettings {
            schema_version: None,
            revision: row.revision,
            reason: LockReason::InvalidJson,
        };
        if serde_json::from_str::<IgnoredAny>(&row.json).is_err() {
            return Err(locked);
        }
        locked.reason = LockReason::Invalid;
        let Ok(Header { schema_version }) = serde_json::from_str(&row.json) else {
            return Err(locked);
        };
        // A newer version may not even fit.
        locked.schema_version = u32::try_from(schema_version).ok();
        match locked.schema_version {
            Some(found) if found <= current_version(&self.upgrades) => {
                self.parse(found, &row.json).ok_or(locked)
            }
            _ => {
                locked.reason = LockReason::NewerSchema;
                Err(locked)
            }
        }
    }

    /// Reads a document with a supported version. The errors aren't used, because they
    /// could show saved values.
    fn parse(&self, found: u32, text: &str) -> Option<(AgentSettings, Option<String>)> {
        // Versions start at 1.
        let done = usize::try_from(found.checked_sub(1)?).ok()?;
        if text.len() > MAX_DOCUMENT_BYTES {
            return None;
        }
        serde_json::from_str::<UniqueKeys>(text).ok()?;
        let mut document: Map<String, Value> = serde_json::from_str(text).ok()?;
        for (upgrade, version) in self.upgrades.get(done..)?.iter().zip(found + 1..) {
            upgrade(&mut document);
            document.insert("schema_version".into(), version.into());
        }
        let document = Value::Object(document);
        let settings = AgentSettings::deserialize(&document).ok()?;
        // Serde accepts more than it writes: a missing optional field, a list instead of
        // an object, or a repeated item in a set. Saving would change those, so they're
        // refused too. Then a later save can never lose anything.
        if serde_json::to_value(&settings).ok()? != document {
            return None;
        }
        let version = current_version(&self.upgrades);
        let json = check::to_json(&settings, &BTreeSet::new(), version).ok()?;
        Some((settings, (found < version).then_some(json)))
    }
}

fn random_bits() -> Option<u64> {
    let mut bits = [0; 8];
    getrandom::fill(&mut bits).ok()?;
    Some(u64::from_ne_bytes(bits))
}

/// The only part of a document that every release can read. Later ones can't change it.
#[derive(Deserialize)]
struct Header {
    schema_version: u64,
}

/// Any JSON where no object repeats a key. Reading it into a map would keep only the last
/// value, and saving would then lose the others.
struct UniqueKeys;

impl<'de> Deserialize<'de> for UniqueKeys {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(Self)
    }
}

impl<'de> Visitor<'de> for UniqueKeys {
    type Value = Self;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JSON without repeated keys")
    }

    fn visit_unit<E>(self) -> Result<Self, E> {
        Ok(self)
    }

    fn visit_bool<E>(self, _: bool) -> Result<Self, E> {
        Ok(self)
    }

    fn visit_i64<E>(self, _: i64) -> Result<Self, E> {
        Ok(self)
    }

    fn visit_u64<E>(self, _: u64) -> Result<Self, E> {
        Ok(self)
    }

    fn visit_f64<E>(self, _: f64) -> Result<Self, E> {
        Ok(self)
    }

    fn visit_str<E>(self, _: &str) -> Result<Self, E> {
        Ok(self)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<Self, A::Error> {
        while items.next_element::<Self>()?.is_some() {}
        Ok(self)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut entries: A) -> Result<Self, A::Error> {
        let mut keys = BTreeSet::new();
        while let Some(key) = entries.next_key::<String>()? {
            entries.next_value::<Self>()?;
            if !keys.insert(key) {
                return Err(A::Error::custom("a key is repeated"));
            }
        }
        Ok(self)
    }
}
