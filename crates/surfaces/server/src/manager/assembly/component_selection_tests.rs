use super::*;
use microcrab_host_api::{FsApi, HostAPI, NetApi, ProcessApi, ShellApi};
use microcrab_host_local::{LocalHost, ResourceLimits};
use serde_json::json;

const FIRST: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const OTHER: &str = "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff";

fn config() -> Config {
    serde_json::from_str(include_str!("../../../config.example.json")).unwrap()
}

fn selection(
    catalog: &[ComponentCatalog],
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
    let mut catalog = vec![ComponentCatalog {
        digest: FIRST.into(),
        source,
        agents: vec![],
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
    assert_eq!(catalog[0].name(), Some("custom-name"));
    assert_eq!(catalog[0].mode(), Some("custom-mode"));

    catalog.push(ComponentCatalog {
        digest: OTHER.into(),
        source: config().agent.unwrap(),
        agents: vec![],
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
    project: Option<&str>,
    restore: bool,
) -> Result<Vec<ComponentCatalog>, Error> {
    component_catalog(config, host, project, restore)
        .await?
        .discovered()
}

fn write_component(path: &Path, describe_body: &str) {
    use crate::manager::{host_shell_fixture, typed_agent_fixture};

    let catalog = r#"[{"name":"fixture","modes":[{"name":"execute","role":"both"}],"variables":{},"tools":[{"name":"echo","description":"fixture","parameters":{"type":"object"}}]}]"#;
    let source = host_shell_fixture::shell_component_source(false, catalog, 0);
    let signature = r#"(func (export "describe") (param i32 i32) (result i32)"#;
    assert!(source.contains(signature));
    let source = source.replacen(signature, &format!("{signature}\n{describe_body}"), 1);
    std::fs::write(path, typed_agent_fixture::component(&source)).unwrap();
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
    let catalog = discover(&config, host, Some("project"), false).await.unwrap();
    assert_eq!(catalog.len(), 1);
    assert_eq!(catalog[0].agents[0].name, "fixture");
}

#[tokio::test]
async fn guest_trap_is_reported_when_discovery_has_no_usable_candidate() {
    let root = tempfile::tempdir().unwrap();
    let trap = root.path().join("trap.wasm");
    write_component(&trap, "unreachable");
    let mut config = config();
    config.agent = Some(serde_json::from_value(json!({"path": trap})).unwrap());
    let host = Arc::new(RouteHost);
    let outcome = component_catalog(&config, host.clone(), None, false).await.unwrap();
    assert_eq!(
        selection(&outcome.components, Some(OTHER), false),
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
    let host = Arc::new(LocalHost::new_filesystem(root.path(), ResourceLimits::default()).unwrap());
    assert!(
        discover(&config, Arc::new(RouteHost), Some("project"), false)
            .await
            .unwrap()
            .is_empty()
    );
    let catalog = discover(&config, host.clone(), Some("project"), false)
        .await
        .unwrap();
    assert_eq!(catalog.len(), 1);
    assert_eq!(catalog[0].digest, fixture_digest);
    assert!(!catalog[0].agents.is_empty());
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
    let (_loaded, digest) = load(&config.agents[0], host.clone(), Some("project")).unwrap();
    assert_eq!(digest, fixture_digest);

    config.agents[0].restore_only = true;
    assert!(
        discover(&config, host.clone(), Some("project"), false)
            .await
            .unwrap()
            .is_empty()
    );
    let catalog = discover(&config, host.clone(), Some("project"), true)
        .await
        .unwrap();
    assert_eq!(
        catalog.first().map(|entry| entry.digest.as_str()),
        Some(fixture_digest.as_str())
    );

    // A different but valid component at the same path must not match the old pin.
    let mut changed = std::fs::read(&path).unwrap();
    changed.extend([0, 4, 3, b'n', b'e', b'w']); // An inert custom section.
    std::fs::write(&path, changed).unwrap();
    let catalog = discover(&config, host, Some("project"), true)
        .await
        .unwrap();
    assert_eq!(catalog.len(), 1);
    assert_ne!(catalog[0].digest, fixture_digest);
    assert_eq!(
        selection(&catalog, Some(&fixture_digest), false),
        Err("component_unavailable".into())
    );
}
