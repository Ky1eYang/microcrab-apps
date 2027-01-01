use super::*;

fn example() -> serde_json::Value {
    serde_json::from_str(include_str!("../../config.example.json")).unwrap()
}
fn write_config(startup: &Path, relative: &str, value: &serde_json::Value) -> PathBuf {
    let path = startup.join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, serde_json::to_vec(value).unwrap()).unwrap();
    path
}
fn assert_safe_error(error: Box<dyn std::error::Error>, code: &str, cause: &str) {
    let error = error.downcast_ref::<ConfigError>().unwrap();
    assert_eq!(error.stage, "configuration");
    assert_eq!(error.code, code);
    assert!(error.cause.contains(cause), "{error:?}");
    assert!(!error.cause.is_empty());
    assert!(error.cause.len() <= 2048);
    assert_eq!(
        error.to_string(),
        format!("configuration: {code}: {}", error.cause)
    );
    for sentinel in [
        "synthetic-private",
        "synthetic-private-token",
        "synthetic-private-value",
    ] {
        assert!(!format!("{error:?}").contains(sentinel));
    }
}

#[test]
fn direct_provider_protocol_and_auth_are_effective_not_display_metadata() {
    let mut value = example();
    value["provider"]["protocol"] = "anthropic".into();
    value["provider"]["auth"] = "bearer".into();
    let model = value["provider"]["model"].as_str().unwrap().to_owned();
    value["available_models"] = serde_json::json!([
        {"id":model,"name":"Display metadata","provider_id":"configured","protocol":"google"}
    ]);
    let config: Config = serde_json::from_value(value).unwrap();
    let selected = config
        .resolve_selection("configured", &model, None)
        .unwrap();
    assert_eq!(selected.provider.protocol, Protocol::Anthropic);
    assert_eq!(selected.provider.auth, AuthMode::Bearer);
    assert_eq!(
        selected
            .provider
            .try_client_transport_config()
            .unwrap()
            .auth,
        AuthMode::Bearer
    );
    assert_eq!(config.model_choices()[0].protocol, Protocol::Anthropic);
    assert_eq!(
        serde_json::to_value(&config.model_choices()[0]).unwrap()["protocol"],
        "anthropic"
    );
    let config: Config = serde_json::from_value(example()).unwrap();
    assert_eq!(config.provider.as_ref().unwrap().auth, AuthMode::Native);
    let mut invalid = example();
    invalid["provider"]["auth"] = "arbitrary-header-policy".into();
    assert!(serde_json::from_value::<Config>(invalid).is_err());
}

#[test]
fn single_provider_request_budget_maps_to_transport() {
    use serde_json::json;
    for (setting, expected) in [
        (None, None),
        (Some(json!(null)), None),
        (Some(json!(u64::MAX)), Some(u64::MAX)),
    ] {
        let mut value = example();
        let provider = value["provider"].as_object_mut().unwrap();
        provider.remove("max_request_bytes");
        if let Some(setting) = setting {
            provider.insert("max_request_bytes".into(), setting);
        }
        let config: Config = serde_json::from_value(value).unwrap();
        let transport = config
            .provider
            .as_ref()
            .unwrap()
            .try_client_transport_config()
            .unwrap();
        assert_eq!(transport.max_request_bytes, expected);
        transport.validate().unwrap();
    }

    let mut value = example();
    value["provider"]["max_request_bytes"] = json!(0);
    let config: Config = serde_json::from_value(value).unwrap();
    assert!(
        config
            .provider
            .as_ref()
            .unwrap()
            .try_client_transport_config()
            .unwrap()
            .validate()
            .is_err()
    );
}

