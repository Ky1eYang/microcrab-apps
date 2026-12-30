//! Server-owned client baseline; Core only owns template engines and assets.
use crate::config::settings::SettingsOverrides;
use microcrab_session::context::system::{ExplicitPromptSlots, PromptConfig, PromptProvenance};

pub(super) const DEFAULT_CLIENT_PROMPT: &str = "\
## Hints\n\
* **rich-markdown-rendering**\n   \
The frontend client environment renders rich GitHub-Flavored Markdown (GFM), inline SVG graphics, code visualizers (```svg, ```mermaid, ```echarts), and KaTeX math ($...$, $$...$$). Format structured replies with appropriate headings, lists, tables, and visual code blocks. When referring to files in Markdown, prefer a known relative path if you are unsure of the absolute path.\n\
* **secret-surrogate-links**\n   \
When referencing a Vault secret surrogate (`mc_vault_<kind>_<8hex>`) in Markdown prose, lists, or tables, format it as `[<label>](secret:mc_vault_<kind>_<8hex>)` (using its `label` from `state.vault_surrogates` when available, or the surrogate token itself) so the client renders an interactive masked secret toggle; inside fenced code blocks, inline code, and tool arguments, always write the bare `mc_vault_<kind>_<8hex>` token verbatim without Markdown link syntax.\n\
* **personal-content-library**\n   \
The client binds the Session's default writable reference store (`references` and `media`) to the user's Personal Content Library, supporting `ref:<id>` Markdown links/images and external shortcuts (`host_path`, `host_glob`, `https`, `directory_url`). If reference storage or entry quota is exceeded, guide the user to clean up unused items in Dashboard -> Personal Content Library.\n\
* **client-plugin-tools**\n   \
When facing tool capability bottlenecks or when specialized integrations are requested by the user, proactively check available frontend plugins to discover relevant client tools that satisfy the user's requirements.";

/// Presence of a selected recovery is authoritative even when its old schema
/// omitted the snapshot: Core restore deliberately chooses its legacy baseline.
pub(super) fn retained(
    record: PromptConfig,
    recover: Option<&microcrab_session::Recover>,
    fork: Option<&PromptConfig>,
) -> PromptConfig {
    fork.cloned()
        .or_else(|| recover.map(|recover| recover.prompt_config.clone().unwrap_or_default()))
        .unwrap_or(record)
        .resolved()
}

pub(super) fn freeze_initial(
    record: &mut crate::storage::domain::SessionRecord,
    settings: &SettingsOverrides,
    prepared: Option<&super::assembly::PreparedAgent>,
) -> Result<microcrab_session::PromptProvenance, microcrab_session::Error> {
    let selected = prepared
        .map(|guest| {
            guest
                .agents()
                .iter()
                .find(|entry| Some(&entry.name) == record.agent.as_ref())
                .ok_or_else(|| {
                    microcrab_session::Error::config("Resolved catalog omits selected Agent")
                })
        })
        .transpose()?;
    let (config, provenance) = resolve_with_agent(settings, selected)?;
    config.render_system(selected)?;
    record.prompt_config = Some(config);
    Ok(provenance)
}

pub(super) fn resolve(settings: &SettingsOverrides) -> PromptConfig {
    let mut config = PromptConfig {
        client_prompt: DEFAULT_CLIENT_PROMPT.into(),
        ..Default::default()
    };
    macro_rules! apply {
        ($($field:ident),*) => {$(if let Some(value) = &settings.$field {
            config.$field = value.clone();
        })*};
    }
    apply!(
        system_template,
        compact_template,
        auto_compact_template,
        rename_template,
        action_review_template,
        client_prompt
    );
    config.resolved()
}

