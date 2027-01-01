//! Client-owned immutable conversation flavor, bound to the complete Core grant.
//! Both file and SQLite deployments already keep execution identities on disk.
use crate::storage::domain::execution::{ConversationBinding, ConversationGrant};
use microcrab_session::Error;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HostFlavor {
    #[serde(rename = "chat_only")]
    RetiredChatOnly,
    BrowserSandbox,
    AndroidSandbox,
}
impl HostFlavor {
    pub(crate) fn is_retired(self) -> bool {
        matches!(self, Self::RetiredChatOnly)
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pin {
    grant: ConversationGrant,
    host_flavor: HostFlavor,
}
pub(super) struct Flavors {
    root: PathBuf,
    pins: Mutex<HashMap<String, Pin>>,
}
impl Flavors {
    pub(super) fn open(data: &Path) -> Result<Self, Error> {
        let root = data.join("conversation-flavors");
        let mut pins = HashMap::new();
        if root.try_exists()? {
            directory(&root)?;
            for entry in std::fs::read_dir(&root)? {
                let path = entry?.path();
                if path.extension().is_some_and(|ext| ext == "json") {
                    let pin: Pin = read(&path)?;
                    uuid::Uuid::parse_str(&pin.grant.conversation_id)
                        .map_err(|_| Error::config("invalid conversation flavor identity"))?;
                    if path.file_stem().and_then(|v| v.to_str())
                        != Some(pin.grant.conversation_id.as_str())
                    {
                        return Err(Error::config("invalid conversation flavor pin"));
                    }
                    pins.insert(pin.grant.conversation_id.clone(), pin);
                }
            }
        }
        // Only a grant paired with positive browser execution evidence is
        // accepted without a sidecar. Retired /chat bindings stay inert, and
        // grants lacking positive evidence are never inferred as Sandbox.
        let execution = data.join("execution");
        if execution.try_exists()? {
            directory(&execution)?;
            for entry in std::fs::read_dir(&execution)? {
                let path = entry?.path();
                if path
                    .file_name()
                    .and_then(|v| v.to_str())
                    .is_some_and(|v| v.starts_with("conversation-grant-") && v.ends_with(".json"))
                {
                    let grant: ConversationGrant = read(&path)?;
                    if let Some(pin) = pins.get(&grant.conversation_id) {
                        if pin.grant != grant {
                            return Err(Error::config("conversation flavor grant differs"));
                        }
                    } else {
                        let key = microcrab_storage::history::content_hash(&(
                            "conversation",
                            grant.conversation_id.as_str(),
                        ))?;
                        let binding_path = execution.join(format!("conversation-{key}.json"));
                        if binding_path.try_exists()? {
                            let binding: ConversationBinding = read(&binding_path)?;
                            if binding.workspace_root == "/chat" {
                                pins.insert(
                                    grant.conversation_id.clone(),
                                    Pin {
                                        grant,
                                        host_flavor: HostFlavor::RetiredChatOnly,
                                    },
                                );
                            } else if binding.workspace_root == "/workspace"
                                && binding.conversation_id == grant.conversation_id
                                && binding.owner == grant.owner
                                && binding.host_id == grant.browser_id
                                && binding.workspace_id == grant.workspace_id
                            {
                                pins.insert(
                                    grant.conversation_id.clone(),
                                    Pin {
                                        grant,
                                        host_flavor: HostFlavor::BrowserSandbox,
                                    },
                                );
                            }
                        }
                    }
                }
            }
        }
        Ok(Self {
            root,
            pins: Mutex::new(pins),
        })
    }
    pub(super) async fn open_with_pins(
        data: &Path,
        pins_store: &crate::storage::orchestrator::execution::AppExecutionPins,
    ) -> Result<Self, Error> {
        let flavors = Self::open(data)?;
        let grants = pins_store.conversation_grants().await?;
        for grant in grants {
            let existing = flavors
                .pins
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&grant.conversation_id)
                .map(|pin| pin.grant == grant);
            if let Some(matches) = existing {
                if !matches {
                    return Err(Error::config("conversation flavor grant differs"));
                }
            } else if let Some(binding) = pins_store.conversation(&grant.conversation_id).await? {
                let host_flavor = if binding.workspace_root == "/chat" {
                    Some(HostFlavor::RetiredChatOnly)
                } else if binding.workspace_root == "/workspace"
                    && binding.conversation_id == grant.conversation_id
                    && binding.owner == grant.owner
                    && binding.host_id == grant.browser_id
                    && binding.workspace_id == grant.workspace_id
                {
                    Some(HostFlavor::BrowserSandbox)
                } else {
                    None
                };
                if let Some(host_flavor) = host_flavor {
                    flavors
                        .pins
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(grant.conversation_id.clone(), Pin { grant, host_flavor });
                }
            }
        }
        Ok(flavors)
    }
    pub(super) fn get(&self, owner: &str, id: &str) -> Option<HostFlavor> {
        self.pins
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .filter(|p| p.grant.owner == owner)
            .map(|p| p.host_flavor)
    }
    pub(super) fn resolve(&self, grant: &ConversationGrant) -> Result<HostFlavor, Error> {
        let path = self.root.join(format!("{}.json", grant.conversation_id));
        if path.try_exists()? {
            let pin: Pin = read(&path)?;
            if pin.grant != *grant {
                return Err(Error::config("conversation flavor grant differs"));
            }
            let flavor = pin.host_flavor;
            self.pins
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(grant.conversation_id.clone(), pin);
            return Ok(flavor);
        }
        if let Some(pin) = self
            .pins
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&grant.conversation_id)
            .cloned()
        {
            if pin.grant != *grant {
                return Err(Error::config("conversation flavor grant differs"));
            }
            return Ok(pin.host_flavor);
        }
        Err(Error::config(
            "conversation execution identity lacks positive flavor evidence",
        ))
    }
    /// Reuse a staged grant after a crash between flavor and Core grant
    /// publication, retaining the original binding ID instead of creating a new one.
    pub(super) fn grant(&self, id: &str) -> Option<ConversationGrant> {
        self.pins
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .map(|p| p.grant.clone())
    }
    /// Caller holds Manager's identity gate. Atomic complete-byte publication
    /// never replaces a pin, including across processes. No IO lock crosses await.
    pub(super) fn pin(
        &self,
        grant: ConversationGrant,
        host_flavor: HostFlavor,
    ) -> Result<(), Error> {
        if host_flavor.is_retired() {
            return Err(Error::config("Chat Only conversation flavor is retired"));
        }
        uuid::Uuid::parse_str(&grant.conversation_id)
            .map_err(|_| Error::config("invalid conversation identity"))?;
        let value = Pin { grant, host_flavor };
        let id = &value.grant.conversation_id;
        let mut pins = self.pins.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(old) = pins.get(id)
            && old != &value
        {
            return Err(Error::config("conversation flavor is immutable"));
        }
        std::fs::create_dir_all(&self.root)?;
        directory(&self.root)?;
        let target = self.root.join(format!("{id}.json"));
        let staging = self.root.join(format!("pending-{}", uuid::Uuid::new_v4()));
        let mut file = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&staging)?;
        let written = (|| -> Result<(), Error> {
            file.write_all(&serde_json::to_vec(&value)?)?;
            file.sync_all()?;
            Ok(())
        })();
        drop(file);
        if let Err(error) = written {
            std::fs::remove_file(&staging)?;
            return Err(error);
        }
        let published = std::fs::hard_link(&staging, &target);
        std::fs::remove_file(staging)?;
        match published {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let current = read::<Pin>(&target)?;
                if current != value {
                    pins.insert(id.clone(), current);
                    return Err(Error::config("conversation flavor is immutable"));
                }
            }
            Err(e) => return Err(e.into()),
        }
        pins.insert(id.clone(), value);
        Ok(())
    }
}
fn directory(path: &Path) -> Result<(), Error> {
    let meta = std::fs::symlink_metadata(path)?;
    if microcrab_app_bootstrap::fs::is_symlink_or_reparse(&meta) || !meta.is_dir() {
        return Err(Error::config("invalid conversation identity directory"));
    }
    Ok(())
}
fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, Error> {
    let meta = std::fs::symlink_metadata(path)?;
    if microcrab_app_bootstrap::fs::is_symlink_or_reparse(&meta) || !meta.is_file() {
        return Err(Error::config("invalid conversation identity file"));
    }
    let mut bytes = vec![];
    std::fs::File::open(path)?
        .take(128 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 128 * 1024 {
        return Err(Error::config("conversation flavor exceeds budget"));
    }
    Ok(serde_json::from_slice(&bytes)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn grant() -> ConversationGrant {
        ConversationGrant {
            conversation_id: uuid::Uuid::new_v4().to_string(),
            browser_id: uuid::Uuid::new_v4().to_string(),
            workspace_id: uuid::Uuid::new_v4().to_string(),
            owner: "owner".into(),
            backend_id: "backend".into(),
            binding_id: "binding".into(),
        }
    }
    #[test]
    fn published_flavor_sidecars_preserve_the_grant_and_wire_names() {
        let root = tempfile::tempdir().unwrap();
        let store = Flavors::open(root.path()).unwrap();
        let sandbox = grant();
        store
            .pin(sandbox.clone(), HostFlavor::BrowserSandbox)
            .unwrap();
        assert!(store.pin(grant(), HostFlavor::RetiredChatOnly).is_err());
        let sidecar = root
            .path()
            .join("conversation-flavors")
            .join(format!("{}.json", sandbox.conversation_id));
        let bytes = std::fs::read(sidecar).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
            serde_json::json!({
                "grant": {
                    "conversation_id": sandbox.conversation_id,
                    "browser_id": sandbox.browser_id,
                    "workspace_id": sandbox.workspace_id,
                    "owner": sandbox.owner,
                    "backend_id": sandbox.backend_id,
                    "binding_id": sandbox.binding_id,
                },
                "host_flavor": "browser_sandbox",
            }),
        );
        let reopened = Flavors::open(root.path()).unwrap();
        assert_eq!(
            reopened.grant(&sandbox.conversation_id),
            Some(sandbox.clone())
        );
        assert_eq!(
            reopened.get(&sandbox.owner, &sandbox.conversation_id),
            Some(HostFlavor::BrowserSandbox),
        );
    }

    #[test]
    fn staged_retired_and_sandbox_sidecars_survive_restart_immutably() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("conversation-flavors");
        std::fs::create_dir_all(&dir).unwrap();
        let retired = grant();
        std::fs::write(
            dir.join(format!("{}.json", retired.conversation_id)),
            serde_json::to_vec(&serde_json::json!({
                "grant": retired,
                "host_flavor": "chat_only",
            }))
            .unwrap(),
        )
        .unwrap();
        let store = Flavors::open(root.path()).unwrap();
        let sandbox = grant();
        store
            .pin(sandbox.clone(), HostFlavor::BrowserSandbox)
            .unwrap();
        let restarted = Flavors::open(root.path()).unwrap();
        assert_eq!(
            restarted.grant(&retired.conversation_id),
            Some(retired.clone())
        );
        assert_eq!(
            restarted.get("owner", &retired.conversation_id),
            Some(HostFlavor::RetiredChatOnly)
        );
        assert!(
            restarted
                .pin(retired.clone(), HostFlavor::BrowserSandbox)
                .is_err()
        );
        assert_eq!(
            restarted.get("owner", &sandbox.conversation_id),
            Some(HostFlavor::BrowserSandbox)
        );
        let mut changed = sandbox.clone();
        changed.workspace_id = uuid::Uuid::new_v4().to_string();
        assert!(restarted.pin(changed, HostFlavor::BrowserSandbox).is_err());
        let mut changed = sandbox.clone();
        changed.owner = "other".into();
        assert!(restarted.pin(changed, HostFlavor::BrowserSandbox).is_err());
        assert_eq!(restarted.get("other", &sandbox.conversation_id), None);
        restarted.pin(sandbox, HostFlavor::BrowserSandbox).unwrap();
    }
    #[test]
    fn independent_writers_publish_one_complete_immutable_winner() {
        let root = tempfile::tempdir().unwrap();
        let a = Flavors::open(root.path()).unwrap();
        let b = Flavors::open(root.path()).unwrap();
        let grant_a = grant();
        let mut grant_b = grant_a.clone();
        grant_b.workspace_id = uuid::Uuid::new_v4().to_string();
        let gate = std::sync::Arc::new(std::sync::Barrier::new(2));
        let other_gate = gate.clone();
        let first = std::thread::spawn(move || {
            gate.wait();
            a.pin(grant_a, HostFlavor::BrowserSandbox)
        });
        let second = std::thread::spawn(move || {
            other_gate.wait();
            b.pin(grant_b, HostFlavor::BrowserSandbox)
        });
        let outcomes = [
            first.join().unwrap().is_ok(),
            second.join().unwrap().is_ok(),
        ];
        assert_eq!(outcomes.into_iter().filter(|won| *won).count(), 1);
        let reopened = Flavors::open(root.path()).unwrap();
        assert_eq!(reopened.pins.lock().unwrap().len(), 1);
        assert!(
            std::fs::read_dir(root.path().join("conversation-flavors"))
                .unwrap()
                .all(|entry| entry
                    .unwrap()
                    .path()
                    .extension()
                    .is_some_and(|ext| ext == "json"))
        );
    }
    #[cfg(feature = "storage-sqlite")]
    #[tokio::test]
    async fn sidecarless_grants_require_positive_browser_evidence() {
        let root = tempfile::tempdir().unwrap();
        let db = crate::storage::app::AppStorage::open_sqlite(
            root.path().join("pins.sqlite"),
            "pins",
            65536,
        )
        .unwrap();
        let pins = crate::storage::orchestrator::execution::AppExecutionPins::new(db);
        let sandbox = grant();
        pins.pin_conversation_grant(sandbox.clone()).await.unwrap();
        pins.pin_conversation(ConversationBinding {
            conversation_id: sandbox.conversation_id.clone(),
            owner: sandbox.owner.clone(),
            host_id: sandbox.browser_id.clone(),
            workspace_id: sandbox.workspace_id.clone(),
            workspace_root: "/workspace".into(),
            descriptor_digest: "a".repeat(64),
        })
        .await
        .unwrap();
        let retired = grant();
        pins.pin_conversation_grant(retired.clone()).await.unwrap();
        pins.pin_conversation(ConversationBinding {
            conversation_id: retired.conversation_id.clone(),
            owner: retired.owner.clone(),
            host_id: retired.browser_id.clone(),
            workspace_id: retired.workspace_id.clone(),
            workspace_root: "/chat".into(),
            descriptor_digest: "b".repeat(64),
        })
        .await
        .unwrap();
        let orphan = grant();
        pins.pin_conversation_grant(orphan.clone()).await.unwrap();
        let store = Flavors::open_with_pins(root.path(), &pins).await.unwrap();
        assert_eq!(
            store.get("owner", &sandbox.conversation_id),
            Some(HostFlavor::BrowserSandbox)
        );
        assert_eq!(store.resolve(&sandbox).unwrap(), HostFlavor::BrowserSandbox);
        assert_eq!(
            store.get("owner", &retired.conversation_id),
            Some(HostFlavor::RetiredChatOnly)
        );
        assert_eq!(
            store.resolve(&retired).unwrap(),
            HostFlavor::RetiredChatOnly
        );
        assert_eq!(store.get("owner", &orphan.conversation_id), None);
        assert!(store.resolve(&orphan).is_err());
        assert_eq!(store.get("owner", "unrelated-projectless-session"), None);
    }
    #[test]
    fn android_sandbox_pins_reload_immutably_and_rejects_cross_flavor_overwrite() {
        let root = tempfile::tempdir().unwrap();
        let store = Flavors::open(root.path()).unwrap();
        let android = grant();
        store
            .pin(android.clone(), HostFlavor::AndroidSandbox)
            .unwrap();
        let sidecar = root
            .path()
            .join("conversation-flavors")
            .join(format!("{}.json", android.conversation_id));
        let bytes = std::fs::read(sidecar).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["host_flavor"],
            "android_sandbox",
        );
        let restarted = Flavors::open(root.path()).unwrap();
        assert_eq!(
            restarted.get(&android.owner, &android.conversation_id),
            Some(HostFlavor::AndroidSandbox)
        );
        assert_eq!(
            restarted.resolve(&android).unwrap(),
            HostFlavor::AndroidSandbox
        );
        assert!(
            restarted
                .pin(android.clone(), HostFlavor::BrowserSandbox)
                .is_err()
        );
        assert!(
            restarted
                .pin(android.clone(), HostFlavor::RetiredChatOnly)
                .is_err()
        );
        restarted
            .pin(android.clone(), HostFlavor::AndroidSandbox)
            .unwrap();
    }
}
