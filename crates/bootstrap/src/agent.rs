//! Bounded loading of a caller-selected Agent component.

use microcrab_host_api::Host;
use microcrab_session::{
    Error,
    runtime::wasm::{PreparedSelection, ResolveBootstrap, WasmAgent, WasmLimits},
};
use sha2::{Digest, Sha256};
use std::{fs::File, io::Read, path::Path, sync::Arc};

/// Load a component against the supplied Host and return its full lowercase
/// SHA-256. Hashing and Core admission use the same bounded byte snapshot.
/// The caller selects the artifact and schedules this blocking work; the digest
/// identifies the loaded bytes, independently of their configuration.
pub fn load(path: &Path, host: Arc<dyn Host>) -> Result<(WasmAgent, String), Error> {
    load_with_limits(path, WasmLimits::default(), host)
}

/// Load a component against the supplied Host and explicit WASM limits, returning
/// its full lowercase SHA-256. Hashing and Core admission use the same bounded snapshot.
pub fn load_with_limits(
    path: &Path,
    limits: WasmLimits,
    host: Arc<dyn Host>,
) -> Result<(WasmAgent, String), Error> {
    let (bytes, digest) = read_snapshot(path, limits.max_component_bytes)?;
    let agent = WasmAgent::load(&bytes, limits, host)?;
    Ok((agent, digest))
}

/// Compare the exact pin before compiling or executing any candidate code.
/// Never reopen a path after verification: the selected bytes may have changed.
pub fn load_if_pinned(
    path: &Path,
    expected: &str,
    host: Arc<dyn Host>,
    selection: Option<(&str, &str)>,
    bootstrap: Option<&ResolveBootstrap>,
) -> Result<Option<WasmAgent>, Error> {
    if let Some(selection) = selection {
        return prepare_if_pinned(path, expected, host, selection, bootstrap)?
            .map(PreparedSelection::discover).transpose();
    }
    let limits = WasmLimits::default();
    let (bytes, digest) = read_snapshot(path, limits.max_component_bytes)?;
    if digest != expected {
        return Ok(None);
    }
    if bootstrap.is_some() {
        return Err(Error::config("Restored Agent requires an explicit selection"));
    }
    WasmAgent::load(&bytes, limits, host).map(Some)
}

/// Prepare the pinned bytes without invoking any Guest export. The caller
/// supplies execution authority only after recording its resolution intent.
pub fn prepare_if_pinned(
    path: &Path,
    expected: &str,
    host: Arc<dyn Host>,
    (agent, mode): (&str, &str),
    bootstrap: Option<&ResolveBootstrap>,
) -> Result<Option<PreparedSelection>, Error> {
    let limits = WasmLimits::default();
    let (bytes, digest) = read_snapshot(path, limits.max_component_bytes)?;
    if digest != expected {
        return Ok(None);
    }
    match bootstrap {
        Some(view) => WasmAgent::prepare_restored(&bytes, limits, host, agent, mode, view),
        None => WasmAgent::prepare_selected(&bytes, limits, host, agent, mode),
    }.map(Some)
}

/// Read the identity and digest from the same bounded snapshot. No Host is needed.
pub fn catalog(path: &Path) -> Result<(microcrab_agent_types::catalog::StaticCatalog, String), Error> {
    let limits = WasmLimits::default();
    let (bytes, digest) = read_snapshot(path, limits.max_component_bytes)?;
    let catalog = microcrab_session::runtime::wasm::static_catalog(&bytes, limits)?;
    Ok((catalog, digest))
}

fn read_snapshot(path: &Path, max_component_bytes: usize) -> Result<(Vec<u8>, String), Error> {
    let mut bytes = Vec::new();
    // Keep one overflow byte so Core reports its existing typed limit error.
    File::open(path)?
        .take(max_component_bytes as u64 + 1)
        .read_to_end(&mut bytes)?;
    let digest = format!("{:x}", Sha256::digest(&bytes));
    Ok((bytes, digest))
}

#[cfg(test)]
mod tests {
    use super::*;
    use microcrab_host_api::{FsApi, HostAPI, NetApi, ProcessApi, ShellApi};
    use microcrab_session::{
        LimitKind,
        observation::diagnostics::{DiagnosticCode, DiagnosticPhase},
    };
    use std::io::ErrorKind;

    struct FixtureHost;
    impl ProcessApi for FixtureHost {}
    impl FsApi for FixtureHost {}
    impl NetApi for FixtureHost {}
    impl ShellApi for FixtureHost {}
    impl HostAPI for FixtureHost {}
    impl Host for FixtureHost {}

    #[test]
    fn catalog_reads_an_exportless_component_without_guest_admission() {
        use microcrab_agent_types::catalog::StaticCatalog;
        let identity = StaticCatalog::from_json(br#"[{"name":"fixture","modes":[{"name":"chat","description":"","prompt":"","role":"both"}]}]"#).unwrap();
        let mut bytes = b"\0asm\x0d\0\x01\0".to_vec();
        identity.append_to(&mut bytes).unwrap();
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), &bytes).unwrap();
        let (found, digest) = catalog(file.path()).unwrap();
        assert_eq!(found, identity);
        assert_eq!(digest, format!("{:x}", Sha256::digest(&bytes)));
        assert!(load(file.path(), Arc::new(FixtureHost)).is_err());
    }

    #[test]
    fn mismatch_skips_guest_compilation_and_never_accepts_a_prefix() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let bytes = b"not a component";
        std::fs::write(file.path(), bytes).unwrap();
        let digest = format!("{:x}", Sha256::digest(bytes));
        for other in [&digest[..16], &digest.to_uppercase(), &"0".repeat(64)] {
            for selection in [None, Some(("fixture", "chat"))] {
                assert!(load_if_pinned(file.path(), other, Arc::new(FixtureHost), selection, None).unwrap().is_none());
            }
        }
        assert!(load_if_pinned(file.path(), &digest, Arc::new(FixtureHost), None, None).is_err());
    }

    #[test]
    fn snapshot_hashes_exact_binary_bytes() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let input = b"\x00\xff\r\nabc\x00";
        std::fs::write(file.path(), input).unwrap();
        let (bytes, digest) = read_snapshot(file.path(), input.len()).unwrap();
        assert_eq!(bytes, input);
        assert_eq!(
            digest,
            "2a26772bfcee7be9b43bd9c90e0dc414ac8583a294f0e4e0e8b3487ed1d080fb"
        );
    }

    #[test]
    fn loader_preserves_the_core_limit_and_compile_diagnostic() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let cap = WasmLimits::default().max_component_bytes;
        // Zeros at the cap are malformed rather than oversized.
        file.as_file().set_len(cap as u64).unwrap();
        assert!(matches!(
            load(file.path(), Arc::new(FixtureHost)),
            Err(Error::Diagnostic(diagnostic))
                if diagnostic.code == DiagnosticCode::WasmTrap
                    && diagnostic.phase == DiagnosticPhase::Validation
        ));

        file.as_file().set_len(cap as u64 + 64).unwrap();
        let Err(Error::Limit(limit)) = load(file.path(), Arc::new(FixtureHost)) else {
            panic!("expected Core's byte limit error");
        };
        assert_eq!(limit.kind, LimitKind::WasmBytes);
        assert_eq!(limit.required_bytes, Some(cap + 1));
        assert_eq!(limit.budget_bytes, Some(cap));
    }

    #[test]
    fn loader_propagates_open_errors() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("missing.wasm");
        assert!(matches!(
            load(&path, Arc::new(FixtureHost)),
            Err(Error::Io(source)) if source.kind() == ErrorKind::NotFound
        ));
    }
}
