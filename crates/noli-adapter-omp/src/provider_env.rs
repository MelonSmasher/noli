//! Model credential sources from PIAI/pi-catalog 18.8.2 env-api-key + registry.
//! Search and non-model service keys remain usable by native tools.
pub const CREDENTIALS: &[&str] = &[
    "ABLITERATION_API_KEY",
    "ABLIT_KEY",
    "AIAND_API_KEY",
    "AIMLAPI_API_KEY",
    "AI_GATEWAY_API_KEY",
    "ALIBABA_CODING_PLAN_API_KEY",
    "ALIBABA_TOKEN_PLAN_API_KEY",
    "ANTHROPIC_API_KEY",
    "AWS_BEARER_TOKEN_BEDROCK",
    "AZURE_OPENAI_API_KEY",
    "BAILIAN_TOKEN_PLAN_API_KEY",
    "BASETEN_API_KEY",
    "CEREBRAS_API_KEY",
    "CHARM_HYPER_API_KEY",
    "CLINE_API_KEY",
    "CLOUDFLARE_AI_GATEWAY_API_KEY",
    "COMMANDCODE_API_KEY",
    "COMMAND_CODE_API_KEY",
    "COPILOT_GITHUB_TOKEN",
    "COREWEAVE_API_KEY",
    "CURSOR_ACCESS_TOKEN",
    "DEEPINFRA_API_KEY",
    "DEEPSEEK_API_KEY",
    "DEVIN_API_KEY",
    "FIREPASS_API_KEY",
    "FIREWORKS_API_KEY",
    "FUGU_API_KEY",
    "GEMINI_API_KEY",
    "GITLAB_TOKEN",
    "GMI_API_KEY",
    "GROQ_API_KEY",
    "HELMCODE_API_KEY",
    "HF_TOKEN",
    "HUGGINGFACE_HUB_TOKEN",
    "HYPER_API_KEY",
    "KILO_API_KEY",
    "KIMI_API_KEY",
    "LITELLM_API_KEY",
    "LM_STUDIO_API_KEY",
    "META_API_KEY",
    "MINIMAX_API_KEY",
    "MINIMAX_CODE_API_KEY",
    "MINIMAX_CODE_CN_API_KEY",
    "MISTRAL_API_KEY",
    "MODEL_API_KEY",
    "MOONSHOT_API_KEY",
    "NANO_GPT_API_KEY",
    "NOVITA_API_KEY",
    "NVIDIA_API_KEY",
    "OLLAMA_API_KEY",
    "OLLAMA_CLOUD_API_KEY",
    "OPENAI_API_KEY",
    "OPENAI_CODEX_OAUTH_TOKEN",
    "OPENCODE_API_KEY",
    "OPENROUTER_API_KEY",
    "QIANFAN_API_KEY",
    "QWEN_OAUTH_TOKEN",
    "QWEN_PORTAL_API_KEY",
    "SAKANA_API_KEY",
    "SILICONFLOW_API_KEY",
    "SILICONFLOW_CN_API_KEY",
    "SINGULARITYAPI_DEV_API_KEY",
    "SINGULARITYAPI_TECH_API_KEY",
    "SNOWFLAKE_PAT",
    "STEPFUN_API_KEY",
    "SYNTHETIC_API_KEY",
    "TOGETHER_API_KEY",
    "TYPESAFE_API_KEY",
    "UMANS_AI_CODING_PLAN_API_KEY",
    "VENICE_API_KEY",
    "VLLM_API_KEY",
    "WAFER_SERVERLESS_API_KEY",
    "WANDB_API_KEY",
    "XAI_API_KEY",
    "XAI_OAUTH_TOKEN",
    "XIAOMI_API_KEY",
    "XIAOMI_TOKEN_PLAN_AMS_API_KEY",
    "XIAOMI_TOKEN_PLAN_CN_API_KEY",
    "XIAOMI_TOKEN_PLAN_SGP_API_KEY",
    "YOLO_AUTO_API_KEY",
    "ZAI_API_KEY",
    "ZENMUX_API_KEY",
    "ZHIPU_API_KEY",
    "ANTHROPIC_FOUNDRY_API_KEY",
    "ANTHROPIC_OAUTH_TOKEN",
    "GOOGLE_CLOUD_API_KEY",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "AWS_PROFILE",
    "AWS_DEFAULT_PROFILE",
    "AWS_SHARED_CREDENTIALS_FILE",
    "AWS_CONFIG_FILE",
    "AWS_WEB_IDENTITY_TOKEN_FILE",
    "AWS_ROLE_ARN",
    "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
    "AWS_CONTAINER_CREDENTIALS_FULL_URI",
    "AWS_CONTAINER_AUTHORIZATION_TOKEN",
    "AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE",
    "PI_SMOL_MODEL",
    "PI_SLOW_MODEL",
    "PI_PLAN_MODEL",
];

