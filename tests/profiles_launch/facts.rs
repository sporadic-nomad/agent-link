//! Profile facts (names, variables, sign-in, separation evidence) and the checks of the
//! operator's own arguments and variables. `docs/permissions-and-probes.md` lists the
//! sources of the expected values.

use agent_link::Error;
use agent_link::agent::{
    AgentProfile, ModelChoice, RpcLaunch, RpcLaunchOptions, SeparationEvidence, SignInCommand,
};

use super::{IDS, Scripted, profile};

/// Stands for anything private in an argument. No error may repeat it.
const PRIVATE: &str = "s3cret";

fn words(text: &str) -> Vec<&str> {
    text.split_whitespace().collect()
}

fn check_args(id: &str, args: &[&str]) -> agent_link::Result<()> {
    let args: Vec<String> = args.iter().map(|arg| (*arg).into()).collect();
    profile(id).check_user_args(&args)
}

/// The arguments are refused, and the error names `conflict` but no argument's value.
fn assert_args_refused(id: &str, args: &[&str], conflict: &str) {
    let error = match check_args(id, args) {
        Err(error @ Error::InvalidInput(_)) => error,
        other => panic!("{id} {args:?}: {other:?}"),
    };
    for text in [error.to_string(), format!("{error:?}")] {
        assert!(text.contains(conflict), "{id} {args:?}: {text}");
        assert!(!text.contains(PRIVATE), "{id} {args:?}: {text}");
    }
}

#[test]
fn a_three_method_host_profile_has_no_facts_and_accepts_every_input() {
    let host: &dyn AgentProfile = &Scripted;
    assert_eq!(host.display_name(), host.id());
    assert_eq!(host.homepage(), None);
    assert_eq!(host.config_dir_env(), None);
    assert_eq!(host.default_config_dir(), None);
    assert!(host.shared_login_dirs().is_empty());
    assert!(host.api_key_env().is_empty());
    assert!(host.routing_env().is_empty());
    assert!(host.login_storage_env().is_empty());
    assert!(host.model_list_env().is_empty());
    assert_eq!(host.sign_in_command(), None);
    assert!(host.separation_evidence().is_empty());
    assert!(host.efforts().is_empty());
    assert_eq!(host.default_model_alias(), None);
    let args = ["--model", "x", "--dangerously-skip-permissions", "mcp"].map(String::from);
    host.check_user_args(&args).unwrap();
    for name in ["HOME", "CLAUDE_CONFIG_DIR", "OPENCODE_PERMISSION"] {
        host.check_user_env(name).unwrap();
    }
}

#[test]
fn builtins_name_themselves_their_homepage_and_config_folder_variable() {
    let claude = "https://claude.com/product/claude-code";
    let agy = "https://antigravity.google/product/antigravity-cli";
    for (id, name, homepage, config_dir) in [
        ("claude", "Claude", claude, Some("CLAUDE_CONFIG_DIR")),
        (
            "codex",
            "Codex",
            "https://developers.openai.com/codex",
            Some("CODEX_HOME"),
        ),
        (
            "opencode",
            "OpenCode",
            "https://opencode.ai",
            Some("OPENCODE_CONFIG_DIR"),
        ),
        ("pi", "Pi", "https://pi.dev", Some("PI_CODING_AGENT_DIR")),
        (
            "cursor",
            "Cursor",
            "https://cursor.com/cli",
            Some("CURSOR_CONFIG_DIR"),
        ),
        ("antigravity", "Antigravity", agy, None),
    ] {
        let p = profile(id);
        assert_eq!(p.display_name(), name);
        assert_eq!(p.homepage(), Some(homepage), "{id}");
        assert_eq!(p.config_dir_env(), config_dir, "{id}");
        // Only Claude and Codex passed the live separation test (T-041), and only on macOS
        // arm64. `docs/agent-launch-validation.md#separate-accounts` has the results.
        let passed = match id {
            "claude" => vec![SeparationEvidence::passed(
                "2.1.337",
                "macos",
                "aarch64",
                "2026-12-05",
            )],
            "codex" => vec![SeparationEvidence::passed(
                "0.174.0",
                "macos",
                "aarch64",
                "2026-12-05",
            )],
            _ => vec![],
        };
        assert_eq!(p.separation_evidence(), passed, "{id}");
    }
}

#[test]
fn builtins_give_their_default_config_folder_only_if_it_is_known() {
    for (id, folder) in [
        ("claude", Some(".claude")),
        ("codex", Some(".codex")),
        ("pi", Some(".pi/agent")),
        ("opencode", None),
        ("cursor", None),
        ("antigravity", None),
    ] {
        let p = profile(id);
        assert_eq!(p.default_config_dir(), folder, "{id}");
        // Without the variable, there's no other folder to keep apart.
        assert!(folder.is_none() || p.config_dir_env().is_some(), "{id}");
    }
}

#[test]
fn only_claude_has_a_login_folder_that_every_config_folder_shares() {
    for id in ["codex", "opencode", "cursor", "pi", "antigravity"] {
        assert!(profile(id).shared_login_dirs().is_empty(), "{id}");
    }
    // Anthropic profiles, which Claude reads whatever `CLAUDE_CONFIG_DIR` is.
    let expected = if cfg!(windows) {
        "AppData/Roaming/Anthropic"
    } else {
        ".config/anthropic"
    };
    assert_eq!(profile("claude").shared_login_dirs(), [expected]);
}

#[test]
fn only_claude_lists_its_default_model_under_another_name() {
    for id in ["claude", "codex", "opencode", "cursor", "pi", "antigravity"] {
        let expected = (id == "claude").then_some("default");
        assert_eq!(profile(id).default_model_alias(), expected, "{id}");
    }
    let copy = profile("claude").leaving_trust_to_user().unwrap();
    assert_eq!(copy.default_model_alias(), Some("default"));
}

