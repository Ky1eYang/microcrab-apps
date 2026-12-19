//! Serializable ordinary Session defaults; deployment handles are never writable.
use microcrab_permission::Permission;
use microcrab_session::{Limits, context::AutoCompactionPolicy};
use microcrab_storage::ModelSelection;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub(crate) const OWNER_LIMIT_FIELDS: &[&str] = &[
    "max_rounds",
    "max_consecutive_agent_wakes",
    "max_output_tokens",
    "interaction_timeout_ms",
    "max_pending_executions",
    "max_retained_executions",
    "lifecycle_timeout_ms",
    "max_processes",
    "max_execution_buffers",
    "max_retained_processes",
    "output_buffer_bytes",
    "sleep_max_ms",
];

const RETIRED_LIMIT_FIELDS: &[&str] = &[
    "max_tool_calls_per_round",
    "max_context_bytes",
    "max_tool_output_bytes",
    "max_tool_image_bytes",
];

pub(super) fn discard_retired_limits(value: &mut serde_json::Value) {
    if let Some(fields) = value.as_object_mut() {
        for key in RETIRED_LIMIT_FIELDS {
            fields.remove(*key);
        }
    }
}

fn deserialize_limit_values<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, u64>, D::Error> {
    let fields = BTreeMap::<String, u64>::deserialize(deserializer)?;
    for key in fields.keys() {
        if !OWNER_LIMIT_FIELDS.contains(&key.as_str()) {
            return Err(serde::de::Error::unknown_field(key, OWNER_LIMIT_FIELDS));
        }
    }
    Ok(fields)
}

pub(super) fn deserialize_limit_ceilings<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Limits, D::Error> {
    let mut fields = deserialize_limit_values(deserializer)?;
    let defaults = encoded_limits(&hard_limits()).map_err(serde::de::Error::custom)?;
    for key in RETIRED_LIMIT_FIELDS {
        if let Some(value) = defaults[*key].as_u64() {
            fields.insert((*key).into(), value);
        }
    }
    if let Some(value) = defaults["max_consecutive_agent_wakes"].as_u64() {
        fields
            .entry("max_consecutive_agent_wakes".into())
            .or_insert(value);
    }
    let ceilings = serde_json::to_value(fields).map_err(serde::de::Error::custom)?;
    serde_json::from_value(ceilings).map_err(serde::de::Error::custom)
}

pub(crate) fn encoded_limits(limits: &Limits) -> serde_json::Result<serde_json::Value> {
    let mut value = serde_json::to_value(limits)?;
    value["max_tool_image_bytes"] = limits.max_tool_image_bytes.into();
    value["max_consecutive_agent_wakes"] = limits.max_consecutive_agent_wakes.into();
    Ok(value)
}

pub(crate) fn projected_limits(limits: &Limits) -> serde_json::Result<serde_json::Value> {
    let mut value = encoded_limits(limits)?;
    value
        .as_object_mut()
        .expect("Limits serializes as an object")
        .retain(|key, _| OWNER_LIMIT_FIELDS.contains(&key.as_str()));
    Ok(value)
}