#[test]
fn startup_ignores_only_named_retired_provider_and_relay_keys() {
    use serde_json::json;
    for catalog in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let mut value = example();
        value["provider"]["endpoint"] = json!("http://127.0.0.1:1/v1/chat/completions");
        value["provider"]["timeout_ms"] = json!(100);
        value["provider"]["max_response_bytes"] = json!(4096);
        let request_budget = catalog.then_some(37);
        let fields = value["provider"].as_object_mut().unwrap();
        if let Some(budget) = request_budget {
            fields.insert("max_request_bytes".into(), json!(budget));
        } else {
            fields.remove("max_request_bytes");
        }
        value["relay"] = json!({
            "enabled": true,
            "max_request_bytes": 262144,
            "deadline_ms": 120000,
            "max_concurrent_per_owner": 4,
        });
        if catalog {
            let entry = value.as_object_mut().unwrap().remove("provider").unwrap();
            value["providers"] = json!({"fixture":entry});
        }
        let path = write_config(root.path(), "server.jsonc", &value);
        let original = std::fs::read(&path).unwrap();
        let config = Config::read_at(&path, root.path()).unwrap();
        assert_eq!(
            config
                .provider
                .as_ref()
                .unwrap()
                .try_client_transport_config()
                .unwrap()
                .max_request_bytes,
            request_budget
        );
        assert!(config.relay.enabled);
        assert_eq!(config.relay.max_concurrent_per_owner, 4);
        assert_eq!(std::fs::read(&path).unwrap(), original);

        let provider = if catalog {
            &mut value["providers"]["fixture"]
        } else {
            &mut value["provider"]
        };
        provider["max_response_byte"] = json!("synthetic-private-value");
        write_config(root.path(), "server.jsonc", &value);
        let (stage, code, known_fields) = if catalog {
            ("provider_catalog", "invalid_format", 11)
        } else {
            ("configuration", "invalid_fields", 9)
        };
        assert_redacted_unknown_field(
            Config::read_at(&path, root.path()).err().unwrap(),
            stage,
            code,
            known_fields,
            "max_response_byte",
        );
    }

    let root = tempfile::tempdir().unwrap();
    let mut value = example();
    value["relay"] = json!({"deadline_ms": 120000, "deadline_millis": "synthetic-private-value"});
    let path = write_config(root.path(), "server.jsonc", &value);
    assert_redacted_unknown_field(
        Config::read_at(&path, root.path()).err().unwrap(),
        "configuration",
        "invalid_fields",
        7,
        "deadline_millis",
    );
}

#[test]
fn startup_discards_only_retired_owner_limits_in_the_parsed_copy() {
    use serde_json::json;
    let root = tempfile::tempdir().unwrap();
    let mut value = example();
    let mut ceilings = settings::projected_limits(&settings::hard_limits()).unwrap();
    ceilings["output_buffer_bytes"] = json!(16384);
    value["limit_ceilings"] = ceilings;
    value["session_defaults"] = json!({"limits":{"max_rounds":12,"output_buffer_bytes":8192}});
    for key in [
        "max_tool_calls_per_round",
        "max_context_bytes",
        "max_tool_output_bytes",
        "max_tool_image_bytes",
    ] {
        value["limit_ceilings"][key] = json!(1);
        value["session_defaults"]["limits"][key] = json!(1);
    }
    let path = write_config(root.path(), "server.jsonc", &value);
    let original = std::fs::read(&path).unwrap();
    let config = Config::read_at(&path, root.path()).unwrap();
    assert_eq!(config.limit_ceilings.output_buffer_bytes, 16384);
    assert_eq!(
        config.limit_ceilings.max_context_bytes,
        settings::hard_limits().max_context_bytes
    );
    assert_eq!(config.session_defaults.limits.len(), 2);
    assert_eq!(config.session_defaults.limits["max_rounds"], 12);
    assert_eq!(config.session_defaults.limits["output_buffer_bytes"], 8192);
    assert_eq!(std::fs::read(&path).unwrap(), original);

    for ceiling in [false, true] {
        let mut invalid = value.clone();
        let limits = if ceiling {
            &mut invalid["limit_ceilings"]
        } else {
            &mut invalid["session_defaults"]["limits"]
        };
        limits["max_tool_image_byte"] = json!(1);
        write_config(root.path(), "server.jsonc", &invalid);
        assert_redacted_unknown_field(
            Config::read_at(&path, root.path()).err().unwrap(),
            "configuration",
            "invalid_fields",
            settings::OWNER_LIMIT_FIELDS.len(),
            "max_tool_image_byte",
        );
    }
}

fn assert_redacted_unknown_field(
    error: Box<dyn std::error::Error>,
    stage: &str,
    code: &str,
    known_fields: usize,
    unknown_field: &str,
) {
    let error = error.downcast_ref::<ConfigError>().unwrap();
    let expected_fields = vec!["[redacted]"; known_fields].join(", ");
    let cause =
        format!("unknown field [redacted], expected one of {expected_fields} (line 0, column 0)");
    assert_eq!(error.stage, stage);
    assert_eq!(error.code, code);
    assert_eq!(error.cause, cause);
    let display = error.to_string();
    assert_eq!(display, format!("{stage}: {code}: {cause}"));
    for diagnostic in [display, format!("{error:?}")] {
        assert!(!diagnostic.contains(unknown_field));
        assert!(!diagnostic.contains("synthetic-private-value"));
    }
}

#[test]
fn frame_bytes_defaults_and_rejects_an_unusable_cap() {
    let mut value = example();
    value.as_object_mut().unwrap().remove("max_frame_bytes");
    let config: Config = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(config.max_frame_bytes, 1024 * 1024);
    value["max_frame_bytes"] = serde_json::json!(MIN_FRAME_BYTES);
    let config: Config = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(config.max_frame_bytes, MIN_FRAME_BYTES);
    config.validate_frame_bytes().unwrap();
    value["max_frame_bytes"] = serde_json::json!(MIN_FRAME_BYTES - 1);
    let mut config: Config = serde_json::from_value(value).unwrap();
    let root = tempfile::tempdir().unwrap();
    let error = config.resolve(root.path()).unwrap_err();
    assert_safe_error(error, "invalid_max_frame_bytes", "at least 1024");
    assert!(!root.path().join(".microcrab").exists());
}