#[test]
fn builtins_keep_key_routing_and_login_storage_variables_apart() {
    let aws_keys = "AWS_ACCESS_KEY_ID AWS_SECRET_ACCESS_KEY AWS_SESSION_TOKEN \
        AWS_BEARER_TOKEN_BEDROCK AWS_WEB_IDENTITY_TOKEN_FILE \
        AWS_CONTAINER_AUTHORIZATION_TOKEN AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE";
    let aws_routing = "AWS_PROFILE AWS_REGION AWS_DEFAULT_REGION AWS_CONFIG_FILE \
        AWS_SHARED_CREDENTIALS_FILE AWS_ROLE_ARN AWS_CONTAINER_CREDENTIALS_RELATIVE_URI \
        AWS_CONTAINER_CREDENTIALS_FULL_URI AWS_EC2_METADATA_SERVICE_ENDPOINT \
        AWS_ENDPOINT_URL AWS_ENDPOINT_URL_BEDROCK AWS_ENDPOINT_URL_BEDROCK_RUNTIME \
        AWS_ENDPOINT_URL_STS AWS_ENDPOINT_URL_SSO AWS_ENDPOINT_URL_SSO_OIDC \
        AWS_ENDPOINT_URL_SIGNIN AWS_DEFAULT_PROFILE AWS_ACCOUNT_ID AWS_ROLE_SESSION_NAME \
             AWS_LOGIN_CACHE_DIRECTORY AWS_IGNORE_CONFIGURED_ENDPOINT_URLS \
             AWS_USE_FIPS_ENDPOINT AWS_USE_DUALSTACK_ENDPOINT";
    let sorted = |mut names: Vec<&'static str>| {
        names.sort_unstable();
        names
    };
    for (id, keys, routing, storage) in [
        (
            "claude",
            "ANTHROPIC_API_KEY ANTHROPIC_AUTH_TOKEN CLAUDE_CODE_OAUTH_TOKEN \
             CLAUDE_CODE_OAUTH_REFRESH_TOKEN CLAUDE_CODE_OAUTH_SCOPES ANTHROPIC_AWS_API_KEY \
             ANTHROPIC_FOUNDRY_API_KEY ANTHROPIC_FOUNDRY_AUTH_TOKEN ANTHROPIC_IDENTITY_TOKEN \
             ANTHROPIC_IDENTITY_TOKEN_FILE CLAUDE_CODE_CLIENT_CERT CLAUDE_CODE_CLIENT_KEY \
             CLAUDE_CODE_CLIENT_KEY_PASSPHRASE AZURE_CLIENT_SECRET \
             CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR \
             CLAUDE_CODE_GATEWAY_TOKEN CLAUDE_CODE_GATEWAY_TOKEN_FILE_DESCRIPTOR \
             CLAUDE_CODE_HOST_CREDS_FILE CLAUDE_CODE_HOST_AUTH_ENV_VAR \
             CLAUDE_CODE_SESSION_ACCESS_TOKEN CLAUDE_CODE_SESSIONS_OAUTH_TOKEN \
             CLAUDE_SESSION_INGRESS_TOKEN_FILE CLAUDE_CODE_WEBSOCKET_AUTH_FILE_DESCRIPTOR \
             AZURE_CLIENT_CERTIFICATE_PATH AZURE_CLIENT_CERTIFICATE_PASSWORD \
             AZURE_PASSWORD AZURE_FEDERATED_TOKEN_FILE IDENTITY_HEADER MSI_SECRET \
             CLOUDSDK_AUTH_ACCESS_TOKEN CLOUDSDK_AUTH_ACCESS_TOKEN_FILE \
             CLOUDSDK_AUTH_CREDENTIAL_FILE_OVERRIDE CLOUDSDK_AUTH_AUTHORIZATION_TOKEN_FILE \
             GOOGLE_OAUTH_ACCESS_TOKEN GOOGLE_GHA_CREDS_PATH AWS_SECURITY_TOKEN \
             CLAUDE_CODE_MARL_SORREL CLAUDE_CODE_MARL_SORREL_UNTIL CLAUDE_TRUSTED_DEVICE_TOKEN \
             CLAUDE_BRIDGE_OAUTH_TOKEN CLAUDE_BG_SESSION_CREDENTIAL CLAUDE_BG_AUTH_SNAPSHOT_PATH \
             CLAUDE_CODE_ARTIFACTS_API_TOKEN CLAUDE_CODE_MEMORY_API_TOKEN \
             CLAUDE_CODE_MESSAGING_TOKEN CLAUDE_CODE_SLACK_TAG_TOKEN",
            "ANTHROPIC_BASE_URL ANTHROPIC_CUSTOM_HEADERS ANTHROPIC_SCOPE ANTHROPIC_PROFILE \
             ANTHROPIC_FEDERATION_RULE_ID ANTHROPIC_ORGANIZATION_ID ANTHROPIC_SERVICE_ACCOUNT_ID \
             ANTHROPIC_WORKSPACE_ID CLAUDE_CODE_USE_BEDROCK CLAUDE_CODE_USE_VERTEX \
             CLAUDE_CODE_USE_FOUNDRY CLAUDE_CODE_USE_MANTLE CLAUDE_CODE_USE_ANTHROPIC_AWS \
             CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD CLAUDE_CODE_USE_GATEWAY \
             CLAUDE_CODE_SKIP_BEDROCK_AUTH CLAUDE_CODE_SKIP_VERTEX_AUTH \
             CLAUDE_CODE_SKIP_FOUNDRY_AUTH CLAUDE_CODE_SKIP_MANTLE_AUTH \
             CLAUDE_CODE_SKIP_ANTHROPIC_AWS_AUTH CLAUDE_CODE_SKIP_ANTHROPIC_GOOGLE_CLOUD_AUTH \
             CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST ANTHROPIC_BEDROCK_BASE_URL \
             ANTHROPIC_BEDROCK_MANTLE_BASE_URL ANTHROPIC_BEDROCK_REGION_PREFIX \
             ANTHROPIC_SMALL_FAST_MODEL_AWS_REGION ANTHROPIC_VERTEX_BASE_URL \
             ANTHROPIC_VERTEX_PROJECT_ID CLOUD_ML_REGION ANTHROPIC_FOUNDRY_BASE_URL \
             ANTHROPIC_FOUNDRY_RESOURCE ANTHROPIC_AWS_BASE_URL ANTHROPIC_AWS_WORKSPACE_ID \
             ANTHROPIC_GOOGLE_CLOUD_BASE_URL ANTHROPIC_GOOGLE_CLOUD_LOCATION \
             ANTHROPIC_GOOGLE_CLOUD_PROJECT ANTHROPIC_GOOGLE_CLOUD_WORKSPACE_ID \
             GOOGLE_APPLICATION_CREDENTIALS GOOGLE_CLOUD_PROJECT GCLOUD_PROJECT \
             GOOGLE_CLOUD_QUOTA_PROJECT GCE_METADATA_HOST AZURE_CLIENT_ID AZURE_TENANT_ID \
             CLAUDE_CODE_API_BASE_URL CLAUDE_CODE_CUSTOM_OAUTH_URL CLAUDE_CODE_OAUTH_CLIENT_ID \
             ANTHROPIC_UNIX_SOCKET CLAUDE_LOCAL_OAUTH_API_BASE CLAUDE_LOCAL_OAUTH_APPS_BASE \
             CLAUDE_LOCAL_OAUTH_CONSOLE_BASE \
             AZURE_USERNAME AZURE_AUTHORITY_HOST AZURE_TOKEN_CREDENTIALS AZURE_CONFIG_DIR \
             AZURE_ADDITIONALLY_ALLOWED_TENANTS AZURE_REGIONAL_AUTHORITY_NAME \
             AZURE_POD_IDENTITY_AUTHORITY_HOST IDENTITY_ENDPOINT MSI_ENDPOINT \
             IMDS_ENDPOINT GCE_METADATA_IP GCE_METADATA_ROOT \
             GOOGLE_API_CERTIFICATE_CONFIG CLOUDSDK_CONFIG CLOUDSDK_ACTIVE_CONFIG_NAME \
             CLOUDSDK_CORE_ACCOUNT CLOUDSDK_CORE_PROJECT AZD_CONFIG_DIR \
             AWS_EC2_METADATA_SERVICE_ENDPOINT_MODE AWS_CREDENTIAL_SCOPE \
             AWS_CREDENTIAL_EXPIRATION METADATA_SERVER_DETECTION \
             GOOGLE_EXTERNAL_ACCOUNT_ALLOW_EXECUTABLES IDENTITY_SERVER_THUMBPRINT \
             _CLAUDE_CODE_ASSUME_FIRST_PARTY_BASE_URL CLAUDE_CODE_MEMORY_API_BASE_URL \
             CLAUDE_CODE_ARTIFACTS_API_BASE_URL CLAUDE_CODE_ARTIFACT_ASSET_BASE_URL \
             CLAUDE_CODE_ARTIFACT_LIVE_BASE_URL CLAUDE_CODE_ARTIFACT_SYNC_BASE_URL \
             CLAUDE_CODE_ARTIFACT_VIEWER_BASE_URL CLAUDE_BRIDGE_BASE_URL \
             CLAUDE_BRIDGE_SESSION_INGRESS_URL CLAUDE_REMOTE_TOOLS_BRIDGE_URL \
             CLAUDE_CODE_GB_BASE_URL CLAUDE_CODE_RUNNER_MODEL_SOCKET USE_LOCAL_OAUTH \
             USE_STAGING_OAUTH LOCAL_BRIDGE",
            "CLAUDE_SECURESTORAGE_CONFIG_DIR ANTHROPIC_CONFIG_DIR XDG_CONFIG_HOME \
             CLAUDE_CODE_FEDERATION_CACHE_DIR CLAUDE_CODE_FORCE_WINDOWS_CREDMAN",
        ),
        (
            "codex",
            "OPENAI_API_KEY CODEX_API_KEY CODEX_ACCESS_TOKEN OPENAI_IDENTITY_TOKEN_FILE \
             CODEX_CONNECTORS_TOKEN CODEX_GUARDIAN_DECISIONS_API_KEY",
            "OPENAI_BASE_URL OPENAI_FEDERATION_RULE_ID OPENAI_ORGANIZATION OPENAI_PROJECT \
             OPENAI_IDENTITY_TOKEN_SOURCE SPIFFE_ENDPOINT_SOCKET OPENAI_SPIFFE_ID OPENAI_SPIFFE_AUDIENCE \
             CODEX_OSS_BASE_URL CODEX_OSS_PORT CODEX_APP_SERVER_LOGIN_ISSUER \
             CODEX_APP_SERVER_LOGIN_CLIENT_ID CODEX_APP_SERVER_CHATGPT_BASE_URL \
             CODEX_REFRESH_TOKEN_URL_OVERRIDE CODEX_REVOKE_TOKEN_URL_OVERRIDE \
             CODEX_AUTHAPI_BASE_URL CODEX_AGENT_IDENTITY_AUTHAPI_BASE_URL \
             CODEX_AGENT_IDENTITY_JWKS_BASE_URL GOOGLE_APPLICATION_CREDENTIALS \
             GOOGLE_CLOUD_PROJECT GOOGLE_CLOUD_LOCATION",
            "CODEX_SQLITE_HOME",
        ),
        (
            "opencode",
            "OPENCODE_API_KEY OPENCODE_AUTH_CONTENT ANTHROPIC_API_KEY OPENAI_API_KEY \
             GEMINI_API_KEY GOOGLE_API_KEY GOOGLE_GENERATIVE_AI_API_KEY AZURE_API_KEY \
             OPENROUTER_API_KEY GROQ_API_KEY MISTRAL_API_KEY XAI_API_KEY DEEPSEEK_API_KEY \
             GITHUB_TOKEN CLOUDFLARE_API_TOKEN \
             ANTHROPIC_AUTH_TOKEN AZURE_OPENAI_API_KEY AZURE_COGNITIVE_SERVICES_API_KEY \
             GOOGLE_VERTEX_API_KEY",
            "OPENCODE_MODELS_URL OPENCODE_MODELS_PATH AZURE_RESOURCE_NAME \
             AZURE_COGNITIVE_SERVICES_RESOURCE_NAME CLOUDFLARE_ACCOUNT_ID CLOUDFLARE_GATEWAY_ID \
             GOOGLE_APPLICATION_CREDENTIALS GOOGLE_CLOUD_PROJECT GCLOUD_PROJECT \
             GOOGLE_CLOUD_LOCATION GOOGLE_VERTEX_PROJECT GOOGLE_VERTEX_LOCATION VERTEX_LOCATION \
             ANTHROPIC_BASE_URL ANTHROPIC_CUSTOM_HEADERS OPENAI_BASE_URL OPENAI_ORG_ID \
             OPENAI_PROJECT_ID OPENAI_CUSTOM_HEADERS GOOGLE_VERTEX_ENDPOINT \
             GOOGLE_CLOUD_QUOTA_PROJECT GCE_METADATA_HOST GCE_METADATA_IP \
             GCE_METADATA_ROOT GOOGLE_API_CERTIFICATE_CONFIG CLOUDSDK_CONFIG",
            "OPENCODE_DB XDG_DATA_HOME XDG_STATE_HOME",
        ),
        (
            "pi",
            "ANTHROPIC_API_KEY ANTHROPIC_OAUTH_TOKEN ANTHROPIC_AUTH_TOKEN \
             ANTHROPIC_IDENTITY_TOKEN ANTHROPIC_IDENTITY_TOKEN_FILE ANT_LING_API_KEY \
             OPENAI_API_KEY DEEPSEEK_API_KEY NVIDIA_API_KEY GEMINI_API_KEY GOOGLE_API_KEY \
             COPILOT_GITHUB_TOKEN MISTRAL_API_KEY GROQ_API_KEY CEREBRAS_API_KEY XAI_API_KEY \
             OPENROUTER_API_KEY AI_GATEWAY_API_KEY ZAI_API_KEY ZAI_CODING_CN_API_KEY \
             OPENCODE_API_KEY RADIUS_API_KEY TYPESAFE_API_KEY HF_TOKEN HF_TOKEN_PATH FIREWORKS_API_KEY \
             TOGETHER_API_KEY BASETEN_API_KEY KIMI_API_KEY META_API_KEY MINIMAX_API_KEY \
             MINIMAX_CN_API_KEY MOONSHOT_API_KEY QWEN_TOKEN_PLAN_API_KEY \
             QWEN_TOKEN_PLAN_CN_API_KEY QWEN_TOKEN_PLAN_TEAM_API_KEY \
             QWEN_TOKEN_PLAN_TEAM_CN_API_KEY QWEN_TOKEN_PLAN_INDIVIDUAL_API_KEY \
             QWEN_TOKEN_PLAN_INDIVIDUAL_CN_API_KEY XIAOMI_API_KEY XIAOMI_TOKEN_PLAN_CN_API_KEY \
             XIAOMI_TOKEN_PLAN_AMS_API_KEY XIAOMI_TOKEN_PLAN_SGP_API_KEY AZURE_OPENAI_API_KEY \
             CLOUDFLARE_API_KEY GOOGLE_CLOUD_API_KEY LLAMA_API_KEY \
             OPENAI_ADMIN_KEY GOOGLE_GENAI_ACCESS_TOKEN GOOGLE_GENAI_API_KEY",
            "ANTHROPIC_PROFILE ANTHROPIC_BASE_URL ANTHROPIC_FEDERATION_RULE_ID \
             ANTHROPIC_ORGANIZATION_ID ANTHROPIC_SERVICE_ACCOUNT_ID ANTHROPIC_WORKSPACE_ID \
             OPENAI_BASE_URL OPENROUTER_BASE_URL LLAMA_BASE_URL AZURE_OPENAI_BASE_URL \
             AZURE_OPENAI_ENDPOINT AZURE_OPENAI_RESOURCE_NAME AZURE_OPENAI_DEPLOYMENT_NAME_MAP \
             AZURE_OPENAI_API_VERSION CLOUDFLARE_ACCOUNT_ID CLOUDFLARE_GATEWAY_ID \
             GOOGLE_GEMINI_BASE_URL GOOGLE_VERTEX_BASE_URL GOOGLE_APPLICATION_CREDENTIALS \
             GOOGLE_CLOUD_PROJECT GCLOUD_PROJECT GOOGLE_CLOUD_LOCATION GOOGLE_CLOUD_QUOTA_PROJECT \
             GCE_METADATA_HOST KIMI_CODE_OAUTH_HOST KIMI_OAUTH_HOST PI_RADIUS_GATEWAY \
             AWS_BEDROCK_SKIP_AUTH \
             ANTHROPIC_CUSTOM_HEADERS OPENAI_ORG_ID OPENAI_PROJECT_ID \
             OPENAI_CUSTOM_HEADERS OPENAI_API_VERSION GOOGLE_GENAI_USE_VERTEXAI \
             GOOGLE_GENAI_USE_ENTERPRISE GOOGLE_GENAI_USER_PROJECT GCE_METADATA_IP \
             GOOGLE_API_CERTIFICATE_CONFIG CLOUDSDK_CONFIG",
            "",
        ),
        ("cursor", "CURSOR_API_KEY", "", "CURSOR_DATA_DIR"),
        (
            "antigravity",
            "GEMINI_API_KEY GOOGLE_API_KEY JETSKI_OAUTH_TOKEN AGY_LLM_GATEWAY_API_KEY AGY_LLM_GATEWAY_CLIENT_CERT \
             AGY_LLM_GATEWAY_CLIENT_KEY",
            "GOOGLE_GEMINI_BASE_URL GOOGLE_GENAI_USE_VERTEXAI GOOGLE_GENAI_USE_ENTERPRISE \
             CLOUD_CODE_URL JETSKI_SERVICE_ENDPOINT_URL AGY_CDE_SEAMLESS_AUTH AGY_CDE_ENTERPRISE_AUTH AGY_ADC_AUTH AGY_ACP_ENABLE_GATEWAY_AUTH AGY_LLM_GATEWAY_URL \
             AGY_LLM_GATEWAY_HEADERS AGY_LLM_GATEWAY_PROXY_URL AGY_LLM_GATEWAY_WIRE_PROTOCOL \
             GOOGLE_APPLICATION_CREDENTIALS GOOGLE_CLOUD_PROJECT GOOGLE_CLOUD_LOCATION \
             GOOGLE_CLOUD_QUOTA_PROJECT",
            "AGY_CLI_FORCE_FILE_TOKEN_STORAGE",
        ),
    ] {
        let p = profile(id);
        let mut expected = [words(keys), words(routing), words(storage)];
        if ["claude", "codex", "opencode", "pi"].contains(&id) {
            expected[0].extend(words(aws_keys));
            expected[1].extend(words(aws_routing));
        }
        // Compared in full, so that no name can be dropped without changing this table.
        let lists = [p.api_key_env(), p.routing_env(), p.login_storage_env()];
        for (expected, list) in expected.into_iter().zip(lists) {
            assert_eq!(sorted(list.to_vec()), sorted(expected), "{id}");
        }

        // One list each, and never the folder that the app itself sets.
        let mut all = lists.concat();
        all.extend(p.config_dir_env());
        let count = all.len();
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), count, "{id} lists a variable twice");
        for name in all {
            let mut chars = name.bytes();
            let first = chars.next().unwrap_or(b'0');
            assert!(first.is_ascii_uppercase() || first == b'_', "{id} {name}");
            assert!(
                chars.all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'),
                "{id} {name}"
            );
        }
    }
}