#[derive(Clone, Default, Serialize)]
pub struct SettingsOverrides {
    pub limits: BTreeMap<String, u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_selection: Option<ModelSelection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub functional_generate: Option<Option<ModelSelection>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delegate_generate: Option<Option<ModelSelection>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub functional_decision: Option<Option<ModelSelection>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permissions: Option<Vec<Permission>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_compaction: Option<AutoCompactionPolicy>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_naming: Option<bool>,
    /// Omitted/null inherit; an empty template selects its embedded baseline.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_template: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compact_template: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_compact_template: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rename_template: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action_review_template: Option<String>,
    /// An explicit empty string disables the inherited client instructions.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_prompt: Option<String>,
}
impl<'de> Deserialize<'de> for SettingsOverrides {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Default, Deserialize)]
        #[serde(default, deny_unknown_fields)]
        struct RawSettingsOverrides {
            #[serde(deserialize_with = "deserialize_limit_values")]
            limits: BTreeMap<String, u64>,
            model_selection: Option<ModelSelection>,
            #[serde(deserialize_with = "nullable_override")]
            functional_generate: Option<Option<ModelSelection>>,
            #[serde(deserialize_with = "nullable_override")]
            delegate_generate: Option<Option<ModelSelection>>,
            #[serde(deserialize_with = "nullable_override")]
            functional_decision: Option<Option<ModelSelection>>,
            agent: Option<String>,
            mode: Option<String>,
            permissions: Option<Vec<Permission>>,
            review: Option<bool>,
            #[serde(deserialize_with = "microcrab_permission::reject_retired_review_model")]
            review_model: (),
            auto_compaction: Option<AutoCompactionPolicy>,
            auto_naming: Option<bool>,
            system_template: Option<String>,
            compact_template: Option<String>,
            auto_compact_template: Option<String>,
            rename_template: Option<String>,
            action_review_template: Option<String>,
            client_prompt: Option<String>,
        }
        let raw = RawSettingsOverrides::deserialize(deserializer)?;
        Ok(Self {
            limits: raw.limits,
            model_selection: raw.model_selection,
            functional_generate: raw.functional_generate,
            delegate_generate: raw.delegate_generate,
            functional_decision: raw.functional_decision,
            agent: raw.agent,
            mode: raw.mode,
            permissions: raw.permissions,
            review: raw.review,
            auto_compaction: raw.auto_compaction,
            auto_naming: raw.auto_naming,
            system_template: raw.system_template,
            compact_template: raw.compact_template,
            auto_compact_template: raw.auto_compact_template,
            rename_template: raw.rename_template,
            action_review_template: raw.action_review_template,
            client_prompt: raw.client_prompt,
        })
    }
}
pub fn default_limits() -> Limits {
    Limits {
        max_tool_output_bytes: 64 * 1024,
        ..Limits::default()
    }
}
/// Default administrator ceilings deliberately keep independent execution/process
/// capacities. Deployments can lower any ceiling in startup configuration.
pub fn hard_limits() -> Limits {
    Limits {
        max_rounds: 4096,
        max_consecutive_agent_wakes: 64,
        max_tool_calls_per_round: 1024,
        max_context_bytes: 1024 * 1024 * 1024,
        max_tool_output_bytes: 16 * 1024 * 1024,
        max_tool_image_bytes: 1024 * 1024,
        max_output_tokens: 1_048_576,
        interaction_timeout_ms: 3_600_000,
        max_pending_executions: 1024,
        max_retained_executions: 4096,
        lifecycle_timeout_ms: 300_000,
        max_processes: 1024,
        max_execution_buffers: 1024,
        max_retained_processes: 4096,
        output_buffer_bytes: 64 * 1024 * 1024,
        sleep_max_ms: 3_600_000,
    }
}
pub fn limits(merged: &BTreeMap<String, u64>, ceilings: &Limits) -> Result<Limits, String> {
    let mut result =
        encoded_limits(&default_limits()).map_err(|_| "cannot encode default limits")?;
    let ceiling = encoded_limits(ceilings).map_err(|_| "cannot encode administrator ceilings")?;
    for (key, value) in merged {
        if !OWNER_LIMIT_FIELDS.contains(&key.as_str()) {
            return Err(format!("unknown Limits field: {key}"));
        }
        let max = ceiling[key]
            .as_u64()
            .ok_or("invalid administrator limit ceiling")?;
        let allows_zero = matches!(
            key.as_str(),
            "max_retained_processes" | "max_consecutive_agent_wakes"
        );
        if (*value == 0 && !allows_zero)
            || *value > max
            || (key == "sleep_max_ms" && *value > 3_600_000)
        {
            return Err(format!(
                "limits.{key} must be positive and at most {}",
                max.min(if key == "sleep_max_ms" {
                    3_600_000
                } else {
                    u64::MAX
                })
            ));
        }
        result[key] = (*value).into();
    }
    // Administrator ceilings also apply when inherited library defaults exceed them.
    for (key, value) in result.as_object_mut().ok_or("limits must be an object")? {
        let max = ceiling[key]
            .as_u64()
            .ok_or("invalid administrator limit ceiling")?;
        let allows_zero = matches!(
            key.as_str(),
            "max_retained_processes" | "max_consecutive_agent_wakes"
        );
        if max == 0 && !allows_zero {
            return Err(format!("administrator ceiling {key} must be positive"));
        }
        if value.as_u64().is_some_and(|value| value > max) {
            *value = max.into();
        }
    }
    let result: Limits = serde_json::from_value(result)
        .map_err(|_| "Limits value exceeds platform capacity".to_owned())?;
    result
        .validate()
        .map_err(|error| error.diagnostic_reason())?;
    Ok(result)
}
pub(crate) fn nullable_override<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(deserializer).map(Some)
}
impl SettingsOverrides {
    pub(crate) fn from_stored(mut value: serde_json::Value) -> serde_json::Result<Self> {
        // Older Server versions persisted this field with ordinary settings.
        if let Some(fields) = value.as_object_mut() {
            fields.remove("agent_wasm_fuel");
            if let Some(limits) = fields.get_mut("limits") {
                discard_retired_limits(limits);
            }
        }
        serde_json::from_value(value)
    }

