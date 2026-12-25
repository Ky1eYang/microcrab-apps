use super::*;
use microcrab_host_api::{FsApi, HostAPI, NetApi, ProcessApi, ShellApi};
use microcrab_host_native::{NativeHost, ResourceLimits};
use serde_json::json;

const FIRST: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const OTHER: &str = "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff";

fn config() -> Config {
    serde_json::from_str(include_str!("../../../config.example.json")).unwrap()
}

fn selection(
    catalog: &[MainComponent],
    requested: Option<&str>,
    embedded: bool,
) -> Result<Option<String>, String> {
    select_component(catalog, requested, embedded)
        .map(|value| value.map(|component| component.digest.clone()))
        .map_err(|error| error.code)
}

#[test]
fn selection_preserves_exact_digest_and_unambiguous_default() {
    let source = serde_json::from_value(json!({
        "path": "private/browser.wasm", "name": "custom-name", "mode": "custom-mode",
    }))
    .unwrap();
    let metadata = microcrab_agent_types::catalog::StaticCatalog::from_json(br#"[
        {"name":"custom-name","modes":[{"name":"custom-mode","role":"both","prompt":"","description":""}]}
    ]"#).unwrap();
    let mut catalog = vec![MainComponent {
        digest: FIRST.into(),
        source,
        catalog: metadata.clone(),
    }];
    assert_eq!(selection(&catalog, None, false), Ok(Some(FIRST.into())));
    assert_eq!(
        selection(&catalog, Some(FIRST), false),
        Ok(Some(FIRST.into()))
    );
    assert_eq!(
        selection(&catalog, Some(&FIRST.to_uppercase()), false),
        Err("component_unavailable".into())
    );
    assert_eq!(catalog[0].source.name.as_deref(), Some("custom-name"));
    assert_eq!(catalog[0].source.mode.as_deref(), Some("custom-mode"));

    catalog.push(MainComponent {
        digest: OTHER.into(),
        source: config().agent.unwrap(),
        catalog: metadata,
    });
    assert_eq!(
        selection(&catalog, None, false),
        Err("component_required".into())
    );
    assert_eq!(
        selection(&catalog, Some(OTHER), false),
        Ok(Some(OTHER.into()))
    );
    assert_eq!(
        selection(&[], None, false),
        Err("component_unavailable".into())
    );
    assert_eq!(selection(&[], None, true), Ok(None));
}

struct RouteHost;

impl ProcessApi for RouteHost {}
impl FsApi for RouteHost {}
impl NetApi for RouteHost {}
impl ShellApi for RouteHost {}
impl HostAPI for RouteHost {}
impl Host for RouteHost {
    fn info(&self) -> Result<microcrab_host_api::HostInfo, microcrab_host_api::ToolError> {
        Ok(microcrab_host_api::HostInfo {
            os_family: microcrab_host_api::OsFamily::Unix,
            os: "fixture".into(),
            arch: "fixture".into(),
            shell: "none".into(),
            path_separator: "/".into(),
            newline: "\n".into(),
            capabilities: vec![],
            resources: None,
            virtual_shell: None,
            description: None,
        })
    }
}

async fn discover(
    config: &Config,
    host: Arc<dyn Host>,
    _project: Option<&str>,
    restore: bool,
) -> Result<Vec<ComponentCatalog>, Error> {
    component_catalog(config, host, restore).await?.discovered()
}

fn write_component(path: &Path, describe_body: &str) {
    use crate::manager::{host_shell_fixture, typed_agent_fixture};

    let catalog = r#"[{"name":"fixture","modes":[{"name":"execute","role":"both"}],"variables":{},"tools":[{"name":"echo","description":"fixture","parameters":{"type":"object"}}]}]"#;
    let source = host_shell_fixture::shell_component_source(false, catalog, 0);
    let signature = r#"(func (export "describe") (param i32 i32) (result i32)"#;
    assert!(source.contains(signature));
    let source = source.replacen(signature, &format!("{signature}\n{describe_body}"), 1);
    let bytes = typed_agent_fixture::component(&source, catalog);
    std::fs::write(path, bytes).unwrap();
}