/// The other inherited variables that can change a model list, compared in full. None is
/// in another list or is the config folder, so a host keys by each one only once.
#[test]
fn model_list_variables_are_complete_and_in_no_other_list() {
    for (id, names) in [
        (
            "opencode",
            "OPENCODE_CONFIG OPENCODE_CONFIG_CONTENT OPENCODE_CLI_CONFIG_CONTENT \
             XDG_CONFIG_HOME OPENCODE_TEST_HOME",
        ),
        (
            "antigravity",
            "AGY_LLM_GATEWAY_MODELS AGY_LLM_GATEWAY_TIER_FLASH AGY_LLM_GATEWAY_TIER_FLASH_LITE \
             AGY_LLM_GATEWAY_TIER_PRO ANTIGRAVITY_APP_DATA_DIR",
        ),
        ("claude", ""),
        ("codex", ""),
        ("pi", ""),
        ("cursor", ""),
    ] {
        let p = profile(id);
        let mut listed = p.model_list_env().to_vec();
        listed.sort_unstable();
        let mut expected = words(names);
        expected.sort_unstable();
        assert_eq!(listed, expected, "{id}");
        let others = [p.api_key_env(), p.routing_env(), p.login_storage_env()].concat();
        for name in p.model_list_env() {
            assert!(!others.contains(name), "{id} {name}");
            assert_ne!(p.config_dir_env(), Some(*name), "{id} {name}");
        }
    }
}