    pub fn validate(&self, ceilings: &Limits) -> Result<(), String> {
        limits(&self.limits, ceilings)?;
        if self
            .agent
            .as_ref()
            .is_some_and(|s| s.is_empty() || s.len() > 256)
            || self
                .mode
                .as_ref()
                .is_some_and(|s| s.is_empty() || s.len() > 256)
        {
            return Err("agent/mode must contain 1..256 bytes".into());
        }
        if self.permissions.as_ref().is_some_and(|p| p.len() > 256) {
            return Err("permissions exceed 256 rules".into());
        }
        microcrab_permission::validate(&microcrab_permission::PermissionConfig {
            overrides: self.permissions.clone().unwrap_or_default(),
            review: self.review.unwrap_or(true),
            ..Default::default()
        })
        .map_err(|e| format!("permission defaults: {e}"))?;
        if let Some(policy) = &self.auto_compaction {
            policy.validate().map_err(|e| e.to_string())?;
        }
        let mut prompts = microcrab_session::context::system::PromptConfig::default();
        macro_rules! prompt_override {
            ($($field:ident),*) => {$(
                if let Some(value) = &self.$field {
                    prompts.$field = value.clone();
                }
            )*};
        }
        prompt_override!(
            system_template,
            compact_template,
            auto_compact_template,
            rename_template,
            action_review_template,
            client_prompt
        );
        prompts.validate().map_err(|error| error.to_string())?;
        Ok(())
    }
    pub fn overlay(&mut self, other: &Self) {
        self.limits.extend(other.limits.clone());
        macro_rules! apply{($($field:ident),*)=>{$(if other.$field.is_some(){self.$field=other.$field.clone();})*};}
        apply!(
            model_selection,
            functional_generate,
            delegate_generate,
            functional_decision,
            agent,
            mode,
            permissions,
            review,
            auto_compaction,
            auto_naming,
            system_template,
            compact_template,
            auto_compact_template,
            rename_template,
            action_review_template,
            client_prompt
        );
    }
}