#[tokio::test]
async fn configured_component_discovers_after_finite_guest_work() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("finite.wasm");
    // This finite loop exceeds the former 10,000,000-instruction default.
    write_component(
        &path,
        r#"
        (local $i i32)
        (loop $spin
          (local.set $i (i32.add (local.get $i) (i32.const 1)))
          (br_if $spin (i32.lt_u (local.get $i) (i32.const 2000000))))
        (i32.store (i32.const 1024) (local.get $i))
        "#,
    );
    let mut config = config();
    config.agent = Some(serde_json::from_value(json!({"path": path})).unwrap());
    let host = Arc::new(RouteHost);
    let catalog = discover(&config, host, Some("project"), false)
        .await
        .unwrap();
    assert_eq!(catalog.len(), 1);
    assert_eq!(catalog[0].agents[0].name, "fixture");
}

#[test]
fn partial_pinned_selection_never_falls_back_to_an_implicit_mode() {
    assert!(pinned_selection(Some("fixture"), None).is_err());
    assert!(pinned_selection(None, Some("second")).is_err());
    assert_eq!(pinned_selection(None, None).unwrap(), None);
    assert_eq!(
        pinned_selection(Some("fixture"), Some("second")).unwrap(),
        Some(("fixture", "second")),
    );
}

#[test]
fn pinned_selection_skips_unselected_guests_and_propagates_selected_traps() {
    let root = tempfile::tempdir().unwrap();
    let trap = root.path().join("trap.wasm");
    let valid = root.path().join("valid.wasm");
    write_component(&trap, "unreachable");
    write_component(&valid, "");
    let digest = |path: &Path| microcrab_host_protocol::sha256(&std::fs::read(path).unwrap());
    let candidates = || {
        vec![
            serde_json::from_value(json!({"path":trap})).unwrap(),
            serde_json::from_value(json!({"path":valid})).unwrap(),
        ]
    };
    let host = Arc::new(RouteHost);
    let (selected, guest) =
        load_pinned(candidates(), &digest(&valid), host.clone(), None, None).unwrap();
    assert_eq!(selected.source.path, valid);
    assert_eq!(selected.agents, guest.agents());
    let trap_error = load_pinned(candidates(), &digest(&trap), host.clone(), None, None)
        .err()
        .unwrap();
    assert_eq!(
        super::super::safe(trap_error).details.unwrap()["diagnostic"]["wasm_failure"]["cause"],
        "unreachable"
    );
    std::fs::write(&valid, b"replaced").unwrap();
    let error = load_pinned(candidates(), &selected.digest, host, None, None)
        .err()
        .unwrap();
    assert!(
        error
            .to_string()
            .contains("pinned agent component unavailable")
    );
}

#[test]
fn prepared_agent_is_bound_to_the_selected_source_host_and_mode() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("selected.wasm");
    write_component(&path, "");
    let source: Agent = serde_json::from_value(json!({"path":path})).unwrap();
    let candidates = std::slice::from_ref(&source);
    let (_, digest) = microcrab_app_bootstrap::agent::catalog(&path).unwrap();
    let host: Arc<dyn Host> = Arc::new(RouteHost);
    let other: Arc<dyn Host> = Arc::new(RouteHost);
    let prepare = || {
        PreparedAgent::load(
            source.clone(),
            &digest,
            host.clone(),
            "fixture".into(),
            "execute".into(),
        )
        .unwrap()
    };
    let name = Some("fixture");
    let mode = Some("execute");
    let prepared = prepare();
    let original = prepared.guest.tools()[0].clone();
    let (_, admitted) = prepared
        .admit(candidates, &digest, &host, name, mode)
        .unwrap();
    assert!(Arc::ptr_eq(&original, &admitted.tools()[0]));
    assert!(
        prepare()
            .admit(candidates, &digest, &other, name, mode)
            .is_err()
    );
    assert!(prepare().admit(&[], &digest, &host, name, mode).is_err());
    assert!(
        prepare()
            .admit(candidates, OTHER, &host, name, mode)
            .is_err()
    );
    assert!(
        prepare()
            .admit(candidates, &digest, &host, name, Some("other"))
            .is_err()
    );
    assert!(
        prepare()
            .admit(candidates, &digest, &host, Some("other"), mode)
            .is_err()
    );
    let pending = prepare();
    write_component(&path, "unreachable");
    let error = pending
        .admit(candidates, &digest, &host, name, mode)
        .err()
        .unwrap();
    assert!(
        error
            .to_string()
            .contains("pinned agent component unavailable")
    );
}