#[test]
fn sign_in_commands_are_fixed_and_only_pi_needs_a_provider() {
    for (id, expected) in [
        ("claude", &["auth", "login"][..]),
        ("codex", &["login"]),
        ("opencode", &["auth", "login"]),
        ("antigravity", &["acp", "--login"]),
        // https://cursor.com/docs/cli/reference/authentication
        ("cursor", &["login"]),
    ] {
        let command = profile(id).sign_in_command().unwrap();
        assert!(!command.needs_provider(), "{id}");
        assert_eq!(command.args(None).unwrap(), expected, "{id}");
        let error = command.args(Some(PRIVATE)).unwrap_err();
        assert!(matches!(error, Error::InvalidInput(_)), "{id}: {error}");
        assert!(!format!("{error} {error:?}").contains(PRIVATE), "{error}");
    }
    let pi = profile("pi").sign_in_command().unwrap();
    assert!(pi.needs_provider());
    assert_eq!(
        pi.args(Some("openai")).unwrap(),
        ["auth", "login", "openai"]
    );
    // Still one argument, whatever a shell would do with it.
    let odd = "my provider; $(x)";
    assert_eq!(pi.args(Some(odd)).unwrap(), ["auth", "login", odd]);

    for provider in [
        None,
        Some(""),
        Some("  "),
        Some("-s3cret"),
        Some("--api-key=s3cret"),
        Some("s3cret\nsecond"),
        Some("s3cret\rsecond"),
        Some("s3cret\0"),
        Some("s3cret\u{85}second"),
        Some("s3cret\u{2028}second"),
    ] {
        let error = pi.args(provider).unwrap_err();
        assert!(matches!(error, Error::InvalidInput(_)), "{provider:?}");
        assert!(!format!("{error} {error:?}").contains(PRIVATE), "{error}");
    }
    // Host profiles can declare both kinds.
    assert_eq!(
        SignInCommand::Fixed(&["in"]).args(None).unwrap(),
        ["in"],
        "a host's own command"
    );
    assert!(SignInCommand::WithProvider(&["in"]).needs_provider());
}

#[test]
fn builtins_list_exactly_the_efforts_that_their_launches_accept() {
    let expected = [
        ("claude", "low medium high xhigh max"),
        (
            "codex",
            "none minimal low medium high xhigh max ultra persistent",
        ),
        ("pi", "off minimal low medium high xhigh max"),
        ("opencode", ""),
        ("cursor", ""),
        ("antigravity", ""),
    ];
    assert_eq!(expected.len(), IDS.len());
    // Every listed name, and some that none of them has.
    let mut names = vec!["", "High", "high ", "turbo"];
    names.extend(expected.iter().flat_map(|(_, listed)| words(listed)));
    for (id, listed) in expected {
        let profile = profile(id);
        assert_eq!(profile.efforts(), words(listed), "{id}");
        for name in &names {
            let choice = ModelChoice::new("model").with_effort(*name);
            let is_listed = profile.efforts().contains(name);
            let terminal = profile.model_args(&choice, &[]).is_ok();
            assert_eq!(terminal, is_listed, "{id} terminal {name:?}");
            let options = RpcLaunchOptions::default().with_model(choice);
            let rpc = RpcLaunch::for_profile(&*profile, &options).is_ok();
            assert_eq!(rpc, is_listed, "{id} RPC {name:?}");
        }
    }
}

