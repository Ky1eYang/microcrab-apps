//! Client-tool catalog staging, acknowledgement, fork, and registration.
use super::{
    super::{model::*, store::ClientToolWalEntry},
    ClientTools,
    adapter::Adapter,
};
use microcrab_protocol::ToolDefinition;
use microcrab_session::{
    Error,
    runtime::{
        ToolRegistration,
        tool::{Tool, matches_declared_definition},
    },
};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, sync::Arc};

fn definitions_match<'a, I>(entries: &[ClientToolDefinition], external: I) -> bool
where
    I: IntoIterator<Item = &'a ToolDefinition>,
{
    let mut iter = external.into_iter();
    for entry in entries {
        let Some(candidate) = iter.next() else {
            return false;
        };
        if !matches_declared_definition(&entry.definition, candidate) {
            return false;
        }
    }
    iter.next().is_none()
}

impl ClientTools {
    /// Stage a validated catalog without revoking active invocation leases.
    /// A separate acknowledgement follows Directory CAS; interrupted unacknowledged
    /// candidates are retained but cannot become executable on reopen.
    pub async fn stage(
        &self,
        mut definitions: Vec<ClientToolDefinition>,
        epoch: u64,
    ) -> Result<(), Error> {
        definitions.sort_by(|a, b| a.definition.name.cmp(&b.definition.name));
        validate_catalog(&definitions)?;
        let catalog = Catalog {
            epoch,
            digest: digest(&definitions)?,
            definitions,
        };
        let _io = self.io_gate.lock().await;
        let (configured, catalogs) = {
            let state = self.state.lock().await;
            for entry in &catalog.definitions {
                if state
                    .durable
                    .catalogs
                    .iter()
                    .flat_map(|old| &old.definitions)
                    .any(|old| old.definition == entry.definition && old != entry)
                {
                    return Err(invalid(
                        "client tool provider metadata changes require changed frozen definition bytes",
                    ));
                }
            }
            (
                state.durable.configured.clone(),
                state.durable.catalogs.clone(),
            )
        };
        self.store
            .commit_entry_async(ClientToolWalEntry::Catalogs {
                configured,
                staged: Some(catalog.clone()),
                catalogs,
            })
            .await?;
        let mut state = self.state.lock().await;
        state.durable.staged = Some(catalog);
        Ok(())
    }
    pub async fn acknowledge_pending(&self) -> Result<(), Error> {
        let _io = self.io_gate.lock().await;
        let (configured, catalogs) = {
            let state = self.state.lock().await;
            let configured = state
                .durable
                .staged
                .clone()
                .or_else(|| state.durable.configured.clone());
            (configured, state.durable.catalogs.clone())
        };
        self.store
            .commit_entry_async(ClientToolWalEntry::Catalogs {
                configured,
                staged: None,
                catalogs,
            })
            .await?;
        let mut state = self.state.lock().await;
        if let Some(staged) = state.durable.staged.take() {
            state.durable.configured = Some(staged);
        }
        Ok(())
    }
    pub async fn pending_registrations(self: &Arc<Self>) -> Option<Vec<ToolRegistration>> {
        let state = self.state.lock().await;
        state
            .durable
            .configured
            .as_ref()
            .filter(|catalog| {
                state
                    .durable
                    .catalogs
                    .last()
                    .is_none_or(|active| active.digest != catalog.digest)
            })
            .map(|catalog| {
                catalog
                    .definitions
                    .iter()
                    .map(|entry| {
                        ToolRegistration::External(Arc::new(Adapter {
                            entry: entry.clone(),
                            catalog_digest: catalog.digest.clone(),
                            bridge: self.clone(),
                        }))
                    })
                    .collect()
            })
    }
    /// The core's detached catalog candidate certifies the application boundary.
    pub async fn apply_configured(
        &self,
        context: &microcrab_session::context::ContextSnapshot,
    ) -> Result<(), Error> {
        let _io = self.io_gate.lock().await;
        let (catalog, configured, staged, catalogs) = {
            let state = self.state.lock().await;
            let Some(pending) = state.durable.configured.as_ref() else {
                return Ok(());
            };
            if state
                .durable
                .catalogs
                .last()
                .is_some_and(|active| active.digest == pending.digest)
            {
                return Ok(());
            }
            let names: HashSet<_> = state
                .durable
                .catalogs
                .iter()
                .flat_map(|c| &c.definitions)
                .chain(&pending.definitions)
                .map(|d| d.definition.name.as_str())
                .collect();
            let external: Vec<_> = context
                .tools
                .iter()
                .filter(|tool| names.contains(tool.name.as_str()))
                .collect();
            if !definitions_match(&pending.definitions, external) {
                return Ok(());
            }
            let mut catalog = pending.clone();
            catalog.epoch = context
                .epoch
                .checked_add(u64::from(context.pending_epoch))
                .ok_or_else(|| invalid("client tool epoch overflow"))?;
            let mut catalogs = state.durable.catalogs.clone();
            catalogs.push(catalog.clone());
            (
                catalog,
                state.durable.configured.clone(),
                state.durable.staged.clone(),
                catalogs,
            )
        };
        self.store
            .commit_entry_async(ClientToolWalEntry::Catalogs {
                configured,
                staged,
                catalogs,
            })
            .await?;
        let mut state = self.state.lock().await;
        state.durable.catalogs.push(catalog);
        state.invalidate_participant_catalogs();
        // The same executor remains owner of already issued old-catalog calls.
        // A new bind validates the new advertised digest without changing its lease.
        Ok(())
    }