#[cfg(test)]
mod prompt_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn owner_limit_schema_retains_internal_defaults_and_strips_only_known_legacy_fields() {
        let ceilings = hard_limits();
        let public = projected_limits(&ceilings).unwrap();
        let mut legacy = json!({"limits":{"max_rounds":12,"output_buffer_bytes":8192}});
        for key in RETIRED_LIMIT_FIELDS {
            legacy["limits"][*key] = json!(1);
            assert!(public.get(*key).is_none());
            let override_map = BTreeMap::from([((*key).into(), 1)]);
            assert!(limits(&override_map, &ceilings).is_err());
            let fresh = json!({"limits":override_map});
            assert!(serde_json::from_value::<SettingsOverrides>(fresh).is_err());
        }
        let stored = SettingsOverrides::from_stored(legacy.clone()).unwrap();
        let effective = limits(&stored.limits, &ceilings).unwrap();
        assert_eq!(effective.max_rounds, 12);
        assert_eq!(effective.output_buffer_bytes, 8192);
        assert_eq!(
            effective.max_tool_calls_per_round,
            default_limits().max_tool_calls_per_round
        );
        assert_eq!(
            effective.max_context_bytes,
            default_limits().max_context_bytes
        );
        assert_eq!(
            effective.max_tool_output_bytes,
            default_limits().max_tool_output_bytes
        );
        assert_eq!(
            effective.max_tool_image_bytes,
            default_limits().max_tool_image_bytes
        );
        assert_eq!(
            public["output_buffer_bytes"],
            json!(ceilings.output_buffer_bytes)
        );
        legacy["limits"]["max_tool_image_byte"] = json!(1);
        assert!(SettingsOverrides::from_stored(legacy).is_err());
    }
    #[test]
    fn omitted_and_null_prompts_inherit_but_empty_overrides_are_retained() {
        let mut settings: SettingsOverrides = serde_json::from_value(json!({
            "system_template": "authored system\n",
            "client_prompt": "inherited instructions"
        }))
        .unwrap();
        settings.overlay(
            &serde_json::from_value(json!({
                "system_template": null,
                "client_prompt": null
            }))
            .unwrap(),
        );
        assert_eq!(
            settings.system_template.as_deref(),
            Some("authored system\n")
        );
        assert_eq!(
            settings.client_prompt.as_deref(),
            Some("inherited instructions")
        );
        settings.overlay(
            &serde_json::from_value(json!({
                "system_template": "",
                "client_prompt": ""
            }))
            .unwrap(),
        );
        assert_eq!(settings.system_template.as_deref(), Some(""));
        assert_eq!(settings.client_prompt.as_deref(), Some(""));
        settings.validate(&hard_limits()).unwrap();
        assert_eq!(serde_json::to_value(settings).unwrap()["client_prompt"], "");
    }

    #[test]
    fn helper_overrides_preserve_authored_bytes_and_literal_binding_contracts() {
        let mut settings = SettingsOverrides::default();
        settings.overlay(&serde_json::from_value(json!({
            "compact_template": "Compact\r\n{{ user_input }}\r\n",
            "auto_compact_template": "Automatic\n",
            "rename_template": "Name {{ user_input }}\n",
            "action_review_template": "Review {{ tool_name }} {{ tool_args }} {{ user_input }}\n"
        })).unwrap());
        assert_eq!(
            settings.compact_template.as_deref(),
            Some("Compact\r\n{{ user_input }}\r\n")
        );
        assert_eq!(
            settings.auto_compact_template.as_deref(),
            Some("Automatic\n")
        );
        assert_eq!(
            settings.rename_template.as_deref(),
            Some("Name {{ user_input }}\n")
        );
        assert!(settings.action_review_template.is_some());
        settings.validate(&hard_limits()).unwrap();
        settings.rename_template = Some("{{ user_input | safe }}".into());
        assert!(settings.validate(&hard_limits()).is_err());
    }

    #[test]
    fn prompt_validation_rejects_system_syntax_before_configuration_save() {
        let settings: SettingsOverrides = serde_json::from_value(json!({
            "system_template": "{% if agent is defined %}unclosed"
        }))
        .unwrap();
        assert!(settings.validate(&hard_limits()).is_err());
    }
}