#[test]
fn static_pin_includes_hidden_agents_and_modes_without_executing_exports() {
    use microcrab_agent_types::catalog::StaticCatalog;
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("mixed.wasm");
    let metadata = json!([
        {"name":"helper","modes":[{"name":"assist","role":"sub_agent","description":"","prompt":""}]},
        {"name":"mixed","modes":[
            {"name":"chat","role":"main_agent","description":"","prompt":""},
            {"name":"child","role":"sub_agent","description":"","prompt":"private mode"}
        ]}
    ]);
    let declaration = StaticCatalog::from_json(metadata.to_string().as_bytes()).unwrap();
    let mut bytes = wat::parse_str("(component)").unwrap();
    declaration.append_to(&mut bytes).unwrap();
    std::fs::write(&path, bytes).unwrap();
    let source = serde_json::from_value(json!({"path":path})).unwrap();
    let (components, unavailable) = main_components(vec![source]);
    assert_eq!(unavailable, 0);
    let selected = select_component(&components, None, false).unwrap().unwrap();
    assert!(selected.main_agent("helper").is_none());
    let pin = selected.discovery_digest().unwrap();
    let mut loaded: Vec<_> = declaration
        .agents()
        .iter()
        .map(AgentIdentity::unresolved)
        .collect();
    assert_eq!(pin, identity_digest(&loaded).unwrap());
    assert_ne!(pin, identity_digest(&loaded[1..]).unwrap());
    loaded[1].modes.pop();
    assert_ne!(pin, identity_digest(&loaded).unwrap());
    let main = declaration.into_main_agents();
    assert_eq!(main.len(), 1);
    assert_eq!(main[0].modes.len(), 1);
    assert_eq!(main[0].modes[0].name, "chat");
}

#[test]
fn identity_digest_pins_mode_text_and_role_but_not_host_projection() {
    let mut catalog: Vec<AgentInfo> = serde_json::from_value(json!([{
        "name":"fixture", "modes":[{"name":"execute", "role":"both"}],
        "variables":{}, "tools":[{"name":"echo", "description":"echo", "parameters":{"type":"object"}}]
    }])).unwrap();
    let pin = identity_digest(&catalog).unwrap();
    catalog[0].tools.clear();
    catalog[0].modes[0].permissions.clear();
    assert_eq!(identity_digest(&catalog).unwrap(), pin);
    catalog[0].modes[0].role = AgentRole::SubAgent;
    assert_ne!(identity_digest(&catalog).unwrap(), pin);
    catalog[0].modes[0].role = AgentRole::Both;
    catalog[0].modes[0].prompt = "changed".to_owned();
    assert_ne!(identity_digest(&catalog).unwrap(), pin);
}

#[tokio::test]
async fn guest_trap_is_reported_when_discovery_has_no_usable_candidate() {
    let root = tempfile::tempdir().unwrap();
    let trap = root.path().join("trap.wasm");
    write_component(&trap, "unreachable");
    let mut config = config();
    config.agent = Some(serde_json::from_value(json!({"path": trap})).unwrap());
    let host = Arc::new(RouteHost);
    let outcome = component_catalog(&config, host.clone(), false)
        .await
        .unwrap();
    let (listed, unavailable) = main_components(config.configured_agents().cloned().collect());
    assert_eq!(unavailable, 0);
    assert_eq!(listed.len(), 1);
    assert!(listed[0].main_agent("fixture").is_some());
    assert_eq!(
        selection(&listed, Some(OTHER), false),
        Err("component_unavailable".into()),
    );
    let error = outcome.discovered().err().expect("discovery trap");
    let wire = super::super::safe(error);
    assert_eq!(wire.code, "operation_failed");
    assert_eq!(
        wire.details.unwrap()["diagnostic"]["wasm_failure"]["cause"],
        "unreachable"
    );

    let available = root.path().join("available.wasm");
    write_component(&available, "");
    config.agents = vec![serde_json::from_value(json!({"path": available})).unwrap()];
    assert_eq!(discover(&config, host, None, false).await.unwrap().len(), 1);
}