pub(super) fn resolve_with_agent(
    settings: &SettingsOverrides,
    agent: Option<&microcrab_session::AgentInfo>,
) -> Result<(PromptConfig, PromptProvenance), microcrab_session::Error> {
    let mut base = PromptConfig {
        client_prompt: DEFAULT_CLIENT_PROMPT.into(),
        ..Default::default()
    };
    if let Some(value) = &settings.system_template {
        base.system_template = value.clone();
    }
    if let Some(value) = &settings.client_prompt {
        base.client_prompt = value.clone();
    }
    let explicit = ExplicitPromptSlots {
        compact: settings.compact_template.as_deref(),
        auto_compact: settings.auto_compact_template.as_deref(),
        rename: settings.rename_template.as_deref(),
        action_review: settings.action_review_template.as_deref(),
    };
    base.resolve_with_agent(explicit, agent)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_defaults_cover_rich_markdown_and_plugin_discovery() {
        let config = resolve(&SettingsOverrides::default());
        config.validate().unwrap();
        assert!(!DEFAULT_CLIENT_PROMPT.contains("\n\n"));
        for guidance in [
            "## Hints",
            "* **rich-markdown-rendering**",
            "* **secret-surrogate-links**",
            "* **personal-content-library**",
            "* **client-plugin-tools**",
            "GitHub-Flavored Markdown (GFM)",
            "inline SVG graphics",
            "```svg",
            "```mermaid",
            "```echarts",
            "KaTeX math ($...$, $$...$$)",
            "headings, lists, tables, and visual code blocks",
            "When referring to files in Markdown, prefer a known relative path if you are unsure of the absolute path.",
            "[<label>](secret:mc_vault_<kind>_<8hex>)",
            "state.vault_surrogates",
            "Personal Content Library",
            "Dashboard -> Personal Content Library",
            "tool capability bottlenecks",
            "specialized integrations are requested by the user",
            "proactively check available frontend plugins",
            "discover relevant client tools",
        ] {
            assert!(
                config.client_prompt.contains(guidance),
                "missing {guidance}"
            );
        }
        let rendered = config.render_system(None).unwrap();
        assert!(rendered.contains("\n\n# Client Instructions\n## Hints\n"));
        assert!(!rendered.contains("\n\n\n"));
    }

    #[test]
    fn prompt_defaults_do_not_append_to_explicit_client_instructions() {
        for client_prompt in ["", "  {{ literal }}\n", "custom client instructions"] {
            let config = resolve(&SettingsOverrides {
                client_prompt: Some(client_prompt.into()),
                ..Default::default()
            });
            assert_eq!(config.client_prompt, client_prompt);
        }
    }

    fn checkpoint(config: Option<PromptConfig>) -> microcrab_session::Recover {
        let limits = microcrab_session::Limits::default();
        let context = microcrab_session::context::Context::new(
            "exact frozen SYSTEM".into(),
            vec![],
            limits.max_context_bytes,
        )
        .unwrap();
        microcrab_session::Recover {
            prompt_config: config,
            state: microcrab_session::SessionState::new(limits),
            context: context.snapshot().unwrap(),
            continuation: None,
            workspace: None,
            cache_report: None,
            agent: None,
        }
    }
    #[test]
    fn prompt_retained_authority_matches_restore_and_fork_including_legacy_absence() {
        let record = PromptConfig {
            system_template: "RECORD".into(),
            client_prompt: "record client".into(),
            rename_template: "RECORD NAME".into(),
            ..Default::default()
        };
        let original = PromptConfig {
            system_template: "RECOVER".into(),
            client_prompt: "  {{ literal }}\n".into(),
            rename_template: "ORIGINAL NAME".into(),
            ..Default::default()
        };
        let fork = PromptConfig {
            system_template: "FORK".into(),
            client_prompt: String::new(),
            compact_template: "FORK COMPACT".into(),
            ..Default::default()
        };
        assert_eq!(retained(record.clone(), None, None), record);
        let snapshot = checkpoint(Some(original.clone()));
        assert_eq!(retained(record.clone(), Some(&snapshot), None), original);
        assert_eq!(
            retained(PromptConfig::default(), Some(&snapshot), None),
            original
        );
        let legacy = checkpoint(None);
        assert_eq!(
            retained(record.clone(), Some(&legacy), None),
            PromptConfig::default()
        );
        assert_eq!(retained(record.clone(), Some(&snapshot), Some(&fork)), fork);
        assert_eq!(retained(record.clone(), Some(&legacy), Some(&fork)), fork);
        assert_eq!(retained(record, None, Some(&fork)), fork);
    }

    #[test]
    fn resolve_with_agent_applies_precedence_and_tracks_provenance() {
        use microcrab_session::{AgentMode, AgentPromptOverrides, AgentRole, PromptTemplateSource};

        let agent = microcrab_session::AgentInfo {
            name: "memory-agent".into(),
            modes: vec![AgentMode {
                name: "work".into(),
                description: String::new(),
                prompt: String::new(),
                role: AgentRole::MainAgent,
                permissions: vec![],
            }],
            tools: vec![],
            variables: Default::default(),
            prompt_overrides: Some(AgentPromptOverrides {
                compact: Some("AGENT COMPACT {{ user_input }}".into()),
                auto_compact: Some("AGENT AUTO".into()),
                rename: None,
                action_review: Some("AGENT REVIEW {{ tool }}".into()),
            }),
            lifecycle_events: vec![],
            round_hooks: vec![],
            collaboration_events: vec![],
        };
        let settings = SettingsOverrides {
            compact_template: Some("SESSION COMPACT {{ user_input }}".into()),
            auto_compact_template: None,
            rename_template: None,
            action_review_template: Some("".into()),
            ..Default::default()
        };
        let (config, prov) = resolve_with_agent(&settings, Some(&agent)).unwrap();
        assert_eq!(config.compact_template, "SESSION COMPACT {{ user_input }}");
        assert_eq!(config.auto_compact_template, "AGENT AUTO");
        assert_eq!(
            config.rename_template,
            microcrab_session::context::system::DEFAULT_RENAME
        );
        assert_eq!(
            config.action_review_template,
            microcrab_session::context::system::DEFAULT_ACTION_REVIEW
        );
        assert_eq!(prov.compact, PromptTemplateSource::Session);
        assert_eq!(prov.auto_compact, PromptTemplateSource::Agent);
        assert_eq!(prov.rename, PromptTemplateSource::Default);
        assert_eq!(prov.action_review, PromptTemplateSource::Default);
    }
}