#[test]
fn private_layout_and_host_anchor_follow_startup() {
    let startup = tempfile::tempdir().unwrap();
    let mut missing_agent_path = example();
    missing_agent_path["agent"]
        .as_object_mut()
        .unwrap()
        .remove("path");
    assert!(
        serde_json::from_value::<Config>(missing_agent_path).is_err(),
        "agent.path must be explicitly configured without a hardcoded agent default"
    );
    let mut value = example();
    value.as_object_mut().unwrap().remove("data_dir");
    value["agent"]["path"] = ".microcrab/agents/registered.wasm".into();
    let mut config: Config = serde_json::from_value(value).unwrap();
    config.resolve(startup.path()).unwrap();
    assert_eq!(config.startup_dir, startup.path().canonicalize().unwrap());
    assert_eq!(
        config.data_dir,
        startup.path().join(".microcrab").canonicalize().unwrap()
    );
    assert_eq!(
        config.agent.unwrap().path,
        config.startup_dir.join(".microcrab/agents/registered.wasm")
    );
    assert!(config.private_paths.contains(&config.data_dir));
}

#[test]
fn explicit_storage_and_agent_overrides_remain_startup_relative() {
    let startup = tempfile::tempdir().unwrap();
    let mut value = example();
    value["data_dir"] = "retained-data".into();
    value["agent"]["path"] = "installed/selected.wasm".into();
    let mut config: Config = serde_json::from_value(value).unwrap();
    config.resolve(startup.path()).unwrap();
    assert_eq!(
        config.data_dir,
        startup.path().join("retained-data").canonicalize().unwrap()
    );
    assert_eq!(
        config.agent.unwrap().path,
        config.startup_dir.join("installed/selected.wasm")
    );
    assert!(
        config
            .private_paths
            .contains(&startup.path().canonicalize().unwrap().join(".microcrab"))
    );
}

#[test]
fn single_and_additional_agents_use_trusted_paths_and_preserve_defaults() {
    let root = tempfile::tempdir().unwrap();
    let mut value = example();
    let entry = serde_json::json!({
        "path":"private/browser.wasm", "name":"inspection", "mode":"observe", "restore_only":true,
    });
    let mut retired = example();
    retired["browser_agent"] = entry.clone();
    assert!(serde_json::from_value::<Config>(retired).is_err());

    value["agents"] = serde_json::json!([entry.clone()]);
    let mut config: Config = serde_json::from_value(value.clone()).unwrap();
    config.resolve(root.path()).unwrap();
    let agent = &config.agents[0];
    assert_eq!(agent.path, config.startup_dir.join("private/browser.wasm"));
    assert_eq!(agent.name.as_deref(), Some("inspection"));
    assert_eq!(agent.mode.as_deref(), Some("observe"));
    assert!(agent.restore_only);
    assert!(config.agent.is_some());

    value["agent"] = entry.clone();
    value["agents"] = serde_json::json!([]);
    let mut single: Config = serde_json::from_value(value.clone()).unwrap();
    single.resolve(root.path()).unwrap();
    assert!(single.agent.unwrap().restore_only);

    value["agent"]["path"] = "".into();
    let mut invalid: Config = serde_json::from_value(value.clone()).unwrap();
    assert!(invalid.resolve(root.path()).is_err());

    let public = config.frontend_dir.join("browser.wasm");
    std::fs::write(&public, b"fixture").unwrap();
    value["agent"]["path"] = serde_json::to_value(public).unwrap();
    let mut invalid: Config = serde_json::from_value(value).unwrap();
    assert!(invalid.resolve(root.path()).is_err());
}

#[test]
fn agent_configuration_rejects_removed_fields() {
    for (field, value_for_field) in [
        ("expected_sha256", serde_json::json!("a".repeat(64))),
        ("capabilities", serde_json::json!(["web_transport"])),
    ] {
        let mut entry = serde_json::json!({"path": "private/browser.wasm"});
        entry[field] = value_for_field;
        let mut single = example();
        single["agent"] = entry.clone();
        assert!(serde_json::from_value::<Config>(single).is_err());
        let mut multiple = example();
        multiple["agents"] = serde_json::json!([entry]);
        assert!(serde_json::from_value::<Config>(multiple).is_err());
    }
}

