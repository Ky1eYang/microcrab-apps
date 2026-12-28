//! Read assembled evidence for an already selected canonical window or preview.
//! Archive offsets are internal. The cache never guards archive IO or an await.
use super::{anchors::Index, query, source_with_storage};
use crate::{
    auth::Principal,
    manager::{Manager, detached::detached_lineage, unavailable},
};
use microcrab_protocol::application::WireError;
use microcrab_storage::display::{DisplayArchive, DisplayBlock, DisplayScope};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::Mutex,
};

const CACHED_SCOPES: usize = 8;
const INDEX_STEP: u64 = 4096;
const BODY_BYTES: usize = 16 * 1024;
const BODY_READS: u64 = 2048;

#[derive(Default)]
pub(in crate::manager) struct Cache(Mutex<VecDeque<(DisplayScope, Option<Index>)>>);

struct Checkout<'a> {
    cache: &'a Cache,
    scope: Option<DisplayScope>,
    index: Option<Index>,
}

impl Checkout<'_> {
    fn publish(mut self, index: Index) {
        if let Some(scope) = self.scope.take() {
            self.cache.put(scope, Some(index));
        }
    }
}

impl Drop for Checkout<'_> {
    fn drop(&mut self) {
        // A failed or unwound indexing task leaves no poisoned in-flight entry.
        if let Some(scope) = self.scope.take() {
            self.cache.put(scope, None);
        }
    }
}

impl Cache {
    fn take(
        &self,
        scope: DisplayScope,
        source: &DisplayArchive,
    ) -> Result<Checkout<'_>, WireError> {
        let mut entries = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let mut evicted = None;
        let index = if let Some((_, entry)) = entries.iter_mut().find(|(key, _)| key == &scope) {
            Some(entry.take().ok_or_else(busy)?)
        } else {
            if entries.len() == CACHED_SCOPES {
                let oldest = entries
                    .iter()
                    .position(|(_, entry)| entry.is_some())
                    .ok_or_else(busy)?;
                evicted = entries.remove(oldest);
            }
            entries.push_back((scope.clone(), None));
            None
        };
        drop(entries);
        drop(evicted);
        let mut lease = Checkout {
            cache: self,
            scope: Some(scope),
            index,
        };
        lease
            .index
            .get_or_insert_with(|| Index::window_index(source));
        Ok(lease)
    }

    fn put(&self, scope: DisplayScope, index: Option<Index>) {
        let mut entries = self.0.lock().unwrap_or_else(|error| error.into_inner());
        entries.retain(|(key, _)| key != &scope);
        if index.is_some() {
            entries.push_back((scope, index));
        }
    }
}

fn busy() -> WireError {
    let mut error = WireError::new("busy", "Display block read is busy");
    error.retryable = true;
    error
}

