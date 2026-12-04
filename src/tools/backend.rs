//! Each backend's own rules, checked without creating files. Attachments use the same
//! checks before they write anything.
use super::*;
use std::collections::BTreeMap;

/// Why MCP servers can't be attached with one backend, though they follow the shared
/// rules. It names the servers, by their positions among the added servers, counting from
/// 0, and holds no value. Its text is fixed, and is the one that attachments use.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct McpConflict {
    /// What the conflict is.
    pub kind: McpConflictKind,
    /// The servers that cause it, in the order they were added. For
    /// [`Unsupported`](McpConflictKind::Unsupported), that's every server.
    pub servers: Vec<usize>,
    message: &'static str,
}

impl fmt::Display for McpConflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message)
    }
}

impl std::error::Error for McpConflict {}

impl From<McpConflict> for Error {
    fn from(conflict: McpConflict) -> Self {
        match conflict.kind {
            McpConflictKind::Unsupported => Error::Unsupported(conflict.message.into()),
            _ => Error::InvalidInput(conflict.message.into()),
        }
    }
}

/// The kind of an [`McpConflict`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum McpConflictKind {
    /// There's no MCP mapping, or the policy needs one that this backend doesn't have.
    Unsupported,
    /// Claude or Pi would expand a value, such as `${NAME}`, instead of using it as it is.
    Expansion,
    /// Pi would see two names as the same, because it treats `-` as `_`.
    NameCollision,
    /// Codex servers have different values for the same environment name. It shares one
    /// environment between them.
    SharedEnvironment,
}

impl AgentTools {
    /// Checks one backend's own rules, as an attachment would, without creating files.
    /// `None` means a launch without an MCP mapping. Values are checked as they are, so
    /// check again once every secret value is known. Use [`check`](Self::check) for the
    /// shared rules first: with tools that break one, the result can be either.
    pub fn check_backend(
        &self,
        backend: Option<McpBackend>,
    ) -> std::result::Result<(), McpConflict> {
        let has_mcp = !self.servers.is_empty() || self.policy == McpPolicy::Exclusive;
        let all = || (0..self.servers.len()).collect();
        if has_mcp && backend.is_none() {
            return Err(conflict(
                McpConflictKind::Unsupported,
                all(),
                "profile has no per-run MCP mapping for this transport",
            ));
        }
        if self.policy == McpPolicy::Exclusive && backend != Some(McpBackend::Claude) {
            return Err(conflict(
                McpConflictKind::Unsupported,
                all(),
                "exclusive MCP configuration is supported only by Claude",
            ));
        }
        match backend {
            Some(McpBackend::Codex) if has_mcp => self.check_codex(),
            Some(McpBackend::Claude) if has_mcp => self.check_literal(false),
            Some(McpBackend::Pi) if has_mcp => self.check_literal(true),
            _ => Ok(()),
        }
    }

    /// Unlike headers, Codex `env_vars` forwards names without renaming. Refuse
    /// conflicting server environments instead of silently changing another server.
    fn check_codex(&self) -> std::result::Result<(), McpConflict> {
        // The value of each name, and the first server that set it. `None` is `with_env`.
        let mut shared: BTreeMap<String, (&str, Option<usize>)> = self
            .env
            .iter()
            .map(|(k, v)| (k.to_ascii_uppercase(), (v.as_str(), None)))
            .collect();
        for (index, server) in self.servers.iter().enumerate() {
            for (key, value) in &server.env {
                let key = key.to_ascii_uppercase();
                if let Some((_, first)) = shared.get(&key).filter(|(v, _)| v != value) {
                    return Err(conflict(
                        McpConflictKind::SharedEnvironment,
                        first.iter().copied().chain([index]).collect(),
                        "Codex MCP servers require consistent values for shared environment names",
                    ));
                }
                shared.entry(key).or_insert((value, Some(index)));
            }
        }
        Ok(())
    }

    /// Claude and Pi expand some values in their configuration files.
    fn check_literal(&self, pi: bool) -> std::result::Result<(), McpConflict> {
        let mut pi_names = BTreeMap::new();
        for (index, server) in self.servers.iter().enumerate() {
            if pi {
                if let Some(&first) = pi_names.get(&server.name.replace('-', "_")) {
                    return Err(conflict(
                        McpConflictKind::NameCollision,
                        vec![first, index],
                        "Pi MCP names collide after hyphen normalization",
                    ));
                }
                pi_names.insert(server.name.replace('-', "_"), index);
            }
            let connection = match &server.connection {
                Connection::Stdio(path) => path.to_string_lossy(),
                Connection::Http(url) => url.as_str().into(),
            };
            let values = || server.env.iter().chain(&server.headers).map(|(_, v)| v);
            let expands = std::iter::once(connection.as_ref())
                .chain(server.args.iter().map(String::as_str))
                .chain(values().map(String::as_str))
                .any(|value| value.contains("${"))
                || (pi && values().any(|v| pi_expands_value(v)));
            if expands {
                return Err(conflict(
                    McpConflictKind::Expansion,
                    vec![index],
                    "MCP descriptor would trigger native configuration expansion",
                ));
            }
        }
        Ok(())
    }
}

fn conflict(kind: McpConflictKind, servers: Vec<usize>, message: &'static str) -> McpConflict {
    McpConflict {
        kind,
        servers,
        message,
    }
}

fn pi_expands_value(value: &str) -> bool {
    // Pi's config-value resolver recognizes bare $NAME references and also reduces
    // $$ / $! to literal $ / !. Backslashes do not escape these forms. Braced
    // references are already refused by the shared Claude/Pi guard above.
    value.trim_start().starts_with('!')
        || value.as_bytes().windows(2).any(|pair| {
            pair[0] == b'$'
                && (pair[1].is_ascii_alphabetic() || matches!(pair[1], b'_' | b'$' | b'!'))
        })
}