#[test]
fn jsonc_preserves_urls_unicode_comment_markers_and_escaped_strings() {
    let text = r#"// leading comment
    {
        "url": "https://example.invalid/path//literal?x=/*literal*/",
        /* 中文 block comment */
        "escaped": "quote: \" // string; slash: \\ /* string */",
        "items": ["a", /* between comma and closer */],
        "nested": {"ok": true,},
    } // final comment without newline"#;
    let value = jsonc::parse(text).unwrap();
    assert_eq!(
        value["url"],
        "https://example.invalid/path//literal?x=/*literal*/"
    );
    assert_eq!(
        value["escaped"],
        "quote: \" // string; slash: \\ /* string */"
    );
    assert_eq!(value["items"], serde_json::json!(["a"]));
    assert_eq!(value["nested"], serde_json::json!({"ok":true}));
    assert_eq!(
        jsonc::parse("[1,\r\n// line\r\n]").unwrap(),
        serde_json::json!([1])
    );
}

#[test]
fn jsonc_rejects_invalid_grammar_and_unterminated_comments_without_input_diagnostics() {
    for text in [
        "/* synthetic-private",
        "{\"synthetic-private\":true} /* unfinished",
        "[1,,]",
        "[,]",
        "{,}",
        "{\"x\":,}",
        "[1 2]",
        "{unquoted:1}",
        "{'x':1}",
        "[1/* split token */2]",
        "[tru/* split token */e]",
        "{\"x\":\"unterminated\\\"}",
    ] {
        let error = jsonc::parse(text).unwrap_err();
        assert_eq!(error.code, "invalid_format");
        assert_eq!(error.stage, "configuration");
        if text.contains("/* synthetic-private") || text.contains("/* unfinished") {
            assert_eq!(error.cause, "unterminated JSONC block comment");
        } else {
            let expected = match text {
                "[1,,]" | "{\"x\":,}" => "expected value",
                "[,]" => "expected value",
                "{,}" | "{unquoted:1}" | "{'x':1}" => "key must be a string",
                "[1 2]" | "[1/* split token */2]" => "expected comma or array end",
                "[tru/* split token */e]" => "expected ident",
                _ => "EOF while parsing a string",
            };
            assert!(error.cause.contains(expected), "{text}: {error:?}");
            assert!(error.cause.contains("line 1, column "), "{error:?}");
        }
        assert_eq!(
            error.to_string(),
            format!("configuration: invalid_format: {}", error.cause)
        );
        assert!(error.cause.len() <= 2048);
        assert!(!format!("{error:?}").contains("synthetic-private"));
    }
}

#[test]
fn default_discovery_requires_jsonc_without_legacy_json_fallback() {
    let startup = tempfile::tempdir().unwrap();
    let mut legacy = example();
    legacy["listen"] = "127.0.0.1:4100".into();
    write_config(startup.path(), ".microcrab/config.json", &legacy);
    assert_safe_error(
        Config::read_default_at(startup.path()).err().unwrap(),
        "file_not_found",
        "kind=NotFound; os_error=",
    );

    let preferred = write_config(startup.path(), DEFAULT_CONFIG_PATH, &example());
    assert_eq!(
        Config::read_default_at(startup.path()).unwrap().listen,
        "127.0.0.1:4096"
    );
    std::fs::write(preferred, "/* synthetic-private unfinished").unwrap();
    assert_safe_error(
        Config::read_default_at(startup.path()).err().unwrap(),
        "invalid_format",
        "unterminated JSONC block comment",
    );
}