/// A public, deliberately invalid credential; never a usable upstream key.
pub(crate) const INERT_CREDENTIAL: &str = "noli-gateway-managed";

/// Credential selectors and paths are removed, not replaced with fake paths.
pub(crate) fn secret(key: &str) -> bool {
    (CREDENTIALS.contains(&key)
        && !matches!(
            key,
            "GOOGLE_APPLICATION_CREDENTIALS"
                | "AWS_PROFILE"
                | "AWS_DEFAULT_PROFILE"
                | "AWS_SHARED_CREDENTIALS_FILE"
                | "AWS_CONFIG_FILE"
                | "AWS_WEB_IDENTITY_TOKEN_FILE"
                | "AWS_ROLE_ARN"
                | "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI"
                | "AWS_CONTAINER_CREDENTIALS_FULL_URI"
                | "AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE"
                | "PI_SMOL_MODEL"
                | "PI_SLOW_MODEL"
                | "PI_PLAN_MODEL"
        ))
        || (key.starts_with("OMP_AUTH_BROKER_") || key.starts_with("PI_AUTH_BROKER_"))
            && (key.ends_with("_TOKEN") || key.ends_with("_KEY") || key.ends_with("_SECRET"))
}

pub(crate) fn removed(key: &str) -> bool {
    CREDENTIALS.contains(&key)
        || key.starts_with("OMP_AUTH_BROKER_")
        || key.starts_with("PI_AUTH_BROKER_")
}

/// Conservatively classify every env-name string leaf in model-provider config.
/// OMP resolves apiKey and headers (including model overrides) at request time.
/// Walking the complete provider subtree also covers future credential fields
/// without maintaining a second SDK field inventory. Never evaluates commands.
pub fn model_provider_env_references(
    config: &serde_json::Value,
) -> Result<std::collections::BTreeMap<String, std::collections::BTreeSet<String>>, &'static str> {
    fn visit(value: &serde_json::Value, names: &mut std::collections::BTreeSet<String>) {
        match value {
            serde_json::Value::String(value) => {
                let mut bytes = value.bytes();
                if bytes
                    .next()
                    .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
                    && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
                {
                    names.insert(value.clone());
                    // pi-utils mirrors OMP_* dotenv values to PI_* before merging.
                    // Classify both spellings even when only one is referenced.
                    if let Some(suffix) = value.strip_prefix("OMP_") {
                        names.insert(format!("PI_{suffix}"));
                    } else if let Some(suffix) = value.strip_prefix("PI_") {
                        names.insert(format!("OMP_{suffix}"));
                    }
                }
            }
            serde_json::Value::Array(values) => values.iter().for_each(|v| visit(v, names)),
            serde_json::Value::Object(values) => values.values().for_each(|v| visit(v, names)),
            _ => {}
        }
    }
    let invalid = "Model provider configuration must be an object";
    let root = config.as_object().ok_or(invalid)?;
    let mut result = std::collections::BTreeMap::new();
    if let Some(providers) = root.get("providers") {
        for (provider, config) in providers.as_object().ok_or(invalid)? {
            if !config.is_object() {
                return Err(invalid);
            }
            let mut names = std::collections::BTreeSet::new();
            visit(config, &mut names);
            result.insert(provider.clone(), names);
        }
    }
    Ok(result)
}

