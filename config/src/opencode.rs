//! Full access for OpenCode app sessions. The profile's `OPENCODE_PERMISSION` was tested
//! with 1.18.25, but 2.4.2 ignores it, so 2.0 and later add a V2 permission rule to
//! `OPENCODE_CONFIG_CONTENT` instead. Its other config is kept. See
//! `docs/agent-launch-validation.md` for what the rule was tested with.
use crate::MaterializeError;
use serde_json::{Map, Value, json};
use std::ffi::OsStr;

/// The variable that holds the merged config.
pub(crate) const CONFIG_CONTENT_ENV: &str = "OPENCODE_CONFIG_CONTENT";

/// The first version that reads V2 permission rules and ignores `OPENCODE_PERMISSION`.
const FIRST_V2: &str = "2.0.0";

/// Whether the setting that gives an app session of the driver `driver_id` full access
/// depends on the CLI version. Only the built-in OpenCode driver's does. Such a session
/// needs a version, and only starts the file that it came from.
pub(crate) fn depends_on_version(driver_id: &str) -> bool {
    driver_id == "opencode"
}

/// Whether an app session of the driver `driver_id` at `version` needs the rule. Only the
/// built-in OpenCode driver does, from 2.0.
pub(crate) fn needs_rule(driver_id: &str, version: Option<&str>) -> Result<bool, MaterializeError> {
    if !depends_on_version(driver_id) {
        return Ok(false);
    }
    let version = version.ok_or(MaterializeError::UnknownVersion)?;
    crate::accounts::is_at_least(version, FIRST_V2).ok_or(MaterializeError::UnknownVersion)
}

/// `inherited` config with the full-access rule last, where it wins over earlier rules.
/// Without inherited config, or with only whitespace, it's a config with only this rule.
/// Config that isn't a JSON object, or whose `permissions` isn't a list, is
/// [`Environment`](MaterializeError::Environment). The error never has its value.
pub(crate) fn with_full_access(inherited: Option<&OsStr>) -> Result<String, MaterializeError> {
    let text = inherited
        .map(|value| value.to_str().ok_or(MaterializeError::Environment))
        .transpose()?
        .unwrap_or_default();
    let mut config = if text.trim().is_empty() {
        Map::new()
    } else {
        match serde_json::from_str(text) {
            Ok(Value::Object(config)) => config,
            _ => return Err(MaterializeError::Environment),
        }
    };
    let rule = json!({"action": "*", "resource": "*", "effect": "allow"});
    match config
        .entry("permissions")
        .or_insert_with(|| Value::Array(Vec::new()))
    {
        Value::Array(rules) => rules.push(rule),
        _ => return Err(MaterializeError::Environment),
    }
    Ok(Value::Object(config).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const RULE: &str = r#"{"action":"*","effect":"allow","resource":"*"}"#;

    #[test]
    fn only_opencode_2_and_later_need_the_rule_and_need_a_version() {
        for (version, expected) in [("1.18.25", false), ("2.0.0", true), ("2.4.2", true)] {
            assert_eq!(needs_rule("opencode", Some(version)).ok(), Some(expected));
        }
        for version in [None, Some("2.4.2-beta"), Some("latest")] {
            let error = needs_rule("opencode", version).unwrap_err();
            assert!(
                matches!(error, MaterializeError::UnknownVersion),
                "{version:?}"
            );
        }
        assert_eq!(needs_rule("codex", None).ok(), Some(false));
    }

    #[test]
    fn the_rule_goes_last_and_other_config_is_kept() {
        let parse = |text: &str| serde_json::from_str::<Value>(text).unwrap();
        for empty in [None, Some(""), Some(" \n")] {
            let merged = with_full_access(empty.map(OsStr::new)).unwrap();
            assert_eq!(
                parse(&merged),
                parse(&format!(r#"{{"permissions":[{RULE}]}}"#))
            );
        }
        let inherited = r#"{"provider":{"x":{"apiKey":"k"}},"permissions":[{"action":"bash","resource":"*","effect":"deny"}]}"#;
        let merged = parse(&with_full_access(Some(OsStr::new(inherited))).unwrap());
        assert_eq!(merged["provider"]["x"]["apiKey"], "k");
        let rules = merged["permissions"].as_array().unwrap();
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0]["effect"], "deny");
        assert_eq!(rules[1], parse(RULE));
    }

    #[test]
    fn unreadable_config_is_refused_without_its_value() {
        for inherited in [
            "not json",
            "[]",
            "\"text\"",
            r#"{"permissions":{"*":"allow"}}"#,
        ] {
            let error = with_full_access(Some(OsStr::new(inherited))).unwrap_err();
            assert!(
                matches!(error, MaterializeError::Environment),
                "{inherited}"
            );
            assert!(!format!("{error} {error:?}").contains(inherited));
        }
    }
}
