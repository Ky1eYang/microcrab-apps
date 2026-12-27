//! Offline schema-2 candidate. Trust the repository pins, never hashes supplied
//! solely by the prepared directory. Each immutable tier can be fetched independently.
use super::*;

const PINS: &str = include_str!("../../../../../crates/hosts/browser/split/pins.json");
const BRIDGE: &[u8] = include_bytes!("../../../../../crates/hosts/browser/split/shell.mjs");
const BOOT: &[u8] = include_bytes!("../../../../../crates/hosts/browser/split/python.mjs");
const PY_WORKER: &[u8] = include_bytes!("../../../../../crates/hosts/browser/split/python-worker.mjs");
const WORKER: &[u8] = include_bytes!("../../../../../crates/hosts/browser/split/shell-worker.mjs");
const REALM: &[u8] = include_bytes!("../../../../../crates/hosts/browser/browser/realm.html");

fn matches_pin(actual: &str, hash: &Value) -> bool {
    let valid = |s: &str| {
        s.len() == 64
            && s.bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    };
    match hash {
        Value::String(s) => valid(s) && s == actual,
        Value::Array(list) => {
            !list.is_empty()
                && list.iter().all(|v| v.as_str().is_some_and(valid))
                && list.iter().any(|v| v.as_str() == Some(actual))
        }
        _ => false,
    }
}

fn pinned(dir: &Path, name: &str, hash: &Value) -> Result<Vec<u8>> {
    safe_relative(name)?;
    reject_symlink_path(dir, name)?;
    let bytes = fs::read(dir.join(name))?;
    if bytes.is_empty() || !matches_pin(&digest(&bytes), hash) {
        return Err(format!("SHA-256 mismatch for split asset {name}").into());
    }
    Ok(bytes)
}

fn validate_shell(bytes: &[u8]) -> Result<()> {
    Validator::new().validate_all(bytes)?;
    let mut imports = Vec::new();
    let mut exports = BTreeMap::new();
    for payload in Parser::new(0).parse_all(bytes) {
        match payload? {
            Payload::ImportSection(section) => {
                for item in section.into_imports() {
                    let item = item?;
                    if !matches!(item.ty, wasmparser::TypeRef::Func(_)) {
                        return Err("shell can import only broker.invoke".into());
                    }
                    imports.push((item.module, item.name));
                }
            }
            Payload::ExportSection(section) => {
                for item in section {
                    let item = item?;
                    exports.insert(item.name, item.kind);
                }
            }
            _ => {}
        }
    }
    if imports != [("broker", "invoke")] || exports.get("memory") != Some(&ExternalKind::Memory) {
        return Err("shell requires one broker.invoke import and exported memory".into());
    }
    for name in [
        "stack",
        "stack_size",
        "input",
        "output",
        "run",
        "directory",
        "asyncify_get_state",
        "asyncify_start_unwind",
        "asyncify_stop_unwind",
        "asyncify_start_rewind",
        "asyncify_stop_rewind",
    ] {
        if exports.get(name) != Some(&ExternalKind::Func) {
            return Err(format!("shell missing function {name}").into());
        }
    }
    Ok(())
}

pub(super) fn prepare(dir: &Path, pins: &Value) -> Result<Artifact> {
    if pins != &serde_json::from_str::<Value>(PINS)? {
        return Err("schema 2 assets differ from reviewed browser resource pins".into());
    }
    let python = pins["python"]
        .as_object()
        .ok_or("missing Python selection")?;
    let mut names = BTreeSet::new();
    inventory(dir, "", &mut names)?;
    let mut expected: BTreeSet<_> = python.keys().cloned().collect();
    expected.extend(["shell.wasm".into(), "browser-host-assets.json".into()]);
    if names != expected {
        return Err(format!(
            "split asset inventory differs: missing {:?}, unexpected {:?}",
            expected.difference(&names).collect::<Vec<_>>(),
            names.difference(&expected).take(10).collect::<Vec<_>>()
        )
        .into());
    }
    let shell = pinned(dir, "shell.wasm", &pins["shell"])?;
    validate_shell(&shell)?;
    let mut files = BTreeMap::new();
    for (name, hash) in python {
        files.insert(format!("pyodide/{name}"), pinned(dir, name, hash)?);
    }
    // The stock lock has a development metadata label. The entire stock tuple
    // is pinned above, independently of the legacy combined distribution.
    let lock: Value = serde_json::from_slice(&files["pyodide/pyodide-lock.json"])?;
    if lock["info"]
        != json!({"abi_version":"2025_0","arch":"wasm32","platform":"emscripten_4_0_9",
        "python":"3.13.2","version":pins["lock_metadata_version"]})
    {
        return Err("stock Python ABI or lock metadata differs".into());
    }
    validate_lock(
        &files,
        pins["lock_metadata_version"]
            .as_str()
            .ok_or("missing lock version")?,
    )?;
    let mut features = WasmFeatures::default();
    features.set(WasmFeatures::LEGACY_EXCEPTIONS, true);
    Validator::new_with_features(features).validate_all(&files["pyodide/pyodide.asm.wasm"])?;
    files.insert("pyodide/python.mjs".into(), BOOT.to_vec());
    files.insert("pyodide/python-worker.mjs".into(), PY_WORKER.to_vec());
    files.insert("light/shell.mjs".into(), BRIDGE.to_vec());
    files.insert("light/shell.wasm".into(), shell);
    files.insert("light/shell-worker.mjs".into(), WORKER.to_vec());
    files.insert("light/realm.html".into(), REALM.to_vec());
    let mut tiers = BTreeMap::new();
    for (tier, prefix) in [("light", "light/"), ("python", "pyodide/")] {
        let records: Vec<_> = files
            .iter()
            .filter(|(p, _)| p.starts_with(prefix))
            .map(|(path, data)| json!({"path":path,"sha256":digest(data),"size":data.len()}))
            .collect();
        let manifest = canonical_bytes(&json!({"schema":2,"tier":tier,"files":records}))?;
        tiers.insert(tier, digest(&manifest));
        files.insert(format!("{tier}.json"), manifest);
    }
    let hash = digest(&canonical_bytes(&json!(tiers))?);
    let manifest =
        canonical_bytes(&json!({"schema":2,"kind":"browser-host","hash":hash,"tiers":tiers}))?;
    Ok(Artifact {
        split: true,
        files,
        hash,
        manifest,
    })
}