#[test]
fn separation_evidence_is_a_pass_or_a_problem_whose_range_can_end() {
    const EVIDENCE: &[SeparationEvidence] = &[
        SeparationEvidence::passed("1.2.3", "macos", "aarch64", "2026-11-29"),
        SeparationEvidence::known_problem("1.3.0", Some("1.3.4")),
        SeparationEvidence::known_problem("2.0.0", None),
    ];
    assert!(matches!(
        EVIDENCE[0],
        SeparationEvidence::Passed {
            cli_version: "1.2.3",
            os: "macos",
            arch: "aarch64",
            date: "2026-11-29",
            ..
        }
    ));
    let ranges: Vec<_> = EVIDENCE[1..]
        .iter()
        .map(|evidence| match evidence {
            SeparationEvidence::KnownProblem {
                first_version,
                last_version,
                ..
            } => (*first_version, *last_version),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(ranges, [("1.3.0", Some("1.3.4")), ("2.0.0", None)]);
}

#[test]
fn builtins_refuse_options_that_change_access_routing_or_managed_settings() {
    // Every option here takes a value, in each way its CLI accepts one.
    for (id, options) in [
        (
            "claude",
            "--model --effort --fallback-model --permission-mode --permission-prompts \
             --permission-prompt-tool --allowedTools --allowed-tools --disallowedTools \
             --disallowed-tools --tools --settings --setting-sources --agent --agents \
             --session-id --resume --mcp-config --input-format --output-format \
             --managed-settings --sdk-url --pool --inherit-permission-mode \
             --project-config-root --channels \
             --dangerously-load-development-channels --initialize-fields --handle-uri \
             --thinking --max-thinking-tokens --advisor \
             --client-data-url \
             --deep-link-cwd-b64",
        ),
        (
            "codex",
            "--model --local-provider --profile --sandbox --ask-for-approval --cd --remote \
             --listen",
        ),
        (
            "opencode",
            "--model --session --server --agent --port --hostname",
        ),
        (
            "pi",
            "--provider --api-key --model --models --thinking --session --session-id \
             --session-dir --fork --agent-dir --tools --exclude-tools --mode",
        ),
        (
            "cursor",
            "--model --api-key --header --sandbox --mode --resume --workspace --output-format",
        ),
        (
            "antigravity",
            "--model --effort --mode --conversation --resume --settings --agent --gemini-dir \
             --gemini_dir --app-data-dir --cloud_code_endpoint",
        ),
    ] {
        for option in words(options) {
            assert_args_refused(id, &[option, PRIVATE], option);
            assert_args_refused(id, &[&format!("{option}={PRIVATE}")], option);
            assert_args_refused(id, &["--verbose", option, PRIVATE], option);
        }
    }
    // Switches.
    for (id, options) in [
        (
            "claude",
            "--dangerously-skip-permissions --allow-dangerously-skip-permissions --restricted \
             --bare --safe-mode --continue -c -r -p --print --fork-session --from-pr \
             --no-session-persistence --strict-mcp-config --cloud --teleport --background -w \
             --init-only --remote-control --rc --allow-other-models --deep-link-origin \
             --ignore-persisted-trust --tmux --await-claim --await-initialize",
        ),
        (
            "codex",
            "--dangerously-bypass-approvals-and-sandbox --remote-control --managed-daemon --mcp-launch-cwd \
             --plugin-mcp-launch-cwd --approve-for-me --not-so-yolo --full-auto --yolo \
             --dangerously-bypass-hook-trust --oss --worktree --startup-sign-out",
        ),
        ("opencode", "--auto --no-auto --continue -c --fork"),
        (
            "pi",
            "--continue -c --resume -r --no-session --no-tools -nt --no-builtin-tools -nbt \
             --no-mcp --no-extensions -ne --approve -a --no-approve -na --print -p --export --list-models",
        ),
        (
            "cursor",
            "--force -f --yolo --plan --continue --approve-mcps --trust --print -p --worktree \
             --list-models",
        ),
        (
            "antigravity",
            "--dangerously-skip-permissions -dangerously-skip-permissions --sandbox -sandbox \
             --continue -c --print -p --remote-agent --login --stdio",
        ),
    ] {
        for option in words(options) {
            assert_args_refused(id, &[option], option);
        }
    }
}

#[test]
fn short_joined_and_hidden_forms_are_refused_by_name() {
    for (id, args, conflict) in [
        ("claude", &["-rs3cret"][..], "-r"),
        ("claude", &["-vc"], "-c"),
        (
            "claude",
            &["--add-dir", "/a", "--model", "s3cret"],
            "--model",
        ),
        // `--` is this option's value, so the options after it still count.
        (
            "claude",
            &["--system-prompt", "--", "--model", "x"],
            "--model",
        ),
        // Only the first letter of a group is known to take the next word. `-d` takes an
        // optional value, so this `n` may be that value and not `-n`.
        (
            "claude",
            &["-dn", "--permission-mode", "s3cret"],
            "--permission-mode",
        ),
        ("claude", &["-dsession", "--model", "s3cret"], "--model"),
        ("codex", &["-hc", "model=s3cret"], "model"),
        // An unlisted option can take `--` as its value, so `--` never ends the checks.
        (
            "claude",
            &["--prefill", "--", "--permission-mode", "s3cret"],
            "--permission-mode",
        ),
        (
            "claude",
            &["--prefill", "--", "--settings=s3cret"],
            "--settings",
        ),
        (
            "cursor",
            &["--plugin-dir", "--", "--sandbox", "s3cret"],
            "--sandbox",
        ),
        (
            "antigravity",
            &["--unknown", "--", "-model=s3cret"],
            "--model",
        ),
        (
            "pi",
            &["--unknown", "--", "--agent-dir", "s3cret"],
            "--agent-dir",
        ),
        ("claude", &["workspace-trust"], "workspace-trust"),
        ("claude", &["remote"], "remote"),
        ("codex", &["-m", "s3cret"], "-m"),
        ("codex", &["-ms3cret"], "-m"),
        ("codex", &["-m=s3cret"], "-m"),
        ("codex", &["-ps3cret"], "-p"),
        ("codex", &["-ss3cret"], "-s"),
        ("codex", &["-a", "s3cret"], "-a"),
        ("codex", &["-C", "s3cret"], "-C"),
        ("opencode", &["-ms3cret"], "-m"),
        ("opencode", &["-s=s3cret"], "-s"),
        ("opencode", &["-hc"], "-c"),
        ("pi", &["-t", "s3cret"], "-t"),
        ("pi", &["-xt", "s3cret"], "-xt"),
        // OpenCode 2.4.2 never takes a word with a dash as a value, so this turns on
        // auto-approve. Cursor's parser hasn't been checked, so it gets the same rule.
        ("opencode", &["--prompt", "--auto"], "--auto"),
        ("opencode", &["--log-level", "-c"], "-c"),
        // OpenCode looks up its short names after one or two dashes.
        ("opencode", &["--c"], "--c"),
        ("opencode", &["--s=s3cret"], "--s"),
        ("opencode", &["--m", "s3cret"], "--m"),
        // Cursor might take the second option as the first one's value.
        (
            "cursor",
            &["--plugin-dir", "--worktree-base", "login"],
            "login",
        ),
        ("cursor", &["--plugin-dir", "login"], "login"),
        ("cursor", &["--plugin-dir", "--model"], "--model"),
        // Claude 2.1.332 looks for these in every argument before `--`, even in the
        // place of another option's value.
        (
            "claude",
            &["--append-system-prompt", "--settings=s3cret"],
            "--settings",
        ),
        ("claude", &["--name", "--bare"], "--bare"),
        (
            "claude",
            &["--name", "--ignore-persisted-trust"],
            "--ignore-persisted-trust",
        ),
        ("claude", &["--append-system-prompt", "--tmux"], "--tmux"),
        ("claude", &["--name", "--handle-uri"], "--handle-uri"),
        ("claude", &["--agent-color"], "--agent-color"),
        (
            "claude",
            &["edit-permission-rules"],
            "edit-permission-rules",
        ),
        ("claude", &["sandbox"], "sandbox"),
        ("codex", &["tcp-tunnel"], "tcp-tunnel"),
        ("claude", &["--", "--name", "--bare"], "--bare"),
        ("claude", &["-n", "-p"], "-p"),
        // Pi reads its folder option before any other, even as another option's value.
        (
            "pi",
            &["--system-prompt", "--agent-dir", "s3cret"],
            "--agent-dir",
        ),
        ("cursor", &["-Hs3cret"], "-H"),
        ("cursor", &["-fp"], "-f"),
        // One or two dashes are the same option, and a switch can be turned off.
        ("antigravity", &["-model=s3cret"], "--model"),
        ("antigravity", &["-r", "s3cret"], "-r"),
        (
            "antigravity",
            &["-dangerously-skip-permissions=false"],
            "--dangerously-skip-permissions",
        ),
        // These start something other than the session the app manages.
        ("claude", &["--verbose", "attach", "s3cret"], "attach"),
        ("claude", &["mcp", "add", "s3cret"], "mcp"),
        ("claude", &["--", "mcp", "s3cret"], "mcp"),
        ("codex", &["resume", "s3cret"], "resume"),
        ("codex", &["fork", "--last"], "fork"),
        ("codex", &["cloud-tasks"], "cloud-tasks"),
        ("codex", &["execpolicy"], "execpolicy"),
        ("claude", &["rc"], "rc"),
        ("opencode", &["run", "s3cret"], "run"),
        ("pi", &["auth", "login", "s3cret"], "auth"),
        ("cursor", &["resume"], "resume"),
        ("antigravity", &["mcp", "add", "s3cret"], "mcp"),
        // OpenCode opens a bare word as its project folder.
        ("opencode", &["/s3cret"], "project folder"),
        // Without its value, an option would take the app's next argument instead.
        ("claude", &["--system-prompt"], "--system-prompt"),
        ("claude", &["-n"], "-n"),
        ("claude", &["--max-turns"], "--max-turns"),
        ("claude", &["--plugin-dir-no-mcp"], "--plugin-dir-no-mcp"),
        ("codex", &["--config"], "--config"),
        ("codex", &["--add-dir"], "--add-dir"),
        ("opencode", &["--prompt"], "--prompt"),
        ("pi", &["--append-system-prompt"], "--append-system-prompt"),
        ("cursor", &["--plugin-dir"], "--plugin-dir"),
        ("antigravity", &["--log-file"], "--log-file"),
    ] {
        assert_args_refused(id, args, conflict);
    }
}

#[test]
fn codex_overrides_of_managed_keys_are_refused_in_every_form() {
    for key in words(
        "model model_provider model_providers.x.base_url model_reasoning_effort \
         model_catalog_json models.new_thread.model plan_mode_reasoning_effort review_model \
         openai_base_url chatgpt_base_url oss_provider profile profiles.x.model \
         approval_policy approvals_reviewer sandbox_mode sandbox_permissions \
         sandbox_workspace_write.network_access default_permissions permissions.x.extends \
         projects windows.sandbox features.network_proxy features.shell_tool rules \
         mcp_servers.x.command mcp_oauth_credentials_store plugins.x.enabled apps.x.enabled \
         agents.x.config_file cli_auth_credentials_store forced_login_method sqlite_home \
         check_for_update_on_startup browser_use.x computer_use.x hooks \
         experimental_realtime_ws_base_url experimental_thread_store_endpoint \
         experimental_use_unified_exec_tool",
    ) {
        let named = match key.split('.').next().unwrap() {
            key if key.starts_with("experimental_") => "experimental_*",
            key => key,
        };
        let set = format!("{key}={PRIVATE}");
        assert_args_refused("codex", &["-c", &set], named);
        assert_args_refused("codex", &[&format!("-c{set}")], named);
        assert_args_refused("codex", &[&format!("-c={set}")], named);
        assert_args_refused("codex", &["--config", &set], named);
        assert_args_refused("codex", &[&format!("--config={set}")], named);
        assert_args_refused("codex", &["-c", &format!(" {key} = '{PRIVATE}'")], named);
    }
    for (args, named) in [
        // A table sets every key below it.
        (&["-c", "features={network_proxy=true}"][..], "features"),
        (&["-c", "windows={sandbox=\"s3cret\"}"], "windows"),
        (&["--enable", "network_proxy"], "features.network_proxy"),
        (&["--disable=shell_tool"], "features.shell_tool"),
        // Only features known to be safe are accepted. The rest include old names for
        // refused ones.
        (&["--enable", "use_legacy_landlock"], "features.*"),
        (&["--disable", "connectors"], "features.*"),
        (
            &["-c", "features.exec_permission_approvals=true"],
            "features.*",
        ),
        (&["-c", "features.s3cret=true"], "features.*"),
        (&["--enable=s3cret"], "features.*"),
        (
            &["-c", "memories.extract_model=s3cret"],
            "memories.extract_model",
        ),
        (&["-c", "memories={extract_model=\"s3cret\"}"], "memories"),
        // Any other key is refused unless it's known to be safe.
        (&["-c", "use_legacy_landlock=true"], "-c"),
        (&["-c", "orchestrator.mcp.s3cret=true"], "-c"),
        (&["-c", "bypass_hook_trust=true"], "-c"),
        (&["--config=s3cret=1"], "--config"),
        (&["-cs3cret"], "-c"),
        // Undocumented keys in these families.
        (&["-c", "model_s3cret=1"], "model"),
        (&["-c", "sandbox_s3cret=1"], "sandbox"),
        (&["-c", "mcp_s3cret=1"], "mcp"),
    ] {
        assert_args_refused("codex", args, named);
    }
}

#[test]
fn builtins_accept_safe_options_and_option_names_used_as_values() {
    for (id, args) in [
        ("claude", &["--add-dir", "/tmp/a b", "--verbose"][..]),
        ("claude", &["--append-system-prompt", "--model"]),
        ("claude", &["--append-system-prompt=--model"]),
        ("claude", &["--system-prompt", "--permission-mode=plan"]),
        ("claude", &["-n", "-c"]),
        ("claude", &["-nc"]),
        ("claude", &["--debug=mcp", "--chrome"]),
        // Reserved only where a host offers its own field for this.
        ("claude", &["--autocompact", "200000"]),
        ("claude", &["--autocompact=auto"]),
        ("codex", &["-c", "tui.theme=model"]),
        ("codex", &["-chide_agent_reasoning=true", "--search"]),
        ("codex", &["--config=history.persistence=none"]),
        ("codex", &["-c", "tui.status_line=[\"model=x\"]"]),
        (
            "codex",
            &["--config", "shell_environment_policy.inherit=all"],
        ),
        ("codex", &["--enable", "goals", "--disable=personality"]),
        ("codex", &["--add-dir", "/tmp", "--no-alt-screen"]),
        ("opencode", &["--standalone", "--print-logs"]),
        ("opencode", &["--log-level", "debug"]),
        ("opencode", &["--prompt", "fix it", "--prompt=--auto"]),
        ("pi", &["--append-system-prompt", "--provider"]),
        ("pi", &["-n", "--model", "--offline"]),
        ("pi", &["--extension", "./review.ts", "-ns"]),
        ("pi", &["--my-extension-flag=--model"]),
        ("cursor", &["--plugin-dir", "/tmp/plugin"]),
        ("antigravity", &["--add-dir", "--model"]),
        (
            "antigravity",
            &["-log-file=/tmp/x", "--disable-slash-commands"],
        ),
    ] {
        if let Err(error) = check_args(id, args) {
            panic!("{id} {args:?}: {error}");
        }
    }
    for id in IDS {
        check_args(id, &[]).unwrap();
        check_args(id, &["--unknown-switch"]).unwrap();
    }
}

#[test]
fn builtins_refuse_variables_that_change_access_or_managed_settings() {
    for (id, names) in [
        (
            "claude",
            "ANTHROPIC_MODEL ANTHROPIC_DEFAULT_MODEL CLAUDE_CODE_EFFORT_LEVEL \
             CLAUDE_CODE_EXTRA_BODY CLAUDE_CODE_RESTRICTED CLAUDE_CODE_SAFE_MODE \
             CLAUDE_CODE_SIMPLE CLAUDE_CODE_EVEN_MORE_DANGEROUSLY_SKIP_PERMISSIONS \
             CLAUDE_CODE_SKIP_PROMPT_HISTORY CLAUDE_CODE_RESUME_INTERRUPTED_TURN \
             CLAUDE_CODE_PROJECT_DIR_NAME CLAUDE_CODE_DISABLE_EXPORTED_VARIABLE_PROMPT \
             CLAUDE_CODE_DISABLE_POWERSHELL_ALIAS_SHADOW_CHECK \
             CLAUDE_CODE_RESTRICT_PERSONAL_CONFIG CLAUDE_CODE_SANDBOXED \
             CLAUDE_CODE_SUBPROCESS_ENV_SCRUB \
             CLAUDE_CODE_BRIDGE_CHILD_HELD_TO_AUTO CLAUDE_CODE_BRIDGE_CHILD_AUTO_DEFAULT \
             CLAUDE_CODE_BRIDGE_CHILD_MACHINE_SETTINGS IS_DEMO CLAUBBIT \
             CLAUDE_CODE_CHILD_SESSION CLAUDE_CODE_IGNORE_PERSISTED_TRUST CLAUDE_BG_WORKSPACE_TRUSTED \
             CLAUDE_CODE_RELAUNCH_BYPASS_SWITCH \
             CLAUDE_CODE_DISABLE_POWERSHELL_CMD_RM_DENY \
             CLAUDE_CODE_DISABLE_POWERSHELL_LIBRARY_LOAD_GUARD \
             CLAUDE_CODE_DISABLE_REDIRECT_DENY_RECHECK MAX_THINKING_TOKENS \
             CLAUDE_CODE_DISABLE_THINKING CLAUDE_CODE_DISABLE_ADAPTIVE_THINKING \
             CLAUDE_CODE_SUBAGENT_MODEL CLAUDE_CODE_SUBAGENT_MODEL_FORCE \
             CLAUDE_CODE_SUBAGENT_EFFORT CLAUDE_CODE_WORKFLOW_SUBAGENT_MODEL \
             CLAUDE_CODE_CLIENT_DATA_URL \
             CLAUDE_CODE_ALLOW_OTHER_MODELS CLAUDE_CODE_RELAUNCH_HOME_TRUST \
             CLAUDE_CODE_RESUME_FROM_SESSION CLAUDE_CODE_REMOTE_SDK_URL CLAUDE_CODE_SCRIPT_CAPS \
             CLAUDE_BG_SESSION_PERMISSION_RULES ANTHROPIC_SMALL_FAST_MODEL \
             CLAUDE_CODE_DISABLE_DANGEROUS_RM_TIMEOUT \
             CLAUDE_CODE_DISABLE_INLINE_SHELL_RM_PROMPT \
             CLAUDE_CODE_DISABLE_MOUNTED_DRIVE_RM_PROMPT \
             CLAUDE_CODE_DISABLE_SUBSTITUTION_RM_PROMPT \
             CLAUDE_CODE_STRICT_INLINE_SHELL_RM_PROMPT ANTHROPIC_DEFAULT_OPUS_MODEL \
             ANTHROPIC_DEFAULT_SONNET_MODEL ANTHROPIC_DEFAULT_HAIKU_MODEL \
             ANTHROPIC_DEFAULT_FABLE_MODEL",
        ),
        (
            "codex",
            "CODEX_EXEC_SERVER_URL CODEX_EXEC_SERVER_URLS \
             CODEX_EXEC_SERVER_NOISE_REGISTRY_URL CODEX_EXEC_SERVER_NOISE_ENVIRONMENT_ID \
             CODEX_EXEC_SERVER_NOISE_CHATGPT_ACCOUNT_ID CODEX_EXEC_SERVER_NOISE_AUTH_TOKEN \
             CODEX_SANDBOX \
             CODEX_SANDBOX_NETWORK_DISABLED CODEX_PERMISSION_PROFILE",
        ),
        (
            "opencode",
            "OPENCODE_PERMISSION OPENCODE_CONFIG OPENCODE_CONFIG_CONTENT \
             OPENCODE_CLI_CONFIG_CONTENT XDG_CONFIG_HOME \
             OPENCODE_SERVER_USERNAME OPENCODE_SERVER_PASSWORD OPENCODE_PASSWORD \
             OPENCODE_ROUTE OPENCODE_TEST_HOME",
        ),
        ("pi", "PI_CODING_AGENT_SESSION_DIR"),
        ("cursor", "XDG_CONFIG_HOME"),
        (
            "antigravity",
            "AGY_CLI_DISABLE_AUTO_UPDATE ANTIGRAVITY_APP_DATA_DIR AGY_LLM_GATEWAY_MODELS \
             AGY_LLM_GATEWAY_TIER_FLASH AGY_LLM_GATEWAY_TIER_FLASH_LITE \
             AGY_LLM_GATEWAY_TIER_PRO",
        ),
    ] {
        let p = profile(id);
        let mut refused = words(names);
        // Moving the home folder moves every default config and login folder.
        refused.extend(["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA"]);
        refused.extend(p.config_dir_env());
        for name in refused {
            let error = p.check_user_env(name).unwrap_err();
            assert!(matches!(error, Error::InvalidInput(_)), "{id} {name}");
            assert!(error.to_string().contains(name), "{id}: {error}");
            // Windows ignores case in variable names.
            let lower = name.to_ascii_lowercase();
            assert_eq!(p.check_user_env(&lower).is_err(), cfg!(windows), "{id}");
        }
    }
}

#[test]
fn builtins_accept_key_routing_storage_and_ordinary_variables() {
    for id in IDS {
        let p = profile(id);
        // Routing is valid here, although the same choice as an argument is refused. Hosts
        // refuse login storage variables themselves, and only for extra accounts.
        let lists = [p.api_key_env(), p.routing_env(), p.login_storage_env()];
        for name in lists.concat() {
            p.check_user_env(name)
                .unwrap_or_else(|error| panic!("{id}: {error}"));
        }
        for name in [
            "PATH",
            "HTTPS_PROXY",
            "MY_TOKEN",
            // Reserved only where a host offers its own field for them.
            "CLAUDE_CODE_AUTO_COMPACT_WINDOW",
            "CURSOR_API_KEY",
            "GEMINI_API_KEY",
        ] {
            p.check_user_env(name)
                .unwrap_or_else(|error| panic!("{id}: {error}"));
        }
    }
}

/// The complete tables. Each error must name exactly this option or subcommand, so one
/// that starts the same way (`--agents` for `--agent`) doesn't count.
#[test]
fn every_refused_option_and_subcommand_is_named_exactly() {
    fn assert_names(id: &str, arg: &str) {
        let error = match check_args(id, &[arg]) {
            Err(error @ Error::InvalidInput(_)) => error.to_string(),
            other => panic!("{id} {arg}: {other:?}"),
        };
        let bare = |name: &str| name.trim_start_matches('-').to_owned();
        let named = error.split([' ', ':']).any(|word| bare(word) == bare(arg));
        assert!(named, "{id} {arg}: {error}");
    }
    for (id, options) in [
        (
            "claude",
            "--permission-mode --permission-prompts --permission-prompt-tool \
             --dangerously-skip-permissions --allow-dangerously-skip-permissions \
             --enable-auto-mode --allowedTools --allowed-tools --disallowedTools \
             --disallowed-tools --tools --restricted --remote-control --rc --settings \
             --managed-settings --setting-sources --bare --safe-mode --agent --agents \
             --sdk-url --model --fallback-model --effort --continue -c --resume -r \
             --resume-session-at --session-id --fork-session --from-pr \
             --no-session-persistence --cloud --remote --environment --teleport --desktop \
             --background --bg --exec --worktree -w --tmux --mcp-config \
             --strict-mcp-config --print -p --input-format --output-format --init-only \
             --inherit-permission-mode --plan-mode-required --trust-workspace \
             --trusted-folder --managed-settings-in-initialize --project-config-root \
             --forward-home-settings --cwd --agent-type --agent-id --agent-name \
             --team-name --pool --project --routine --runner-declares --client-data-url \
             --host-auth-is-org-sign-in --parent-session-id --attach-serve \
             --session-began-as-copy --session-mirror --session-tunnel \
             --messaging-socket-path --rewind-files --resume-drops-turn --reply-on-resume \
             --allow-other-models --deep-link-origin --deep-link-cwd-b64 --deep-link-repo \
             --deep-link-last-fetch --ignore-persisted-trust --thinking \
             --max-thinking-tokens --advisor --handle-uri --await-claim \
             --await-initialize --initialize-fields --channels \
             --dangerously-load-development-channels",
        ),
        (
            "codex",
            "--ask-for-approval -a --sandbox -s --approve-for-me --not-so-yolo \
             --full-auto --yolo --dangerously-bypass-approvals-and-sandbox \
             --dangerously-bypass-hook-trust --model -m --oss --local-provider --profile \
             -p --remote --remote-auth-token-env --cd -C --worktree --listen --stdio \
             --ws-auth --ws-token-file --ws-token-sha256 --ws-shared-secret-file \
             --ws-issuer --ws-audience --ws-max-clock-skew-seconds --code-mode-host \
             --startup-client-info --startup-sign-out --print-startup-config \
             --remote-control --managed-daemon --mcp-launch-cwd --plugin-mcp-launch-cwd",
        ),
        (
            "opencode",
            "--auto --no-auto --yolo --dangerously-skip-permissions --agent --model -m \
             --m --variant --server --continue -c --c --session -s --s --fork --port \
             --hostname --mdns --cors --cwd --login",
        ),
        (
            "pi",
            "--provider --api-key --model --models --thinking --continue -c --resume -r \
             --session --session-id --session-dir --fork --no-session --agent-dir --tools \
             -t --exclude-tools -xt --no-tools -nt --no-builtin-tools -nbt --no-mcp \
             --no-extensions -ne --approve -a --no-approve -na --mode --print -p --export \
             --list-models",
        ),
        (
            "cursor",
            "--force -f --yolo --sandbox --mode --plan --approve-mcps --trust --api-key \
             --header -H --model --resume --continue --workspace --worktree -w --print -p \
             --output-format --list-models",
        ),
        (
            "antigravity",
            "--dangerously-skip-permissions --sandbox --mode --agent --settings \
             --remote-control --model --effort --continue -c --conversation --resume -r \
             --project --new-project --remote-agent --print -p --prompt --input-format \
             --output-format --gemini-dir --gemini_dir --app-data-dir --app_data_dir \
             --cli_dir_name --cloud_code_endpoint --use_stubby_auth --login --worker \
             --ide-mcp-port --ide_mcp_port --stdio",
        ),
    ] {
        for option in words(options) {
            assert_names(id, option);
        }
    }
    for (id, subcommands) in [
        (
            "claude",
            "agents attach auth auto-mode daemon doctor gateway import install kill logs \
             mcp plugin plugins purge remote-control rc remote sync bridge \
             import-conversations workspace-trust design-login edit-hook \
             edit-permission-rules edit-memory-settings edit-skill-overrides \
             edit-sandbox-settings edit-chrome-settings worktree-hook project sandbox \
             apply-project-settings respawn rm self-hosted-runner setup-token stop \
             ultrareview update upgrade",
        ),
        (
            "codex",
            "agents exec e review login logout mcp plugin app-server remote-control app \
             completion update doctor sandbox debug apply a resume queue archive delete \
             migrate-rollouts migrate-nfs-db unarchive fork cloud cloud-tasks execpolicy \
             responses-api-proxy exec-server features help daemon proxy generate-ts \
             generate-json-schema git-credential tcp-tunnel generate-internal-json-schema",
        ),
        (
            "opencode",
            "upgrade update uninstall acp api debug auth mcp plugin models stats mini run \
             session service reload machine pair serve",
        ),
        ("pi", "install remove uninstall update list config auth mcp"),
        (
            "cursor",
            "agent login logout status whoami about models mcp sandbox worker acp update \
             ls resume create-chat generate-rule rule install-shell-integration \
             uninstall-shell-integration help",
        ),
        (
            "antigravity",
            "acp agent agents changelog conversations help install mcp mic-serve models \
             plugin plugins remote-control update",
        ),
    ] {
        for subcommand in words(subcommands) {
            assert_names(id, subcommand);
        }
    }
}

#[test]
fn every_safe_codex_key_and_feature_is_accepted_and_others_are_not() {
    let safe = "analytics background_terminal_max_timeout developer_instructions \
        disable_paste_burst feedback file_opener goals hide_agent_reasoning history \
        log_dir memories.use_memories notify otel personality \
        project_doc_fallback_filenames project_doc_max_bytes service_tier \
        shell_environment_policy show_raw_agent_reasoning skills \
        suppress_unstable_features_warning tool_output_token_limit tui web_search";
    for key in words(safe) {
        check_args("codex", &["-c", &format!("{key}=1")]).unwrap_or_else(|e| panic!("{key}: {e}"));
        // A longer top-level name is a different key.
        let top = key.split('.').next().unwrap();
        assert_args_refused("codex", &["-c", &format!("{top}_s3cret=1")], "-c");
    }
    let features = "enable_request_compression fast_mode goals memories multi_agent personality \
        prevent_idle_sleep shell_snapshot standalone_web_search ultrafast_mode \
        view_image web_search web_search_cached web_search_request";
    for feature in words(features) {
        check_args("codex", &["--enable", feature]).unwrap_or_else(|e| panic!("{feature}: {e}"));
        let set = format!("features.{feature}=false");
        check_args("codex", &["-c", &set]).unwrap_or_else(|e| panic!("{feature}: {e}"));
        let other = format!("{feature}_s3cret");
        assert_args_refused("codex", &["--disable", &other], "features.*");
    }
}