#[tokio::test]
#[ignore = "requires a built Browser artifact in MICROCRAB_TEST_BROWSER_COMPONENT"]
async fn browser_real_component_is_cataloged_from_its_imports() {
    use sha2::{Digest, Sha256};

    let artifact = std::env::var_os("MICROCRAB_TEST_BROWSER_COMPONENT").unwrap();
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("fixture.wasm");
    let bytes = std::fs::read(artifact).unwrap();
    std::fs::write(&path, &bytes).unwrap();
    let fixture_digest = format!("{:x}", Sha256::digest(bytes));
    let mut config = config();
    config.agent = None;
    config.agents = vec![serde_json::from_value(json!({"path": path})).unwrap()];
    let host =
        Arc::new(NativeHost::new_filesystem(root.path(), ResourceLimits::default()).unwrap());
    assert!(
        discover(&config, Arc::new(RouteHost), Some("project"), false)
            .await
            .unwrap()
            .is_empty()
    );
    let (catalog, unavailable) = main_components(config.agents.clone());
    assert_eq!(unavailable, 0);
    assert_eq!(catalog.len(), 1);
    assert_eq!(catalog[0].digest, fixture_digest);
    assert!(!catalog[0].catalog.agents().is_empty());
    assert_eq!(
        selection(&catalog, None, false),
        Ok(Some(fixture_digest.clone()))
    );
    assert_eq!(
        selection(&catalog, Some(&fixture_digest), false),
        Ok(Some(fixture_digest.clone()))
    );
    assert_eq!(
        selection(&catalog, Some(OTHER), false),
        Err("component_unavailable".into())
    );
    let (pinned_catalog, _loaded) = load_pinned(
        config.agents.clone(),
        &fixture_digest,
        host.clone(),
        Some(("browser-use", "observe")),
        None,
    )
    .unwrap();
    assert_eq!(pinned_catalog.digest, fixture_digest);

    config.agents[0].restore_only = true;
    let (create_catalog, create_unavailable) = main_components(
        config
            .configured_agents()
            .filter(|source| !source.restore_only)
            .cloned()
            .collect(),
    );
    assert_eq!(create_unavailable, 0);
    assert!(create_catalog.is_empty());
    let (restore_catalog, restore_unavailable) =
        main_components(config.configured_agents().cloned().collect());
    assert_eq!(restore_unavailable, 0);
    assert_eq!(
        restore_catalog.first().map(|entry| entry.digest.as_str()),
        Some(fixture_digest.as_str())
    );
    let (restored_pinned, _) = load_pinned(
        config.configured_agents().cloned().collect(),
        &fixture_digest,
        host.clone(),
        Some(("browser-use", "observe")),
        None,
    )
    .unwrap();
    assert_eq!(restored_pinned.digest, fixture_digest);

    // A different but valid component at the same path must not match the old pin.
    let mut changed = std::fs::read(&path).unwrap();
    changed.extend([0, 4, 3, b'n', b'e', b'w']); // An inert custom section.
    std::fs::write(&path, changed).unwrap();
    let (catalog, unavailable) = main_components(config.agents.clone());
    assert_eq!(unavailable, 0);
    assert_eq!(catalog.len(), 1);
    assert_ne!(catalog[0].digest, fixture_digest);
    assert_eq!(
        selection(&catalog, Some(&fixture_digest), false),
        Err("component_unavailable".into())
    );
}
