//! Fork correspondence is certified at the actual immutable Context copy. Equal
//! text, hashes, rounds and provider request bodies never select a source row.
use super::*;
use microcrab_session::context::ContextSnapshot;

pub(in crate::manager::display) fn remap_selected(
    selected: &Selected,
    source_id: &str,
    target_id: &str,
    context: &ContextSnapshot,
) -> Result<Value, String> {
    remap(selected, source_id, target_id, context)
}

pub(super) fn remap(
    selected: &Selected,
    source_id: &str,
    target_id: &str,
    context: &ContextSnapshot,
) -> Result<Value, String> {
    let source =
        super::super::super::view::messages(context.items.to_vec(), context.epoch, source_id);
    let target =
        super::super::super::view::messages(context.items.to_vec(), context.epoch, target_id);
    let ordinals: Vec<_> = context
        .items
        .iter()
        .enumerate()
        .filter_map(|(index, item)| (!matches!(item, ContentItem::State(_))).then_some(index))
        .collect();
    if source.len() != target.len() || source.len() != ordinals.len() {
        return Err("fork Context projection changed item correspondence".into());
    }
    let mut mappings = Vec::new();
    for ((source, mut message), ordinal) in source.into_iter().zip(target).zip(ordinals) {
        let native = source["id"]
            .as_str()
            .ok_or("fork source DTO has no native id")?;
        let Some(source_id) = selected.canonical.get(native) else {
            // Historical archives without admission certificates stay unknown.
            // A missing source identity is never filled from matching bodies.
            continue;
        };
        let blocks = selected
            .placements
            .get(native)
            .ok_or("fork source certificate has no selected placement")?;
        if blocks.is_empty() {
            return Err("fork source certificate placement empty".into());
        }
        message["canonical_source_id"] = json!(source_id);
        if message["role"] == "assistant"
            && let Some(completion) = selected.completions.get(source_id)
            && completion.native == native
        {
            message["response_completed_at_ms"] = json!(completion.ms);
        }
        mappings.push(json!({
            "context_item_index":ordinal,"context_epoch":context.epoch,
            "canonical_source_id":source_id,"source_canonical_message_id":native,
            "canonical_message_id":message["id"],"producer_block_ids":blocks,
            "message":message,
        }));
    }
    Ok(
        json!({"phase":"display_fork_remap","source_session_id":source_id,
        "target_session_id":target_id,"context_epoch":context.epoch,"mappings":mappings}),
    )
}