    /// The caller must already hold the Session epoch/lifecycle admission gate.
    /// Idempotence is allowed only for the identical catalog in the same epoch.
    pub async fn register(
        &self,
        definitions: Vec<ClientToolDefinition>,
        epoch: u64,
    ) -> Result<(), Error> {
        self.register_catalog(definitions, epoch, false).await
    }
    /// Fixture helper for retained same-epoch catalog candidates. Production
    /// configuration admission uses stage plus acknowledgement instead.
    #[cfg(test)]
    pub async fn register_pending(
        &self,
        definitions: Vec<ClientToolDefinition>,
        epoch: u64,
    ) -> Result<(), Error> {
        self.register_catalog(definitions, epoch, true).await
    }
    async fn register_catalog(
        &self,
        mut definitions: Vec<ClientToolDefinition>,
        epoch: u64,
        pending: bool,
    ) -> Result<(), Error> {
        definitions.sort_by(|a, b| a.definition.name.cmp(&b.definition.name));
        validate_catalog(&definitions)?;
        let catalog_digest = digest(&definitions)?;
        let _io = self.io_gate.lock().await;
        let (catalog, configured, staged, catalogs) = {
            let state = self.state.lock().await;
            for entry in &definitions {
                if state
                    .durable
                    .catalogs
                    .iter()
                    .flat_map(|catalog| &catalog.definitions)
                    .any(|old| old.definition == entry.definition && old != entry)
                {
                    return Err(invalid(
                        "client tool provider metadata changes require changed frozen definition bytes",
                    ));
                }
            }
            if state
                .durable
                .calls
                .iter()
                .any(|call| call.status.unsettled())
            {
                return Err(invalid("client tool calls are still pending"));
            }
            if let Some(current) = state.durable.catalogs.last() {
                if epoch < current.epoch
                    || (epoch == current.epoch && current.digest != catalog_digest && !pending)
                {
                    return Err(invalid(
                        "client tool catalog changes require a new explicit epoch",
                    ));
                }
                if epoch == current.epoch && current.digest == catalog_digest {
                    return Ok(());
                }
            }
            let catalog = Catalog {
                epoch,
                digest: catalog_digest,
                definitions,
            };
            let mut catalogs = state.durable.catalogs.clone();
            catalogs.push(catalog.clone());
            (
                catalog,
                state.durable.configured.clone(),
                state.durable.staged.clone(),
                catalogs,
            )
        };
        self.store
            .commit_entry_async(ClientToolWalEntry::Catalogs {
                configured,
                staged,
                catalogs,
            })
            .await?;
        let mut state = self.state.lock().await;
        state.durable.catalogs.push(catalog);
        state.invalidate_participant_catalogs();
        // An old socket must explicitly bind to the newly admitted digest.
        state.lease = None;
        self.executor_changes.send_replace(None);
        Ok(())
    }
    /// Reconcile the file candidate against the Journal's committed frozen tools
    /// after a crash or failed epoch admission. Identical frozen definitions have
    /// immutable provider metadata, so pending-epoch checkpoints are unambiguous.
    /// The caller serializes this operation with lifecycle/epoch admission and
    /// must not pass a synthetic pre-initialization empty Context at creation.
    pub async fn reconcile_catalog(&self, tools: &[ToolDefinition]) -> Result<(), Error> {
        let _io = self.io_gate.lock().await;
        let (catalog, configured, staged, catalogs) = {
            let state = self.state.lock().await;
            if state
                .durable
                .calls
                .iter()
                .any(|call| call.status.unsettled())
            {
                return Err(invalid("cannot reconcile a catalog with pending calls"));
            }
            let names: std::collections::BTreeSet<_> = state
                .durable
                .catalogs
                .iter()
                .flat_map(|catalog| {
                    catalog
                        .definitions
                        .iter()
                        .map(|entry| entry.definition.name.as_str())
                })
                .collect();
            let mut external: Vec<_> = tools
                .iter()
                .filter(|definition| names.contains(definition.name.as_str()))
                .cloned()
                .collect();
            external.sort_by(|a, b| a.name.cmp(&b.name));
            let selected = state
                .durable
                .catalogs
                .iter()
                .rev()
                .find(|catalog| definitions_match(&catalog.definitions, &external))
                .cloned();
            let catalog = match selected {
                Some(catalog) => catalog,
                None if external.is_empty() => Catalog {
                    epoch: 0,
                    digest: digest(&[])?,
                    definitions: vec![],
                },
                None => {
                    return Err(invalid(
                        "journal client tool catalog has no retained definition match",
                    ));
                }
            };
            if state.durable.catalogs.last().is_some_and(|current| {
                current.digest == catalog.digest && current.epoch == catalog.epoch
            }) {
                return Ok(());
            }
            let mut catalogs = state.durable.catalogs.clone();
            catalogs.push(catalog.clone());
            (
                catalog,
                state.durable.configured.clone(),
                state.durable.staged.clone(),
                catalogs,
            )
        };
        self.store
            .commit_entry_async(ClientToolWalEntry::Catalogs {
                configured,
                staged,
                catalogs,
            })
            .await?;
        let mut state = self.state.lock().await;
        state.durable.catalogs.push(catalog);
        state.invalidate_participant_catalogs();
        state.lease = None;
        self.executor_changes.send_replace(None);
        Ok(())
    }
    /// Read the exact frozen catalog without moving source selection, leases or calls.
    pub async fn fork_catalog(
        &self,
        tools: &[ToolDefinition],
    ) -> Result<Vec<ClientToolDefinition>, Error> {
        self.catalog_for(tools, true).await
    }
    async fn catalog_for(
        &self,
        tools: &[ToolDefinition],
        require_settled: bool,
    ) -> Result<Vec<ClientToolDefinition>, Error> {
        let state = self.state.lock().await;
        if require_settled
            && state
                .durable
                .calls
                .iter()
                .any(|call| call.status.unsettled())
        {
            return Err(invalid(
                "cannot fork a client tool catalog with pending calls",
            ));
        }
        let names: std::collections::BTreeSet<_> = state
            .durable
            .catalogs
            .iter()
            .flat_map(|catalog| {
                catalog
                    .definitions
                    .iter()
                    .map(|entry| entry.definition.name.as_str())
            })
            .collect();
        let mut external: Vec<_> = tools
            .iter()
            .filter(|definition| names.contains(definition.name.as_str()))
            .collect();
        external.sort_by(|a, b| a.name.cmp(&b.name));
        match state
            .durable
            .catalogs
            .iter()
            .rev()
            .find(|catalog| definitions_match(&catalog.definitions, external.iter().copied()))
        {
            Some(catalog) => Ok(catalog.definitions.clone()),
            None if external.is_empty() => Ok(vec![]),
            None => Err(invalid("frozen client tool catalog is unavailable")),
        }
    }
    /// Resolve retained immutable adapter metadata without moving active selection
    /// or rejecting live calls. The replacement owner handles their cleanup ACK.
    pub async fn registrations_for(
        self: &Arc<Self>,
        tools: &[ToolDefinition],
    ) -> Result<Vec<Arc<dyn Tool>>, Error> {
        let entries = self.catalog_for(tools, false).await?;
        let catalog_digest = digest(&entries)?;
        Ok(entries
            .into_iter()
            .map(|entry| {
                Arc::new(Adapter {
                    entry,
                    catalog_digest: catalog_digest.clone(),
                    bridge: self.clone(),
                }) as Arc<dyn Tool>
            })
            .collect())
    }
    pub async fn registrations(self: &Arc<Self>) -> Vec<ToolRegistration> {
        let state = self.state.lock().await;
        state
            .durable
            .catalogs
            .last()
            .map(|catalog| {
                catalog
                    .definitions
                    .iter()
                    .map(|entry| {
                        ToolRegistration::External(Arc::new(Adapter {
                            entry: entry.clone(),
                            catalog_digest: catalog.digest.clone(),
                            bridge: self.clone(),
                        }))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
}

pub(super) fn digest(definitions: &[ClientToolDefinition]) -> Result<String, Error> {
    Ok(format!(
        "{:x}",
        Sha256::digest(bounded(&definitions, MAX_JSON_BYTES)?)
    ))
}