fn stale() -> WireError {
    WireError::new("stale_history", "The selected display history changed")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    history_lineage: String,
    #[serde(default)]
    message_ids: Vec<String>,
    child_session_id: Option<String>,
    attempt_id: Option<String>,
    failed_operation_id: Option<String>,
    #[serde(default)]
    active_preview: bool,
    cursor: Option<Cursor>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    block_id: String,
    offset: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    record: usize,
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

struct Inherited {
    block: DisplayBlock,
    message: Option<String>,
    records: Vec<u64>,
    total: u64,
    record: usize,
    offset: u64,
    following: Option<Cursor>,
    revision: u64,
}

impl Manager {
    pub(crate) async fn display_blocks(
        &self,
        principal: &Principal,
        id: &str,
        params: Value,
    ) -> Result<Value, WireError> {
        let request: Request = serde_json::from_value(params).map_err(|error| {
            WireError::new(
                "invalid_params",
                format!("Invalid display block request: {error}"),
            )
        })?;
        let child_scope = request.child_session_id.clone();
        let child = child_scope.as_deref();
        if !crate::config::valid_id(id)
            || child.is_some_and(|value| {
                value.len() != 16
                    || !value
                        .bytes()
                        .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
            })
        {
            return Err(unavailable());
        }
        if request.message_ids.len() > 128
            || request.message_ids.iter().any(|id| id.len() > 256)
            || request.attempt_id.as_ref().is_some_and(|id| id.len() > 256)
        {
            return Err(WireError::new(
                "invalid_params",
                "Display block selector is too large",
            ));
        }
        let owner = &principal.owner;
        let record = self
            .directory
            .get(owner, id)
            .await
            .map_err(super::super::safe)?
            .ok_or_else(unavailable)?;
        if !self.project_visible(&record).await {
            return Err(unavailable());
        }
        let permit = self
            .permits
            .session
            .clone()
            .try_acquire_owned()
            .map_err(|_| busy())?;
        let sessions = self.config.data_dir.join("sessions");
        let directory = display_directory(&sessions, id, child);
        let checked_directory = directory.clone();
        let root = id.to_owned();
        let child_id = request.child_session_id.clone();
        tokio::task::spawn_blocking(move || {
            query::check_scope(
                &sessions,
                &root,
                child_id.as_deref(),
                &checked_directory,
                child_id.is_some(),
            )
        })
        .await
        .map_err(|_| super::error("Display scope worker ended"))??;
        let (lineage, active_attempt) = self
            .display_window_scope(owner, id, child, &directory)
            .await?;
        if lineage != request.history_lineage {
            return Err(stale());
        }
        let failure = match request.failed_operation_id.as_deref() {
            Some(operation) if child.is_none() => {
                super::super::commands::operation_id(operation)?;
                let receipt = self
                    .directory
                    .get_operation(owner, operation)
                    .await
                    .map_err(super::super::safe)?
                    .filter(|receipt| {
                        receipt.session_id == id
                            && matches!(receipt.status.as_str(), "failed" | "cancelled")
                    })
                    .ok_or_else(unavailable)?;
                let output = &receipt.result.as_ref().ok_or_else(unavailable)?["partial_output"]["display_ref"];
                Some((
                    output["attempt_id"]
                        .as_str()
                        .ok_or_else(unavailable)?
                        .to_owned(),
                    output["high_water"].as_u64().ok_or_else(unavailable)?,
                ))
            }
            Some(_) => return Err(unavailable()),
            None => None,
        };
        let selected_attempt = request
            .attempt_id
            .clone()
            .or_else(|| request.active_preview.then_some(active_attempt).flatten());
        let scope = DisplayScope::new(owner, id, child.unwrap_or(id));
        let archive = source_with_storage(&self.storage, owner, id, &scope.session);
        let cache = self.display_windows.clone();
        let ((mut result, inherited), _permit) = {
            let archive = &archive;
            let high = archive
                .revision()
                .await
                .map_err(super::super::safe)?
                .unwrap_or(0);
            let res = if high == 0 {
                Ok((
                    json!({"history_lineage": request.history_lineage, "coverage":"available", "blocks": [], "next_cursor": null}),
                    None,
                ))
            } else {
                let mut lease = cache.take(scope, archive)?;
                let mut index = lease.index.take().ok_or_else(busy)?;
                let indexed = index.graph().high_water;
                if high < indexed {
                    return Err(stale());
                }
                let target = high.min(indexed.saturating_add(INDEX_STEP));
                if let Err(reason) = index.refresh_at(archive, target).await {
                    tracing::debug!(cause = %microcrab_protocol::diagnostic::sanitize(&reason, 256), "Display block index unavailable");
                    return Err(super::error(
                        "The selected display block index could not be read",
                    ));
                }
                let result = if target < high {
                    Ok((
                        json!({"history_lineage": request.history_lineage, "coverage":"preparing", "blocks": [], "next_cursor": null}),
                        None,
                    ))
                } else {
                    project(
                        archive,
                        &index,
                        &request,
                        selected_attempt.as_deref(),
                        failure.as_ref().map(|(id, high)| (id.as_str(), *high)),
                    )
                    .await
                };
                lease.publish(index);
                result
            };
            (res?, permit)
        };
        if let Some(inherited) = inherited {
            self.read_inherited_display(owner, archive, inherited, &mut result)
                .await?;
        }
        let current_record = self
            .directory
            .get(owner, id)
            .await
            .map_err(super::super::safe)?
            .ok_or_else(unavailable)?;
        if !self.project_visible(&current_record).await
            || current_record.project_id != record.project_id
            || current_record.project_root != record.project_root
            || self
                .display_window_scope(owner, id, child, &directory)
                .await?
                .0
                != lineage
        {
            return Err(stale());
        }
        Ok(result)
    }

    async fn read_inherited_display(
        &self,
        owner: &str,
        source: DisplayArchive,
        read: Inherited,
        response: &mut Value,
    ) -> Result<(), WireError> {
        let mut rows = Vec::with_capacity(read.records.len());
        let mut sorted = read.records.clone();
        sorted.sort_unstable();
        let wanted: std::collections::HashSet<u64> = read.records.iter().copied().collect();
        let mut fetched: std::collections::HashMap<u64, microcrab_storage::display::ArchiveRecord> =
            std::collections::HashMap::with_capacity(read.records.len());
        let mut pos = 0;
        while pos < sorted.len() {
            let start = sorted[pos];
            let mut end_pos = pos;
            while end_pos + 1 < sorted.len() {
                let next = sorted[end_pos + 1];
                if next.saturating_sub(start) + 1 > 128 || next.saturating_sub(sorted[end_pos]) > 64
                {
                    break;
                }
                end_pos += 1;
            }
            let upper = sorted[end_pos];
            let mut after = start - 1;
            while after < upper {
                let page = source
                    .query(after, Some(upper), 128)
                    .await
                    .map_err(super::super::safe)?
                    .ok_or_else(stale)?;
                if page.records.is_empty() {
                    break;
                }
                for row in page.records {
                    after = row.sequence;
                    if wanted.contains(&row.sequence) {
                        fetched.insert(row.sequence, row);
                    }
                }
                if page.next_cursor.is_none() {
                    break;
                }
            }
            pos = end_pos + 1;
        }
        for sequence in &read.records {
            rows.push(fetched.remove(sequence).ok_or_else(stale)?);
        }
        let originals = query::resolve_fork_records_batch(self, owner, rows).await?;
        let mut text = String::new();
        let mut stamp = Value::Null;
        let mut record = read.record;
        for original in originals {
            let offset = read.offset + text.len() as u64;
            let start = original.event["display_block"]["content_offset"]
                .as_u64()
                .ok_or_else(stale)?;
            if start > offset {
                return Err(stale());
            }
            let chunk = fragment(&read.block, &original.event)?;
            let skipped = usize::try_from(offset - start).map_err(|_| stale())?;
            let chunk = chunk.get(skipped..).ok_or_else(stale)?;
            let mut length = chunk.len().min(BODY_BYTES - text.len());
            while !chunk.is_char_boundary(length) {
                length -= 1;
            }
            if stamp.is_null() {
                stamp = preview_stamp(&original.event);
            }
            text.push_str(&chunk[..length]);
            if length < chunk.len() {
                break;
            }
            record += 1;
            if BODY_BYTES - text.len() < 4 {
                break;
            }
        }
        let offset = read.offset + text.len() as u64;
        if text.is_empty() || offset > read.total {
            return Err(stale());
        }
        let next = if offset == read.total {
            read.following
        } else {
            Some(Cursor {
                block_id: read.block.block_id.clone(),
                offset,
                record,
            })
        };
        response["blocks"] = json!([{"block":read.block,"message_id":read.message,"offset":read.offset,
            "total_bytes":read.total,"text":text,"revision":read.revision,"stamp":stamp}]);
        response["next_cursor"] = json!(next);
        Ok(())
    }

    async fn display_window_scope(
        &self,
        owner: &str,
        id: &str,
        child: Option<&str>,
        directory: &Path,
    ) -> Result<(String, Option<String>), WireError> {
        if let Some(child) = child {
            let point = self.child_checkpoint(directory, child).await?;
            if let Some(point) = &point
                && let Some(selection) = self.child_selection(owner, id, child, point).await?
            {
                return Ok((selection.lineage, None));
            }
            return Ok((
                format!(
                    "child:{}:{}:{}",
                    self.instance,
                    child,
                    point
                        .as_ref()
                        .map_or("empty", |point| point.cursor.checkpoint_id.as_str())
                ),
                None,
            ));
        }
        let slot = self
            .registry
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(id)
            .cloned();
        if let Some(slot) = slot {
            let active = slot.active.lock().await.clone();
            if let Some(active) = active {
                let (lineage, attempt) = active.hub.display_read_scope();
                return Ok((lineage.ok_or_else(stale)?, attempt));
            }
        }
        let cursor = self
            .inspect_detached_cursor(id)
            .await
            .map_err(super::super::safe)?;
        Ok((detached_lineage(&self.instance, cursor.as_ref()), None))
    }
}

fn display_directory(sessions: &Path, id: &str, child: Option<&str>) -> PathBuf {
    let parent = sessions.join(id);
    match child {
        Some(child) => parent.join("subsessions").join(child),
        None => parent,
    }
}

async fn project(
    archive: &DisplayArchive,
    index: &Index,
    request: &Request,
    preview: Option<&str>,
    failed: Option<(&str, u64)>,
) -> Result<(Value, Option<Inherited>), WireError> {
    let (selected, evidence) = index
        .window_blocks(&request.message_ids, preview, failed)
        .map_err(|_| stale())?;
    let from = request.cursor.as_ref().map_or(Ok(0), |cursor| {
        selected
            .iter()
            .position(|(block, _)| block.block_id == cursor.block_id)
            .ok_or_else(stale)
    })?;
    let mut blocks = Vec::new();
    let mut remaining_bytes = BODY_BYTES;
    let mut reads = 0;
    let mut next_cursor = None;
    let mut inherited = None;
    let high = index.graph().high_water;
    let mut coverage = "available";
    for (position, (block, message)) in selected.iter().enumerate().skip(from) {
        let mut offsets = index.window_content(&block.block_id);
        if let Some((_, high)) =
            failed.filter(|(attempt, _)| *attempt == block.attempt_id && message.is_none())
        {
            offsets = &offsets[..offsets.partition_point(|(sequence, _)| *sequence <= high)];
        }
        let start = if position == from {
            request.cursor.as_ref().map_or(0, |cursor| cursor.offset)
        } else {
            0
        };
        if offsets.is_empty() {
            let (total, records) = index.window_inherited(&block.block_id);
            if total > start && !records.is_empty() {
                let record = request
                    .cursor
                    .as_ref()
                    .filter(|cursor| cursor.block_id == block.block_id)
                    .map_or(0, |cursor| cursor.record);
                if !blocks.is_empty() {
                    next_cursor = Some(Cursor {
                        block_id: block.block_id.clone(),
                        offset: start,
                        record,
                    });
                } else {
                    let records = records
                        .get(record..)
                        .ok_or_else(stale)?
                        .iter()
                        .copied()
                        .take(32)
                        .collect();
                    let following = selected.get(position + 1).map(|(block, _)| Cursor {
                        block_id: block.block_id.clone(),
                        offset: 0,
                        record: 0,
                    });
                    inherited = Some(Inherited {
                        block: block.clone(),
                        message: message.clone(),
                        records,
                        total,
                        record,
                        offset: start,
                        following,
                        revision: high,
                    });
                }
                break;
            }
            coverage = "unavailable";
            continue;
        }
        if remaining_bytes < 4 || blocks.len() == 64 || reads >= BODY_READS {
            next_cursor = Some(Cursor {
                block_id: block.block_id.clone(),
                offset: start,
                record: 0,
            });
            break;
        }
        let mut body = String::new();
        let mut stamp = Value::Null;
        let mut end = start;
        let mut record_index = offsets.partition_point(|(_, end)| *end <= start);
        let count = offsets.len();
        let last = offsets.last().map_or(0, |(_, end)| *end);
        if start > last {
            return Err(stale());
        }
        while record_index < count && reads < BODY_READS && remaining_bytes - body.len() >= 4 {
            let previous_index = record_index;
            let previous_end = end;
            let record_end = (record_index + 128).min(count) - 1;
            let first = offsets[record_index].0;
            let upper = offsets[record_end]
                .0
                .min(first.saturating_add(127.min(BODY_READS - reads - 1)));
            let page = archive
                .query(first - 1, Some(upper), 128)
                .await
                .map_err(super::super::safe)?
                .ok_or_else(stale)?;
            for row in page.records {
                if row.sequence != offsets[record_index].0 {
                    continue;
                }
                let event = &row.event;
                let fragment = fragment(block, event)?;
                let start_in_fragment = event["display_block"]["content_offset"]
                    .as_u64()
                    .ok_or_else(stale)?;
                let removed =
                    usize::try_from(end.saturating_sub(start_in_fragment)).map_err(|_| stale())?;
                let fragment = fragment.get(removed..).ok_or_else(stale)?;
                let mut length = fragment.len().min(remaining_bytes - body.len());
                while !fragment.is_char_boundary(length) {
                    length -= 1;
                }
                if stamp.is_null() {
                    stamp = preview_stamp(event);
                }
                body.push_str(&fragment[..length]);
                end += length as u64;
                if length != fragment.len() {
                    break;
                }
                record_index += 1;
                if record_index == count {
                    break;
                }
            }
            reads += upper - first + 1;
            if record_index == previous_index {
                if end == previous_end {
                    return Err(stale());
                }
                break;
            }
        }
        remaining_bytes -= body.len();
        blocks.push(
            json!({"block":block,"message_id":message,"offset":start,"total_bytes":last,
            "text":body,"revision":high,"stamp":stamp}),
        );
        if end < last {
            next_cursor = Some(Cursor {
                block_id: block.block_id.clone(),
                offset: end,
                record: 0,
            });
            break;
        }
    }
    Ok((
        json!({"history_lineage":request.history_lineage,"coverage":coverage,
        "blocks":blocks,"next_cursor":next_cursor,
        "messages":request.cursor.is_none().then_some(evidence)}),
        inherited,
    ))
}

fn preview_stamp(event: &Value) -> Value {
    json!({"call_id":event["call_id"], "operation_id":event["operation_id"],
        "epoch":event["epoch"], "turn":event["turn"], "round":event["round"],
        "tool_name":event["name"], "tool_id":event["id"]})
}

fn fragment<'a>(block: &DisplayBlock, event: &'a Value) -> Result<&'a str, WireError> {
    if event["display_block"]["block_id"] != block.block_id {
        return Err(stale());
    }
    let field = if block.block_type == "tool_call" {
        "arguments"
    } else {
        "text"
    };
    event[field].as_str().ok_or_else(stale)
}
