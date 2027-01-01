use super::*;
fn metadata() -> Value {
    json!({"workspace_members":["panel","fixture","agent","browser"],"packages":[
        {"id":"panel","name":"panel","metadata":{"microcrab":{"artifact-kind":"client-plugin","component-name":"test-panel","plugin-id":"microcrab.test-panel","default-enabled":true}},"targets":[{"name":"panel_module","crate_types":["cdylib","rlib"]}]},
        {"id":"fixture","name":"fixture","metadata":{"microcrab":{"artifact-kind":"client-plugin","component-name":"fixture","plugin-id":"microcrab.fixture","default-enabled":false}},"targets":[{"name":"fixture_module","crate_types":["cdylib"]}]},
        {"id":"agent","name":"agent","metadata":{"microcrab":{"artifact-kind":"agent","component-name":"agent"}},"targets":[{"name":"agent","crate_types":["cdylib"]}]},
        {"id":"browser","name":"browser","metadata":{"microcrab":{"artifact-kind":"frontend-host"}},"targets":[{"name":"browser","crate_types":["cdylib"]}]}
    ]})
}
#[test]
fn plugins_are_distinct_from_agents_and_browser_hosts_before_selection() {
    let data = metadata();
    let plugins = discover(&data, &BTreeSet::new()).unwrap();
    assert_eq!(plugins.len(), 2);
    assert_eq!(plugins[0].id, "microcrab.fixture");
    assert!(!plugins[0].default_enabled);
    assert!(plugins[1].default_enabled);
    let selected = BTreeSet::from(["panel".into()]);
    assert_eq!(
        discover(&data, &selected).unwrap()[0].module,
        "panel_module"
    );
    for name in ["agent", "browser", "absent"] {
        assert!(discover(&data, &BTreeSet::from([name.into()])).is_err());
    }
    let mut unknown = data.clone();
    unknown["packages"][3]["metadata"]["microcrab"]["artifact-kind"] = "unknown".into();
    assert!(
        discover(&unknown, &selected)
            .unwrap_err()
            .to_string()
            .contains("unknown microcrab artifact-kind")
    );
}
#[test]
fn malformed_and_colliding_declarations_fail_without_building() {
    for (field, value) in [
        ("plugin-id", json!("../escape")),
        ("component-name", json!("")),
        ("default-enabled", json!("true")),
        ("artifact-kind", json!(3)),
    ] {
        let mut data = metadata();
        data["packages"][0]["metadata"]["microcrab"][field] = value;
        assert!(discover(&data, &BTreeSet::new()).is_err(), "{field}");
    }
    let mut data = metadata();
    data["packages"][1]["metadata"]["microcrab"]["plugin-id"] = "microcrab.test-panel".into();
    assert!(discover(&data, &BTreeSet::new()).is_err());
}
#[test]
fn install_records_emit_only_canonical_fields_and_reject_supersedes() {
    let data = metadata();
    let hash = "d758213d4827327b8c41df43152b46d0c2a78d9930b1fdd892481a8245e53587";
    let plugins = discover(&data, &BTreeSet::new()).unwrap();
    assert_eq!(
        installed_record(&plugins[0], "fixture.wasm", hash),
        json!({"id":"microcrab.fixture","file":"fixture.wasm","sha256":hash,"default_enabled":false})
    );
    assert_eq!(
        installed_record(&plugins[1], "panel.wasm", hash),
        json!({"id":"microcrab.test-panel","file":"panel.wasm","sha256":hash,"default_enabled":true})
    );
    for value in [Value::Null, json!([]), json!([hash]), json!("bad")] {
        let mut rejected = metadata();
        rejected["packages"][0]["metadata"]["microcrab"]["supersedes"] = value.clone();
        let error = discover(&rejected, &BTreeSet::from(["fixture".into()])).unwrap_err();
        assert!(error.to_string().contains("supersedes"), "{value}: {error}");
    }
}
#[test]
fn cli_profiles_and_selections_are_explicit() {
    for args in [
        vec!["--release", "--debug"],
        vec!["--only"],
        vec!["--only", "panel,,fixture"],
        vec!["--install-dir", "--debug"],
        vec!["--unknown"],
    ] {
        assert!(parse(args.into_iter().map(str::to_owned)).is_err());
    }
    let options = parse(
        [
            "--release",
            "--validate",
            "--install",
            "--only",
            "panel,fixture",
        ]
        .into_iter()
        .map(str::to_owned),
    )
    .unwrap()
    .unwrap();
    assert!(options.release && options.validate);
    assert_eq!(options.install, Some("frontend/public/plugins".into()));
    assert_eq!(options.only.len(), 2);
}
#[test]
fn validation_rejects_core_modules_even_when_valid_wasm() {
    assert!(
        validate_component(b"\0asm\x01\0\0\0")
            .unwrap_err()
            .to_string()
            .contains("not a Component")
    );
    assert!(validate_component(b"not wasm").is_err());
    // Empty Component header is valid; guest semantics/imports are inspected by
    // the runtime before it calls a plugin's manifest, never inferred from ids.
    assert!(validate_component(b"\0asm\x0d\0\x01\0").is_ok());
}