#[tokio::test]
async fn renamed_defaults_ignore_retired_configuration_and_keep_it_private() {
    let startup = tempfile::tempdir().unwrap();
    let mut retired = example();
    retired["listen"] = "127.0.0.1:4100".into();
    let retired_path = write_config(startup.path(), ".micro-crab/config.jsonc", &retired);
    let original = std::fs::read(&retired_path).unwrap();
    assert_safe_error(
        Config::read_default_at(startup.path()).err().unwrap(),
        "file_not_found",
        "kind=NotFound; os_error=",
    );
    let mut current = example();
    current.as_object_mut().unwrap().remove("agent");
    write_config(startup.path(), DEFAULT_CONFIG_PATH, &current);
    let loaded = Config::read_default_at(startup.path()).unwrap();
    assert_eq!(loaded.listen, "127.0.0.1:4096");
    let host = crate::host::startup_local_host(&loaded).unwrap();
    let bytes = host
        .read_file(
            retired_path.canonicalize().unwrap(),
            1024,
            tokio_util::sync::CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(bytes, original);
}

#[tokio::test]
async fn default_private_directory_protects_preferred_legacy_and_backup_copies() {
    let startup = tempfile::tempdir().unwrap();
    let mut value = example();
    value.as_object_mut().unwrap().remove("agent");
    let preferred = write_config(startup.path(), DEFAULT_CONFIG_PATH, &value);
    let legacy = startup.path().join(".microcrab/config.json");
    let backup = startup.path().join(".microcrab/config.json.pre-jsonc.bak");
    let archived = startup.path().join(".microcrab/backups/config.json");
    std::fs::create_dir_all(archived.parent().unwrap()).unwrap();
    for path in [&legacy, &backup, &archived] {
        // Unselected copies need not parse. Protecting the directory covers all
        // copies without reading their contents during configuration discovery.
        std::fs::write(path, "synthetic-private-backup").unwrap();
    }
    let config = Config::read_default_at(startup.path()).unwrap();
    assert!(
        config
            .private_paths
            .contains(&startup.path().join(".microcrab").canonicalize().unwrap())
    );
    let host = crate::host::startup_local_host(&config).unwrap();
    for path in [preferred, legacy, backup, archived] {
        let bytes = host
            .read_file(
                path.canonicalize().unwrap(),
                1024,
                tokio_util::sync::CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(!bytes.is_empty());
    }
}

#[test]
fn explicit_paths_do_not_fall_back_and_legacy_json_remains_readable() {
    let startup = tempfile::tempdir().unwrap();
    let legacy = write_config(startup.path(), ".microcrab/config.json", &example());
    assert_eq!(
        Config::read_at(&legacy, startup.path()).unwrap().listen,
        "127.0.0.1:4096"
    );
    assert_safe_error(
        Config::read_at(&startup.path().join(DEFAULT_CONFIG_PATH), startup.path())
            .err()
            .unwrap(),
        "file_not_found",
        "kind=NotFound; os_error=",
    );
    // Public copy/paste artifacts must remain valid independently of generic
    // parser fixtures. AuthPortal supplies only an auth fragment; assemble it
    // with the full fixture and synthetic secrets without mutating environment.
    for (name, text, auth_fragment) in [
        (
            "startup-template.jsonc",
            include_str!("../../../../../config.example.jsonc"),
            false,
        ),
        (
            "public-example.jsonc",
            include_str!("../../config.example.jsonc"),
            false,
        ),
        (
            "authportal-example.jsonc",
            include_str!("../../config.authportal.example.jsonc"),
            true,
        ),
    ] {
        let text = if auth_fragment {
            let mut value = example();
            value["auth"] = jsonc::parse(text).unwrap()["auth"].clone();
            value["auth"]["jwt_secret"] =
                "synthetic-public-example-session-secret-at-least-32-bytes".into();
            value["auth"]["client_secret"] = "synthetic-public-example-oidc-secret".into();
            serde_json::to_string(&value).unwrap()
        } else {
            text.to_owned()
        };
        let path = startup.path().join(name);
        std::fs::write(&path, text).unwrap();
        let config = Config::read_at(&path, startup.path()).unwrap();
        assert!(config.private_paths.contains(&path.canonicalize().unwrap()));
    }
    // Minimal LAN dev_oidc profile omits issuer and allowed_origins.
    let mut lan = example();
    lan["listen"] = "0.0.0.0:4096".into();
    lan["auth"] = serde_json::json!({
        "dev_oidc": true,
        "client_id": "microcrab-dev",
        "redirect_uri": "http://192.168.1.20:4096/api/auth/callback",
        "jwt_secret": "synthetic-public-example-session-secret-at-least-32-bytes",
        "cookie_secure": false
    });
    let lan_path = startup.path().join("lan-dev.jsonc");
    std::fs::write(&lan_path, serde_json::to_string(&lan).unwrap()).unwrap();
    let parsed_lan = Config::read_at(&lan_path, startup.path()).unwrap();
    assert!(parsed_lan.auth.dev_oidc);
    assert!(parsed_lan.auth.allowed_origins.is_empty());
    assert_eq!(parsed_lan.auth.issuer, "");
}

#[test]
fn legacy_model_context_metadata_is_exact_scoped_and_does_not_expand_model_authority() {
    let startup = tempfile::tempdir().unwrap();
    let mut value = example();
    let model = value["provider"]["model"].as_str().unwrap().to_owned();
    value["available_models"] = serde_json::json!([
        {"id": model, "name":"Other provider", "provider_id":"other", "context_window_tokens":999999},
        {"id":"unconfigured", "name":"Display only", "provider_id":"configured", "context_window_tokens":888888},
        {"id": model, "name":"Named", "provider_id":"configured", "variants":["high"], "context_window_tokens":131072}
    ]);
    let path = write_config(startup.path(), "server.jsonc", &value);
    let config = Config::read_at(&path, startup.path()).unwrap();
    let choices = config.model_choices();
    assert_eq!(choices.len(), 1);
    assert_eq!(choices[0].id, model);
    assert_eq!(choices[0].provider_id, "configured");
    assert_eq!(choices[0].context_window_tokens, Some(131072));
    assert_eq!(choices[0].variants, ["default"]);
    assert!(
        config
            .resolve_selection("configured", "unconfigured", None)
            .is_err()
    );
    assert!(
        config
            .resolve_selection("configured", &model, Some("high"))
            .is_err()
    );
}

#[test]
fn missing_or_null_legacy_model_context_remains_unknown_without_model_name_inference() {
    let startup = tempfile::tempdir().unwrap();
    for metadata in [
        serde_json::json!({}),
        serde_json::json!({"context_window_tokens":null}),
    ] {
        let mut value = example();
        let model = value["provider"]["model"].as_str().unwrap().to_owned();
        let mut choice = serde_json::json!({"id":model,"name":"Named","provider_id":"configured"});
        choice
            .as_object_mut()
            .unwrap()
            .extend(metadata.as_object().unwrap().clone());
        value["available_models"] = serde_json::json!([choice]);
        let path = write_config(startup.path(), "server.jsonc", &value);
        let config = Config::read_at(&path, startup.path()).unwrap();
        assert_eq!(config.model_choices()[0].context_window_tokens, None);
        assert!(
            serde_json::to_value(&config.model_choices()[0])
                .unwrap()
                .get("context_window_tokens")
                .is_none()
        );
    }
    let mut value = example();
    value["available_models"] = serde_json::json!([
        {"id":"different", "name":"Display only", "provider_id":"configured", "context_window_tokens":1}
    ]);
    let config: Config = serde_json::from_value(value).unwrap();
    assert_eq!(config.model_choices()[0].context_window_tokens, None);
}

#[test]
fn invalid_legacy_model_context_values_fail_with_safe_configuration_errors() {
    let startup = tempfile::tempdir().unwrap();
    for invalid in [
        serde_json::json!(0),
        serde_json::json!(-1),
        serde_json::json!(1.5),
        serde_json::json!("synthetic-private-token"),
        serde_json::json!(true),
    ] {
        let mut value = example();
        value["available_models"] = serde_json::json!([
            {"id":value["provider"]["model"], "name":"Named", "provider_id":"configured", "context_window_tokens":invalid}
        ]);
        let path = write_config(startup.path(), "server.jsonc", &value);
        assert_safe_error(
            Config::read_at(&path, startup.path()).err().unwrap(),
            "invalid_fields",
            "expected a nonzero u64",
        );
    }
}

#[test]
fn in_memory_zero_model_context_is_rejected_before_creating_private_directories() {
    let startup = tempfile::tempdir().unwrap();
    let mut config: Config = serde_json::from_value(example()).unwrap();
    let provider = config.provider.as_ref().unwrap();
    config.available_models = vec![ModelChoice {
        id: provider.model.clone(),
        name: provider.model.clone(),
        provider_id: "configured".into(),
        protocol: provider.protocol,
        variants: vec!["default".into()],
        context_window_tokens: Some(0),
        max_output_tokens: None,
        provider_output_token_limit: None,
    }];
    assert_safe_error(
        config.resolve(startup.path()).err().unwrap(),
        "invalid_context_window",
        "invalid context window",
    );
    assert!(!startup.path().join(".microcrab").exists());
}

#[test]
fn startup_projects_and_other_unknown_fields_are_rejected_without_disclosing_values() {
    let startup = tempfile::tempdir().unwrap();
    for (key, value) in [
        ("projects", serde_json::json!([])),
        (
            "projects",
            serde_json::json!([{"id":"synthetic-private","owners":["*"]}]),
        ),
        (
            "synthetic-private-unknown",
            serde_json::json!("synthetic-private-value"),
        ),
    ] {
        let mut config = example();
        config[key] = value;
        let path = write_config(startup.path(), "synthetic-private.jsonc", &config);
        assert_safe_error(
            Config::read_at(&path, startup.path()).err().unwrap(),
            "invalid_fields",
            "unknown field",
        );
    }
    let mut config = example();
    config["provider"]["synthetic-private-unknown"] = "synthetic-private-value".into();
    let path = write_config(startup.path(), "synthetic-private.jsonc", &config);
    assert_safe_error(
        Config::read_at(&path, startup.path()).err().unwrap(),
        "invalid_fields",
        "unknown field",
    );
}

#[test]
fn selected_backend_default_is_feature_aware_and_explicit_file_remains_supported() {
    let mut value = example();
    value.as_object_mut().unwrap().remove("storage");
    let config: Config = serde_json::from_value(value.clone()).unwrap();
    assert!(
        config.storage
            == if cfg!(feature = "storage-sqlite") {
                Storage::Sqlite
            } else {
                Storage::File
            }
    );
    value["storage"] = "file".into();
    let config: Config = serde_json::from_value(value).unwrap();
    assert!(config.storage == Storage::File);
}
#[test]
fn sqlite_selection_diagnoses_old_namespaces_without_changing_source_bytes() {
    let startup = tempfile::tempdir().unwrap();
    let mut config: Config = serde_json::from_value(example()).unwrap();
    config.resolve(startup.path()).unwrap();
    config.storage = Storage::Sqlite;
    let old = config
        .data_dir
        .join("sessions/old/subsessions/child/audit.jsonl");
    std::fs::create_dir_all(old.parent().unwrap()).unwrap();
    let frozen = b"historical evidence\n";
    std::fs::write(&old, frozen).unwrap();
    assert!(
        config
            .validate_storage_namespace()
            .unwrap_err()
            .to_string()
            .contains("explicit byte-preserving migration")
    );
    assert_eq!(std::fs::read(&old).unwrap(), frozen);
    assert!(!config.data_dir.join("storage.sqlite").exists());
    config.storage = Storage::Postgres;
    config.postgres = Some(PostgresConfig {
        url: "postgres://127.0.0.1:5432/microcrab".into(),
        schema: "public".into(),
        max_conns: 4,
    });
    assert!(
        config
            .validate_storage_namespace()
            .unwrap_err()
            .to_string()
            .contains("PostgreSQL backend found historical file audit/usage/Journal evidence")
    );
    assert_eq!(std::fs::read(&old).unwrap(), frozen);
    config.storage = Storage::File;
    config.validate_storage_namespace().unwrap();
}

#[test]
fn startup_settings_reject_retired_agent_budget_fields() {
    for field in ["agent_wasm_fuel", "agent_wasm_fuel_max"] {
        let mut raw = example();
        raw[field] = 10_000_000.into();
        let error = serde_json::from_value::<Config>(raw).err().unwrap();
        assert!(
            error
                .to_string()
                .contains(&format!("unknown field `{field}`"))
        );
    }
}

#[test]
fn advertised_origin_uses_only_canonical_server_addresses() {
    let mut cfg: Config = serde_json::from_value(example()).unwrap();
    cfg.listen = "0.0.0.0:4096".into();
    cfg.auth.allowed_origins = vec!["https://frontend.example".into()];
    assert_eq!(
        cfg.advertised_origin().as_deref(),
        Some("http://127.0.0.1:4096")
    );
    cfg.auth.redirect_uri = "http://[::]:4096/api/auth/callback".into();
    assert!(cfg.advertised_origin().is_none());
    cfg.public_origin = Some("https://agent.example:8443".into());
    assert_eq!(
        cfg.speaker_endpoints("s1").unwrap().rpc_url,
        "https://agent.example:8443/api/v1/a2a/sessions/s1"
    );
    for bad in [
        "https://agent.example/",
        "https://agent.example/path",
        "https://agent.example?x=1",
        "ftp://agent.example",
        "https://secret@agent.example",
        "http://0.0.0.0:4096",
        "http://[::]",
        "https://*.example",
        "http://example:0",
        "https://Example:443",
        "invalid",
    ] {
        cfg.public_origin = Some(bad.into());
        assert!(cfg.advertised_origin().is_none());
        let startup = tempfile::tempdir().unwrap();
        let err = cfg.resolve(startup.path()).unwrap_err();
        assert_eq!(
            err.downcast_ref::<ConfigError>().unwrap().code,
            "invalid_public_origin"
        );
    }
}

#[test]
fn unconfigured_shared_provider_has_no_synthesized_configured_fallback() {
    let startup = tempfile::tempdir().unwrap();
    let mut raw = example();
    raw.as_object_mut().unwrap().remove("provider");
    raw["available_models"] = serde_json::json!([]);
    let mut config: Config = serde_json::from_value(raw).unwrap();
    config.validate_configured_provider().unwrap();
    config.resolve(startup.path()).unwrap();

    assert!(config.provider.is_none());
    assert!(!config.has_shared_provider());
    assert!(config.legacy_model().is_none());
    assert!(config.shared_providers().is_empty());
    assert!(config.shared_provider_route("configured", "any").is_none());
    assert!(config.provider_catalog.is_none());
    assert!(config.default_provider_and_model().is_none());
    assert!(config.model_choices().is_empty());
    assert!(config.resolve_selection("configured", "any", None).is_err());
}

#[cfg(feature = "storage-sqlite")]
#[test]
fn default_provider_and_model_uses_single_catalog_snapshot_and_declarative_fallback() {
    use std::collections::BTreeMap;
    use std::sync::{Arc, RwLock};

    let startup = tempfile::tempdir().unwrap();
    let mut cfg: Config = serde_json::from_value(example()).unwrap();
    cfg.validate_configured_provider().unwrap();
    cfg.resolve(startup.path()).unwrap();

    // Declarative fallback uses ("configured", provider.model).
    let expected_model = cfg.provider.as_ref().unwrap().model.clone();
    assert_eq!(
        cfg.default_provider_and_model(),
        Some(("configured".to_owned(), expected_model))
    );

    // Managed live catalog returns (provider_id, model) from one Arc<ResolvedCatalog> snapshot.
    let make_provider = |model: &str| Provider {
        protocol: crate::config::ProviderProtocol::Generate(Protocol::OpenaiCompatible),
        auth: crate::config::AuthMode::Bearer,
        endpoint: "https://api.example.com/v1/chat/completions".into(),
        model: model.into(),
        api_key: None,
        timeout_ms: 30_000,
        max_request_bytes: None,
        headers: Default::default(),
        google_function_response_media: false,
    };
    let make_catalog = |default_id: &str, id: &str, model: &str| {
        let mut entries = BTreeMap::new();
        entries.insert(
            id.to_owned(),
            (
                make_provider(model),
                vec![ModelChoice {
                    id: model.to_owned(),
                    name: model.to_owned(),
                    provider_id: id.to_owned(),
                    protocol: crate::config::ProviderProtocol::Generate(Protocol::OpenaiCompatible),
                    variants: vec!["default".into()],
                    context_window_tokens: None,
                    max_output_tokens: None,
                    provider_output_token_limit: None,
                }],
            ),
        );
        Arc::new(provider::ResolvedCatalog::from_shared(
            default_id.to_owned(),
            entries,
        ))
    };
    let live = Arc::new(RwLock::new(Some(make_catalog("alpha", "alpha", "m-alpha"))));
    cfg.live_provider_catalog = Some(live.clone());
    assert_eq!(
        cfg.default_provider_and_model(),
        Some(("alpha".to_owned(), "m-alpha".to_owned()))
    );

    // Swap live catalog atomically -> pair always matches the new snapshot.
    *live.write().unwrap() = Some(make_catalog("beta", "beta", "m-beta"));
    assert_eq!(
        cfg.default_provider_and_model(),
        Some(("beta".to_owned(), "m-beta".to_owned()))
    );

    // Empty default_provider_id returns None.
    *live.write().unwrap() = Some(make_catalog("", "beta", "m-beta"));
    assert!(cfg.default_provider_and_model().is_none());

    // Empty catalog returns None.
    *live.write().unwrap() = Some(Arc::new(provider::ResolvedCatalog::from_shared(
        String::new(),
        BTreeMap::new(),
    )));
    assert!(cfg.default_provider_and_model().is_none());
}

#[test]
fn declarative_config_rejects_missing_or_malformed_configured_provider() {
    let startup = tempfile::tempdir().unwrap();

    let mut missing = example();
    missing.as_object_mut().unwrap().remove("provider");
    let path = write_config(startup.path(), "missing-provider.jsonc", &missing);
    assert_safe_error(
        Config::read_at(&path, startup.path()).err().unwrap(),
        "invalid_fields",
        "missing provider configuration",
    );

    let mut missing_env = example();
    missing_env["provider"]["api_key"] = serde_json::json!("env:MC_TEST_DEFINITELY_ABSENT_SECRET");
    let path = write_config(startup.path(), "missing-env.jsonc", &missing_env);
    let err = Config::read_at(&path, startup.path()).err().unwrap();
    let err = err.downcast_ref::<ConfigError>().unwrap();
    assert_eq!(err.stage, "secret_reference");
    assert_eq!(err.code, "environment_reference_absent");

    let mut bad_endpoint = example();
    bad_endpoint["provider"]["endpoint"] = serde_json::json!("not-a-url");
    let path = write_config(startup.path(), "bad-endpoint.jsonc", &bad_endpoint);
    let err = Config::read_at(&path, startup.path()).err().unwrap();
    let err = err.downcast_ref::<ConfigError>().unwrap();
    assert_eq!(err.stage, "provider");
    assert_eq!(err.code, "invalid_options");

    let mut decision_single = example();
    decision_single["provider"]["protocol"] = serde_json::json!("openai-decision");
    let path = write_config(startup.path(), "decision-single.jsonc", &decision_single);
    let err = Config::read_at(&path, startup.path()).err().unwrap();
    let err = err.downcast_ref::<ConfigError>().unwrap();
    assert_eq!(err.stage, "provider");
    assert_eq!(err.code, "unsupported_capability");
}

#[test]
fn read_in_does_not_create_default_private_dir_under_explicit_config() {
    let work = tempfile::tempdir().unwrap();
    let cfg_dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let public = tempfile::tempdir().unwrap();
    let mut value = example();
    value["data_dir"] = serde_json::json!(data.path());
    value["frontend_dir"] = serde_json::json!(public.path());
    let cfg_path = write_config(cfg_dir.path(), "explicit.jsonc", &value);

    let cfg = Config::read_in(&cfg_path, work.path()).unwrap();
    assert!(
        !work.path().join(".microcrab").exists(),
        "explicit --config with --work-dir must not create <work_dir>/.microcrab"
    );
    assert_eq!(cfg.frontend_dir, public.path().canonicalize().unwrap());
    assert_eq!(cfg.data_dir, data.path().canonicalize().unwrap());
}