/// Read the first native models config without evaluating env or commands.
/// Missing files mean no custom config; malformed/unreadable files fail closed.
pub fn read_model_provider_config(agent: &std::path::Path) -> std::io::Result<serde_json::Value> {
    for name in ["models.yml", "models.yaml", "models.json"] {
        let file = match noli_platform::fs::open(agent.join(name)) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if file.metadata()?.len() > 1_048_576 {
            return Err(std::io::Error::other(
                "Model provider configuration exceeds 1 MiB",
            ));
        }
        let invalid = || std::io::Error::other("Model provider configuration could not be parsed");
        let value = if name == "models.json" {
            let mut text = String::new();
            std::io::Read::read_to_string(&mut std::io::Read::take(file, 1_048_577), &mut text)?;
            if text.len() > 1_048_576 {
                return Err(invalid());
            }
            jsonc_parser::parse_to_serde_value(
                &text,
                &jsonc_parser::ParseOptions {
                    allow_comments: true,
                    allow_trailing_commas: true,
                    allow_loose_object_property_names: false,
                    allow_missing_commas: false,
                    allow_single_quoted_strings: false,
                    allow_hexadecimal_numbers: false,
                    allow_unary_plus_numbers: false,
                    allow_bare_decimal_point_numbers: false,
                    allow_non_finite_numbers: false,
                    allow_extended_string_escapes: false,
                },
            )
            .map_err(|_| invalid())?
        } else {
            serde_yaml_ng::from_reader(file).map_err(|_| invalid())?
        };
        model_provider_env_references(&value).map_err(std::io::Error::other)?;
        return Ok(value);
    }
    Ok(serde_json::json!({}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_env_walk_covers_nested_request_fields_without_reading_values() {
        let config = serde_json::json!({"providers":{"custom":{
            "apiKey":"CUSTOM_API", "authHeader":true,
            "headers":{"Authorization":"PROVIDER_AUTH"},
            "models":[{"id":"model-one","headers":{"X-Key":"MODEL_AUTH"}}],
            "modelOverrides":{"model-two":{"headers":{"X-Key":"OVERRIDE_AUTH"}}},
            "future":{"credential":"FUTURE_AUTH"},
            "literal":"Bearer not-an-env", "command":"!printenv NEVER_EXECUTED"
        }}});
        let names = model_provider_env_references(&config).unwrap();
        assert_eq!(
            names["custom"],
            [
                "CUSTOM_API",
                "PROVIDER_AUTH",
                "MODEL_AUTH",
                "OVERRIDE_AUTH",
                "FUTURE_AUTH"
            ]
            .into_iter()
            .map(str::to_owned)
            .collect()
        );
        assert!(model_provider_env_references(&serde_json::json!({"providers":[]})).is_err());
    }

    #[test]
    fn model_env_walk_includes_dotenv_aliases_in_both_directions() {
        let config = serde_json::json!({"providers":{"custom":{
            "apiKey":"OMP_CUSTOM_KEY", "headers":{"X-Auth":"PI_HEADER_KEY"}
        }}});
        assert_eq!(
            model_provider_env_references(&config).unwrap()["custom"],
            [
                "OMP_CUSTOM_KEY",
                "PI_CUSTOM_KEY",
                "OMP_HEADER_KEY",
                "PI_HEADER_KEY"
            ]
            .into_iter()
            .map(str::to_owned)
            .collect()
        );
    }

    #[test]
    fn model_config_reads_aliases_and_refuses_invalid_primary() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            read_model_provider_config(dir.path()).unwrap(),
            serde_json::json!({})
        );
        std::fs::write(
            dir.path().join("models.yaml"),
            "providers: {custom: {headers: {Authorization: HEADER_KEY}}}",
        )
        .unwrap();
        assert!(
            model_provider_env_references(&read_model_provider_config(dir.path()).unwrap())
                .unwrap()["custom"]
                .contains("HEADER_KEY")
        );
        std::fs::write(dir.path().join("models.yml"), "providers: [").unwrap();
        assert!(read_model_provider_config(dir.path()).is_err());
    }

    #[test]
    fn model_json_accepts_native_comments_and_trailing_commas_only() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("models.json");
        std::fs::write(&file, "{ // native JSONC\n\"providers\": {\"custom\": {\"headers\": {\"Authorization\": \"HEADER_KEY\",},},},}").unwrap();
        assert!(
            model_provider_env_references(&read_model_provider_config(dir.path()).unwrap())
                .unwrap()["custom"]
                .contains("HEADER_KEY")
        );
        for invalid in [
            "{unquoted: true}",
            "{\"providers\":{} \"extra\":{}}",
            "{\"providers\": [}",
        ] {
            std::fs::write(&file, invalid).unwrap();
            assert!(read_model_provider_config(dir.path()).is_err());
        }
    }
}
