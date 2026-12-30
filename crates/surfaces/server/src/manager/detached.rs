//! History inspection never assembles an agent or touches a remote workspace.
use super::{Manager, hub::Hub, safe, view};
use crate::storage::domain::SessionRecord;
use crate::storage::recovery::ProjectionRevision;
use microcrab_protocol::application::WireError;
use microcrab_session::{Error, Journal};
use microcrab_storage::CreatorJournal;
use serde_json::{Value, json};
use std::sync::Arc;

/// Bound both the number of views and the uncompressed logical serialized size of each
/// resident cold projection. Uncompressed bytes keep the 8-entry LRU fast for hot
/// `inspect_message_page` reads without per-read decompression; cold disk bytes are
/// already compressed by Storage v3.
const DORMANT_VIEWS: usize = 8;
const DORMANT_NODE_BYTES: usize = 16 * 1024 * 1024;

/// Zero-allocation compact JSON byte-budget counter aborting immediately on overflow.
fn fits_dormant_budget(recover: &Option<microcrab_session::Recover>, messages: &[Value]) -> bool {
    budget_check(&(recover, messages), DORMANT_NODE_BYTES)
}

fn budget_check(value: &impl serde::Serialize, max_bytes: usize) -> bool {
    value.serialize(&mut BudgetCounter(max_bytes)).is_ok()
}

#[derive(Debug)]
struct BudgetExceeded;
impl std::fmt::Display for BudgetExceeded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("dormant budget exceeded")
    }
}
impl std::error::Error for BudgetExceeded {}
impl serde::ser::Error for BudgetExceeded {
    fn custom<T: std::fmt::Display>(_msg: T) -> Self {
        Self
    }
}

struct BudgetCounter(usize);
impl BudgetCounter {
    #[inline]
    fn spend(&mut self, n: usize) -> Result<(), BudgetExceeded> {
        self.0 = self.0.checked_sub(n).ok_or(BudgetExceeded)?;
        Ok(())
    }
    #[inline]
    fn spend_str(&mut self, s: &str) -> Result<(), BudgetExceeded> {
        self.spend(2)?;
        for &b in s.as_bytes() {
            let cost = match b {
                b'"' | b'\\' | 0x08 | b'\t' | b'\n' | 0x0c | b'\r' => 2,
                0x00..=0x1f => 6,
                _ => 1,
            };
            self.spend(cost)?;
        }
        Ok(())
    }
    #[inline]
    fn spend_u64(&mut self, mut v: u64) -> Result<(), BudgetExceeded> {
        let mut digits = 1usize;
        while v >= 10 {
            v /= 10;
            digits += 1;
        }
        self.spend(digits)
    }
    #[inline]
    fn spend_i64(&mut self, v: i64) -> Result<(), BudgetExceeded> {
        if v < 0 {
            self.spend(1)?;
        }
        self.spend_u64(v.unsigned_abs())
    }
    #[inline]
    fn spend_u128(&mut self, mut v: u128) -> Result<(), BudgetExceeded> {
        let mut digits = 1usize;
        while v >= 10 {
            v /= 10;
            digits += 1;
        }
        self.spend(digits)
    }
    #[inline]
    fn spend_i128(&mut self, v: i128) -> Result<(), BudgetExceeded> {
        if v < 0 {
            self.spend(1)?;
        }
        self.spend_u128(v.unsigned_abs())
    }
}

struct DisplayCounter<'a>(&'a mut BudgetCounter);
impl std::fmt::Write for DisplayCounter<'_> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        for &b in s.as_bytes() {
            let cost = match b {
                b'"' | b'\\' | 0x08 | b'\t' | b'\n' | 0x0c | b'\r' => 2,
                0x00..=0x1f => 6,
                _ => 1,
            };
            self.0.spend(cost).map_err(|_| std::fmt::Error)?;
        }
        Ok(())
    }
}

struct KeyCounter<'a>(&'a mut BudgetCounter);
impl serde::Serializer for KeyCounter<'_> {
    type Ok = ();
    type Error = BudgetExceeded;
    type SerializeSeq = serde::ser::Impossible<(), BudgetExceeded>;
    type SerializeTuple = serde::ser::Impossible<(), BudgetExceeded>;
    type SerializeTupleStruct = serde::ser::Impossible<(), BudgetExceeded>;
    type SerializeTupleVariant = serde::ser::Impossible<(), BudgetExceeded>;
    type SerializeMap = serde::ser::Impossible<(), BudgetExceeded>;
    type SerializeStruct = serde::ser::Impossible<(), BudgetExceeded>;
    type SerializeStructVariant = serde::ser::Impossible<(), BudgetExceeded>;

    fn serialize_bool(self, v: bool) -> Result<(), BudgetExceeded> {
        self.0.spend(if v { 6 } else { 7 })
    }
    fn serialize_i8(self, v: i8) -> Result<(), BudgetExceeded> {
        self.serialize_i64(v as i64)
    }
    fn serialize_i16(self, v: i16) -> Result<(), BudgetExceeded> {
        self.serialize_i64(v as i64)
    }
    fn serialize_i32(self, v: i32) -> Result<(), BudgetExceeded> {
        self.serialize_i64(v as i64)
    }
    fn serialize_i64(self, v: i64) -> Result<(), BudgetExceeded> {
        self.0.spend(1)?;
        self.0.spend_i64(v)?;
        self.0.spend(1)
    }
    fn serialize_i128(self, v: i128) -> Result<(), BudgetExceeded> {
        self.0.spend(1)?;
        self.0.spend_i128(v)?;
        self.0.spend(1)
    }
    fn serialize_u8(self, v: u8) -> Result<(), BudgetExceeded> {
        self.serialize_u64(v as u64)
    }
    fn serialize_u16(self, v: u16) -> Result<(), BudgetExceeded> {
        self.serialize_u64(v as u64)
    }
    fn serialize_u32(self, v: u32) -> Result<(), BudgetExceeded> {
        self.serialize_u64(v as u64)
    }
    fn serialize_u64(self, v: u64) -> Result<(), BudgetExceeded> {
        self.0.spend(1)?;
        self.0.spend_u64(v)?;
        self.0.spend(1)
    }
    fn serialize_u128(self, v: u128) -> Result<(), BudgetExceeded> {
        self.0.spend(1)?;
        self.0.spend_u128(v)?;
        self.0.spend(1)
    }
    fn serialize_f32(self, v: f32) -> Result<(), BudgetExceeded> {
        if !v.is_finite() {
            return Err(BudgetExceeded);
        }
        self.0.spend(1)?;
        serde::Serializer::serialize_f32(&mut *self.0, v)?;
        self.0.spend(1)
    }
    fn serialize_f64(self, v: f64) -> Result<(), BudgetExceeded> {
        if !v.is_finite() {
            return Err(BudgetExceeded);
        }
        self.0.spend(1)?;
        serde::Serializer::serialize_f64(&mut *self.0, v)?;
        self.0.spend(1)
    }
    fn serialize_char(self, v: char) -> Result<(), BudgetExceeded> {
        let mut b = [0u8; 4];
        self.0.spend_str(v.encode_utf8(&mut b))
    }
    fn serialize_str(self, v: &str) -> Result<(), BudgetExceeded> {
        self.0.spend_str(v)
    }
    fn serialize_bytes(self, _: &[u8]) -> Result<(), BudgetExceeded> {
        Err(BudgetExceeded)
    }
    fn serialize_none(self) -> Result<(), BudgetExceeded> {
        Err(BudgetExceeded)
    }
    fn serialize_some<T: ?Sized + serde::Serialize>(self, value: &T) -> Result<(), BudgetExceeded> {
        value.serialize(self)
    }
    fn serialize_unit(self) -> Result<(), BudgetExceeded> {
        Err(BudgetExceeded)
    }
    fn serialize_unit_struct(self, _: &'static str) -> Result<(), BudgetExceeded> {
        Err(BudgetExceeded)
    }
    fn serialize_unit_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
    ) -> Result<(), BudgetExceeded> {
        self.0.spend_str(variant)
    }
    fn serialize_newtype_struct<T: ?Sized + serde::Serialize>(
        self,
        _: &'static str,
        value: &T,
    ) -> Result<(), BudgetExceeded> {
        value.serialize(self)
    }
    fn serialize_newtype_variant<T: ?Sized + serde::Serialize>(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: &T,
    ) -> Result<(), BudgetExceeded> {
        Err(BudgetExceeded)
    }
    fn serialize_seq(self, _: Option<usize>) -> Result<Self::SerializeSeq, BudgetExceeded> {
        Err(BudgetExceeded)
    }
    fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple, BudgetExceeded> {
        Err(BudgetExceeded)
    }
    fn serialize_tuple_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleStruct, BudgetExceeded> {
        Err(BudgetExceeded)
    }
    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleVariant, BudgetExceeded> {
        Err(BudgetExceeded)
    }
    fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, BudgetExceeded> {
        Err(BudgetExceeded)
    }
    fn serialize_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStruct, BudgetExceeded> {
        Err(BudgetExceeded)
    }
    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStructVariant, BudgetExceeded> {
        Err(BudgetExceeded)
    }
    fn collect_str<T: ?Sized + std::fmt::Display>(self, value: &T) -> Result<(), BudgetExceeded> {
        use std::fmt::Write;
        self.0.spend(1)?;
        write!(DisplayCounter(self.0), "{value}").map_err(|_| BudgetExceeded)?;
        self.0.spend(1)
    }
}

struct SeqCounter<'a> {
    counter: &'a mut BudgetCounter,
    first: bool,
}
impl serde::ser::SerializeSeq for SeqCounter<'_> {
    type Ok = ();
    type Error = BudgetExceeded;
    fn serialize_element<T: ?Sized + serde::Serialize>(
        &mut self,
        value: &T,
    ) -> Result<(), BudgetExceeded> {
        if !self.first {
            self.counter.spend(1)?;
        }
        self.first = false;
        value.serialize(&mut *self.counter)
    }
    fn end(self) -> Result<(), BudgetExceeded> {
        self.counter.spend(1)
    }
}
impl serde::ser::SerializeTuple for SeqCounter<'_> {
    type Ok = ();
    type Error = BudgetExceeded;
    fn serialize_element<T: ?Sized + serde::Serialize>(
        &mut self,
        value: &T,
    ) -> Result<(), BudgetExceeded> {
        serde::ser::SerializeSeq::serialize_element(self, value)
    }
    fn end(self) -> Result<(), BudgetExceeded> {
        serde::ser::SerializeSeq::end(self)
    }
}
impl serde::ser::SerializeTupleStruct for SeqCounter<'_> {
    type Ok = ();
    type Error = BudgetExceeded;
    fn serialize_field<T: ?Sized + serde::Serialize>(
        &mut self,
        value: &T,
    ) -> Result<(), BudgetExceeded> {
        serde::ser::SerializeSeq::serialize_element(self, value)
    }
    fn end(self) -> Result<(), BudgetExceeded> {
        serde::ser::SerializeSeq::end(self)
    }
}
impl serde::ser::SerializeTupleVariant for SeqCounter<'_> {
    type Ok = ();
    type Error = BudgetExceeded;
    fn serialize_field<T: ?Sized + serde::Serialize>(
        &mut self,
        value: &T,
    ) -> Result<(), BudgetExceeded> {
        serde::ser::SerializeSeq::serialize_element(self, value)
    }
    fn end(self) -> Result<(), BudgetExceeded> {
        self.counter.spend(2)
    }
}

struct MapCounter<'a> {
    counter: &'a mut BudgetCounter,
    first: bool,
    extra_close: usize,
}
impl serde::ser::SerializeMap for MapCounter<'_> {
    type Ok = ();
    type Error = BudgetExceeded;
    fn serialize_key<T: ?Sized + serde::Serialize>(
        &mut self,
        key: &T,
    ) -> Result<(), BudgetExceeded> {
        if !self.first {
            self.counter.spend(1)?;
        }
        self.first = false;
        key.serialize(KeyCounter(&mut *self.counter))
    }
    fn serialize_value<T: ?Sized + serde::Serialize>(
        &mut self,
        value: &T,
    ) -> Result<(), BudgetExceeded> {
        self.counter.spend(1)?;
        value.serialize(&mut *self.counter)
    }
    fn end(self) -> Result<(), BudgetExceeded> {
        self.counter.spend(1 + self.extra_close)
    }
}
impl serde::ser::SerializeStruct for MapCounter<'_> {
    type Ok = ();
    type Error = BudgetExceeded;
    fn serialize_field<T: ?Sized + serde::Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), BudgetExceeded> {
        if !self.first {
            self.counter.spend(1)?;
        }
        self.first = false;
        self.counter.spend_str(key)?;
        self.counter.spend(1)?;
        value.serialize(&mut *self.counter)
    }
    fn end(self) -> Result<(), BudgetExceeded> {
        self.counter.spend(1 + self.extra_close)
    }
}
impl serde::ser::SerializeStructVariant for MapCounter<'_> {
    type Ok = ();
    type Error = BudgetExceeded;
    fn serialize_field<T: ?Sized + serde::Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), BudgetExceeded> {
        serde::ser::SerializeStruct::serialize_field(self, key, value)
    }
    fn end(self) -> Result<(), BudgetExceeded> {
        self.counter.spend(1 + self.extra_close)
    }
}

impl<'a> serde::Serializer for &'a mut BudgetCounter {
    type Ok = ();
    type Error = BudgetExceeded;
    type SerializeSeq = SeqCounter<'a>;
    type SerializeTuple = SeqCounter<'a>;
    type SerializeTupleStruct = SeqCounter<'a>;
    type SerializeTupleVariant = SeqCounter<'a>;
    type SerializeMap = MapCounter<'a>;
    type SerializeStruct = MapCounter<'a>;
    type SerializeStructVariant = MapCounter<'a>;

    fn serialize_bool(self, v: bool) -> Result<(), BudgetExceeded> {
        self.spend(if v { 4 } else { 5 })
    }
    fn serialize_i8(self, v: i8) -> Result<(), BudgetExceeded> {
        self.spend_i64(v as i64)
    }
    fn serialize_i16(self, v: i16) -> Result<(), BudgetExceeded> {
        self.spend_i64(v as i64)
    }
    fn serialize_i32(self, v: i32) -> Result<(), BudgetExceeded> {
        self.spend_i64(v as i64)
    }
    fn serialize_i64(self, v: i64) -> Result<(), BudgetExceeded> {
        self.spend_i64(v)
    }
    fn serialize_i128(self, v: i128) -> Result<(), BudgetExceeded> {
        self.spend_i128(v)
    }
    fn serialize_u8(self, v: u8) -> Result<(), BudgetExceeded> {
        self.spend_u64(v as u64)
    }
    fn serialize_u16(self, v: u16) -> Result<(), BudgetExceeded> {
        self.spend_u64(v as u64)
    }
    fn serialize_u32(self, v: u32) -> Result<(), BudgetExceeded> {
        self.spend_u64(v as u64)
    }
    fn serialize_u64(self, v: u64) -> Result<(), BudgetExceeded> {
        self.spend_u64(v)
    }
    fn serialize_u128(self, v: u128) -> Result<(), BudgetExceeded> {
        self.spend_u128(v)
    }
    fn serialize_f32(self, v: f32) -> Result<(), BudgetExceeded> {
        if !v.is_finite() {
            return self.spend(4);
        }
        let mut buf = [0u8; 32];
        let mut cursor = std::io::Cursor::new(&mut buf[..]);
        serde_json::to_writer(&mut cursor, &v).map_err(|_| BudgetExceeded)?;
        self.spend(cursor.position() as usize)
    }
    fn serialize_f64(self, v: f64) -> Result<(), BudgetExceeded> {
        if !v.is_finite() {
            return self.spend(4);
        }
        let mut buf = [0u8; 32];
        let mut cursor = std::io::Cursor::new(&mut buf[..]);
        serde_json::to_writer(&mut cursor, &v).map_err(|_| BudgetExceeded)?;
        self.spend(cursor.position() as usize)
    }
    fn serialize_char(self, v: char) -> Result<(), BudgetExceeded> {
        let mut b = [0u8; 4];
        self.spend_str(v.encode_utf8(&mut b))
    }
    fn serialize_str(self, v: &str) -> Result<(), BudgetExceeded> {
        self.spend_str(v)
    }
    fn serialize_bytes(self, v: &[u8]) -> Result<(), BudgetExceeded> {
        self.spend(1)?;
        for (i, &b) in v.iter().enumerate() {
            if i > 0 {
                self.spend(1)?;
            }
            self.spend_u64(b as u64)?;
        }
        self.spend(1)
    }
    fn serialize_none(self) -> Result<(), BudgetExceeded> {
        self.spend(4)
    }
    fn serialize_some<T: ?Sized + serde::Serialize>(self, value: &T) -> Result<(), BudgetExceeded> {
        value.serialize(self)
    }
    fn serialize_unit(self) -> Result<(), BudgetExceeded> {
        self.spend(4)
    }
    fn serialize_unit_struct(self, _: &'static str) -> Result<(), BudgetExceeded> {
        self.spend(4)
    }
    fn serialize_unit_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
    ) -> Result<(), BudgetExceeded> {
        self.spend_str(variant)
    }
    fn serialize_newtype_struct<T: ?Sized + serde::Serialize>(
        self,
        _: &'static str,
        value: &T,
    ) -> Result<(), BudgetExceeded> {
        value.serialize(self)
    }
    fn serialize_newtype_variant<T: ?Sized + serde::Serialize>(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<(), BudgetExceeded> {
        self.spend(1)?;
        self.spend_str(variant)?;
        self.spend(1)?;
        value.serialize(&mut *self)?;
        self.spend(1)
    }
    fn serialize_seq(self, _: Option<usize>) -> Result<Self::SerializeSeq, BudgetExceeded> {
        self.spend(1)?;
        Ok(SeqCounter {
            counter: self,
            first: true,
        })
    }
    fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple, BudgetExceeded> {
        self.spend(1)?;
        Ok(SeqCounter {
            counter: self,
            first: true,
        })
    }
    fn serialize_tuple_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleStruct, BudgetExceeded> {
        self.spend(1)?;
        Ok(SeqCounter {
            counter: self,
            first: true,
        })
    }
    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleVariant, BudgetExceeded> {
        self.spend(1)?;
        self.spend_str(variant)?;
        self.spend(2)?;
        Ok(SeqCounter {
            counter: self,
            first: true,
        })
    }
    fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, BudgetExceeded> {
        self.spend(1)?;
        Ok(MapCounter {
            counter: self,
            first: true,
            extra_close: 0,
        })
    }
    fn serialize_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStruct, BudgetExceeded> {
        self.spend(1)?;
        Ok(MapCounter {
            counter: self,
            first: true,
            extra_close: 0,
        })
    }
    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStructVariant, BudgetExceeded> {
        self.spend(1)?;
        self.spend_str(variant)?;
        self.spend(2)?;
        Ok(MapCounter {
            counter: self,
            first: true,
            extra_close: 1,
        })
    }
    fn collect_str<T: ?Sized + std::fmt::Display>(self, value: &T) -> Result<(), BudgetExceeded> {
        use std::fmt::Write;
        self.spend(1)?;
        write!(DisplayCounter(self), "{value}").map_err(|_| BudgetExceeded)?;
        self.spend(1)
    }
}

/// Cached only when the same owner-scoped revision surrounds the cold restore.
#[derive(Default)]
pub(super) struct Dormant {
    session_id: String,
    revision: Option<ProjectionRevision>,
    recover: Option<microcrab_session::Recover>,
    history: Option<microcrab_storage::JournalCursor>,
    travel_failure: Option<microcrab_session::runtime::journal::TravelFailureRecord>,
    model_selection: Option<microcrab_storage::ModelSelection>,
    request_head: Option<String>,
    measurement: Option<microcrab_session::context::ContextMeasurement>,
    messages: Vec<Value>,
    historical_heads: Vec<(u64, Option<String>)>,
    page_error: Option<Value>,
    history_available: std::sync::OnceLock<microcrab_storage::history::HistoryAvailable>,
}
/// History page identity for a non-active Session, based on the published head.
pub(super) fn detached_lineage(
    instance: &impl std::fmt::Display,
    history: Option<&microcrab_storage::JournalCursor>,
) -> String {
    format!(
        "detached:{}:{}",
        instance,
        history.map_or("empty", |cursor| cursor.checkpoint_id.as_str())
    )
}

impl Dormant {
    fn lineage(&self, instance: &impl std::fmt::Display) -> String {
        detached_lineage(instance, self.history.as_ref())
    }
    fn display(&self) -> view::DisplayMessages {
        view::DisplayMessages {
            messages: self.messages.clone(),
            historical_heads: self.historical_heads.clone(),
            legacy_completions: Default::default(),
            projection_error: self.page_error.clone(),
        }
    }
}

impl Manager {
    #[cfg(test)]
    pub(super) async fn inspect_messages(
        &self,
        record: &SessionRecord,
    ) -> Result<Vec<Value>, WireError> {
        let _journal_open = self.journal_open_gate(&record.id).lock_owned().await;
        Ok(self.inspect_message_source(record).await?.0.messages)
    }
    pub(super) async fn inspect_message_page(
        &self,
        record: &SessionRecord,
        params: &super::commands::Messages,
    ) -> Result<Value, WireError> {
        let journal_open = self.journal_open_gate(&record.id).lock_owned().await;
        let slot = self
            .registry
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&record.id)
            .cloned();
        if let Some(slot) = slot {
            let active = slot.active.lock().await.clone();
            if let Some(managed) = active {
                // The expensive projection has its own lineage/Context witness.
                // Do not hold the activation gate or Slot::active during its IO.
                drop(journal_open);
                let page = view::live_message_page(&managed, &record.id, params).await?;
                let current = self
                    .registry
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .get(&record.id)
                    .cloned();
                if current.is_none_or(|current| !Arc::ptr_eq(&slot, &current))
                    || slot
                        .active
                        .lock()
                        .await
                        .as_ref()
                        .is_none_or(|current| !Arc::ptr_eq(&managed, current))
                {
                    return Err(WireError::new(
                        "stale_history",
                        "The Session runtime changed while reading history",
                    ));
                }
                return Ok(page);
            }
        }
        drop(journal_open);
        let (display, lineage, epoch, head) = self.dormant_message_source(record, false).await?;
        let items = display.messages;
        let mut page = view::message_page(
            items.clone(),
            &lineage,
            epoch,
            params.before_cursor,
            params.limit.unwrap_or(64),
            params.lineage.as_deref(),
            params.before_message_id.as_deref(),
            params.after_message_id.as_deref(),
        )?;
        if let Some(page_items) = page["items"].as_array_mut() {
            super::statistics::Statistics::new(
                &self.config,
                self.storage.clone(),
                &record.owner,
                &record.id,
            )
            .message_usage(
                head.clone(),
                &items,
                page_items,
                &display.legacy_completions,
            )
            .await;
        }
        super::statistics::Statistics::new(
            &self.config,
            self.storage.clone(),
            &record.owner,
            &record.id,
        )
        .turn_usage(
            head,
            &display.historical_heads,
            &items,
            &mut page["history_view"],
        )
        .await;
        let active = self
            .registry
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&record.id)
            .cloned();
        if let Some(slot) = active
            && slot.active.lock().await.is_some()
        {
            return Err(WireError::new(
                "stale_history",
                "The Session activated while reading history",
            ));
        }
        if record.pending_resolution.is_some() {
            let current = self.record(&record.owner, &record.id).await?;
            if current.pending_resolution != record.pending_resolution {
                return Err(WireError::new(
                    "stale_history",
                    "Session opened while reading history",
                ));
            }
        }
        let cursor = self
            .inspect_detached_cursor(&record.id)
            .await
            .map_err(safe)?;
        if lineage != detached_lineage(&self.instance, cursor.as_ref())
            || !self.project_visible(record).await
        {
            return Err(WireError::new(
                "stale_history",
                "The selected Session history changed while reading the page",
            ));
        }
        Ok(page)
    }
    pub(super) async fn inspect_message_source(
        &self,
        record: &SessionRecord,
    ) -> Result<(view::DisplayMessages, String, u64, Option<String>), WireError> {
        let slot = self
            .registry
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&record.id)
            .cloned();
        struct PendingAttachGuard(Arc<super::Slot>);
        impl Drop for PendingAttachGuard {
            fn drop(&mut self) {
                self.0
                    .pending_attaches
                    .fetch_sub(1, std::sync::atomic::Ordering::Release);
            }
        }
        let (active, _attach_guard) = match slot {
            Some(slot) => {
                let guard = slot.active.lock().await;
                let attach = guard.as_ref().map(|_| {
                    slot.pending_attaches
                        .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                    PendingAttachGuard(slot.clone())
                });
                (guard.clone(), attach)
            }
            None => (None, None),
        };
        if let Some(managed) = active.as_ref() {
            let capture = view::coherent_messages(managed, &record.id)
                .await
                .map_err(safe)?;
            return Ok((
                capture.display,
                capture.journal.lineage,
                capture.epoch,
                capture.request_head,
            ));
        }
        self.dormant_message_source(record, true).await
    }

    async fn dormant_message_source(
        &self,
        record: &SessionRecord,
        annotate: bool,
    ) -> Result<(view::DisplayMessages, String, u64, Option<String>), WireError> {
        let dormant = self.dormant(record, false).await.map_err(safe)?;
        let lineage = dormant.lineage(&self.instance);
        let epoch = dormant
            .recover
            .as_ref()
            .map_or(0, |recover| recover.state.epoch_id);
        let mut display = dormant.display();
        if annotate {
            display.legacy_completions = self
                .annotate_detached_display(record, &mut display.messages)
                .await;
        }
        let request_head = dormant.request_head.clone();
        let bridge = self.client_tools(&record.id).await.map_err(safe)?;
        view::link_client_results(&bridge, &record.id, &mut display.messages).await;
        Ok((display, lineage, epoch, request_head))
    }
    async fn annotate_detached_display(
        &self,
        record: &SessionRecord,
        messages: &mut [Value],
    ) -> super::display::anchors::LegacyCompletions {
        if messages.is_empty() {
            return Default::default();
        }
        let source = super::display::source_with_storage(
            &self.storage,
            &record.owner,
            &record.id,
            &record.id,
        );
        match super::display::anchors::annotate_messages(source, messages).await {
            Ok(evidence) => evidence,
            Err(cause) => {
                tracing::debug!(error = %cause, "dormant canonical display identity unavailable");
                Default::default()
            }
        }
    }
    async fn dormant_revision(
        &self,
        record: &SessionRecord,
    ) -> Result<Option<ProjectionRevision>, Error> {
        use crate::storage::orchestrator::map_store_error;
        let owner =
            microcrab_storage::ir::OwnerScope::new(&record.owner).map_err(map_store_error)?;
        self.storage
            .backend()
            .projection_revision(&owner, &record.id)
            .await
            .map_err(map_store_error)
    }
    /// Drop a session's resident projection and cached caller vault key (deletion, privacy).
    pub(super) fn forget_dormant(&self, id: &str) {
        self.dormant_views
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .retain(|entry| entry.session_id != id);
        self.purge_caller_vault_key_by_session(id);
    }
    /// One bounded revision read validates a resident projection on warm attaches.
    /// With `history`, undo/redo availability is resolved too. Callers own
    /// journal-open admission and have already excluded an active runtime.
    pub(super) async fn dormant(
        &self,
        record: &SessionRecord,
        history: bool,
    ) -> Result<Arc<Dormant>, Error> {
        Box::pin(self.dormant_inner(record, history)).await
    }

    async fn dormant_inner(
        &self,
        record: &SessionRecord,
        history: bool,
    ) -> Result<Arc<Dormant>, Error> {
        // A crash between the first Journal commit and directory publication
        // leaves a real head. Only synthesize an empty view when it is absent.
        if record.pending_resolution.is_some()
            && self.inspect_detached_cursor(&record.id).await?.is_none()
        {
            return Ok(Arc::new(Dormant {
                session_id: record.id.clone(),
                model_selection: record.model_selection.clone(),
                ..Default::default()
            }));
        }
        let revision = self.dormant_revision(record).await?;
        let cached = revision.as_ref().and_then(|revision| {
            let mut views = self
                .dormant_views
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let index = views.iter().position(|entry| {
                entry.session_id == record.id && entry.revision.as_ref() == Some(revision)
            })?;
            let entry = views.remove(index)?;
            views.push_front(entry.clone());
            Some(entry)
        });
        if let Some(entry) = cached.as_ref()
            && (!history || entry.history_available.get().is_some())
        {
            return Ok(entry.clone());
        }
        let (journal, recover) = self.inspect_journal(record).await?;
        let opened = self.dormant_revision(record).await?;
        let entry =
            match cached {
                Some(entry) if opened.is_some() && entry.revision == opened => entry,
                _ => {
                    let history_cursor = journal.cursor().await;
                    let travel_failure = journal.travel_failure().await?;
                    let request_head = journal
                        .history_anchor()
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .request_head
                        .clone();
                    // Measurement and display projection both walk the whole
                    // Context; run measurement on a blocking worker meanwhile.
                    let measuring = recover.as_ref().map(|recover| {
                        let context = recover.context.clone();
                        tokio::task::spawn_blocking(move || {
                            microcrab_session::context::Context::from_snapshot(context)
                                .and_then(|context| context.measure())
                        })
                    });
                    let display = match recover.as_ref() {
                        Some(recover) => {
                            view::display_messages(
                                &journal,
                                recover.context.compaction.as_ref(),
                                recover.context.items.to_vec(),
                                recover.state.epoch_id,
                                &record.id,
                            )
                            .await?
                        }
                        None => view::DisplayMessages::default(),
                    };
                    let measurement =
                        match measuring {
                            Some(measuring) => Some(measuring.await.map_err(|_| {
                                Error::protocol("context measurement worker failed")
                            })??),
                            None => None,
                        };
                    let resident = opened.is_some()
                        && opened == revision
                        && opened.as_ref().zip(history_cursor.as_ref()).is_some_and(
                            |(key, cursor)| key.selected.to_hex() == cursor.checkpoint_id,
                        )
                        && fits_dormant_budget(&recover, &display.messages);
                    Arc::new(Dormant {
                        session_id: record.id.clone(),
                        revision: if resident { opened } else { None },
                        recover,
                        history: history_cursor,
                        travel_failure,
                        model_selection: journal.model_selection().await,
                        request_head,
                        measurement,
                        messages: display.messages,
                        historical_heads: display.historical_heads,
                        page_error: display.projection_error,
                        history_available: std::sync::OnceLock::new(),
                    })
                }
            };
        if history && entry.history_available.get().is_none() {
            let available = journal.history_available().await;
            journal.close().await?;
            let _ = entry.history_available.set(available?);
        } else {
            journal.close().await?;
        }
        if entry.revision.is_some() {
            let mut views = self
                .dormant_views
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            views.retain(|resident| resident.session_id != record.id);
            views.push_front(entry.clone());
            views.truncate(DORMANT_VIEWS);
        }
        Ok(entry)
    }
    /// After a session goes dormant, project it in the background so the next
    /// attach answers from the cache; availability follows the lazy probe.
    pub(super) fn warm_dormant(&self, record: SessionRecord) {
        let Some(manager) = self.self_ref.upgrade() else {
            return;
        };
        let _ = self.track(async move {
            let _journal_open = manager.journal_open_gate(&record.id).lock_owned().await;
            let slot = manager
                .registry
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .get(&record.id)
                .cloned();
            if let Some(slot) = slot
                && slot.active.lock().await.is_some()
            {
                return;
            }
            if let Err(error) = manager.dormant(&record, false).await {
                tracing::debug!(reason=%microcrab_protocol::diagnostic::describe(&error,2048), "dormant projection warm-up failed");
            }
        });
    }
    /// Test-only owner-scoped full inspection (the retired `session.get`).
    #[cfg(test)]
    pub(crate) async fn inspect_owned(&self, owner: &str, id: &str) -> Result<Value, WireError> {
        let record = self.record(owner, id).await?;
        self.inspect(&record).await
    }
    pub(super) async fn inspect(&self, record: &SessionRecord) -> Result<Value, WireError> {
        let _journal_open = self.journal_open_gate(&record.id).lock_owned().await;
        self.inspect_locked(record).await
    }
    /// A failed first resolution can change retry eligibility or consume the
    /// revision without publishing a runtime to refresh existing subscribers.
    pub(super) async fn publish_pending_failure(&self, record: &SessionRecord) {
        let _gate = self.journal_open_gate(&record.id).lock_owned().await;
        let hub = self
            .read_hubs
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&record.id)
            .and_then(std::sync::Weak::upgrade);
        let Some(hub) = hub else {
            return;
        };
        match self.inspect_view(record, true).await {
            Ok(snapshot) => {
                hub.replace(snapshot);
            }
            Err(error) => {
                tracing::warn!(code = %error.code, "Unable to publish pending Agent failure")
            }
        }
    }
    /// Caller owns journal-open admission through inspection and any read-Hub
    /// publication. A subscription must not recursively acquire the same gate.
    async fn inspect_locked(&self, record: &SessionRecord) -> Result<Value, WireError> {
        self.inspect_view(record, false).await
    }
    /// With `lazy_history`, a dormant view reports `history_available: null`;
    /// the attach path probes navigation metadata after the
    /// subscription is already answered.
    async fn inspect_view(
        &self,
        record: &SessionRecord,
        lazy_history: bool,
    ) -> Result<Value, WireError> {
        Box::pin(self.inspect_view_inner(record, lazy_history)).await
    }

    async fn inspect_view_inner(
        &self,
        record: &SessionRecord,
        lazy_history: bool,
    ) -> Result<Value, WireError> {
        // Archive owns journal-open admission through cleanup and publication.
        // A read may have captured its record before waiting for that owner;
        // reload only after the fence so reconciliation observes the settled fact.
        let current = self.record(&record.owner, &record.id).await?;
        let record = &current;
        let slot = self
            .registry
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&record.id)
            .cloned();
        // Release Slot.active before the O(history) refresh; the journal gate
        // still excludes activation, archive and deletion for this session.
        let active = match slot {
            Some(slot) => slot.active.lock().await.clone(),
            None => None,
        };
        {
            if let Some(managed) = active.as_ref() {
                let mut snapshot = self.refresh(managed).await.map_err(safe)?;
                snapshot["host_connected"] =
                    json!(self.embedded || self.record_host(record).await.is_ok());
                return Ok(snapshot);
            }
        }
        // Journal projection, pins, client tools, operation receipts and display
        // metadata are independent reads; answer from whichever is slowest.
        let display_source = super::display::source_with_storage(
            &self.storage,
            &record.owner,
            &record.id,
            &record.id,
        );
        let (dormant, pin, conversation_pin, bridge, operations, display_revision) = tokio::try_join!(
            async { Ok::<_, WireError>(self.dormant(record, !lazy_history).await) },
            async { self.pins.session(&record.id).await.map_err(safe) },
            async {
                self.pins
                    .conversation_session(&record.id)
                    .await
                    .map_err(safe)
            },
            async { self.client_tools(&record.id).await.map_err(safe) },
            async {
                self.directory
                    .list_operations(&record.owner, &record.id)
                    .await
                    .map_err(safe)
            },
            async { Ok(display_source.revision().await) },
        )?;
        let dormant = match dormant {
            Ok(dormant) => dormant,
            Err(error) if lazy_history => {
                let diagnostic = view::history_diagnostic(error, "recovery");
                let status = "faulted";
                let mut session = view::session(self, record, &self.config.provider.model, status);
                view::project_pending_resolution(self, record, &mut session).await?;
                session["accepts_user_input"] = json!(false);
                let lineage = format!("unavailable:{}:{}", self.instance, record.id);
                return Ok(view::complete_snapshot(json!({
                    "session":session,
                    "history":null,
                    "history_available":null,
                    "travel_failure":null,
                    "history_recovery_error":diagnostic,
                    "history_view":{"lineage":lineage,"epoch":0,"message_count":0,
                        "start_cursor":0,"end_cursor":0,"turns":[]},
                    "messages":[],
                    "messages_truncated":false,
                    "executions":null,
                    "executions_omitted":true,
                    "permission":{"config":record.permissions,"revision":0},
                    "operations":[],
                    "inbox":{"items":[],"active":false,"paused":false},
                })));
            }
            Err(error) => return Err(safe(error)),
        };
        let mut operations = operations;
        let recover = dormant.recover.as_ref();
        let history = dormant.history.clone();
        let history_available = dormant
            .history_available
            .get()
            .map_or(Value::Null, |available| json!(available));
        let request_head = dormant.request_head.clone();
        let marker = recover.and_then(|recover| recover.context.compaction.clone());
        let measurement = dormant.measurement.as_ref();
        let display = dormant.display();
        let mut messages = display.messages;
        let legacy_completions = if lazy_history {
            Default::default()
        } else {
            self.annotate_detached_display(record, &mut messages).await
        };
        let mut session = view::session(
            self,
            record,
            &self.config.provider.model,
            if record.archived { "closed" } else { "idle" },
        );
        session["mode"] = if record.pending_resolution.is_some() {
            json!(record.mode)
        } else {
            json!(recover.and_then(|recover| recover.state.selected_mode.as_deref()))
        };
        view::communication_identity(
            &mut session,
            recover
                .and_then(|recover| recover.state.communication.as_ref())
                .map(|communication| &communication.identity),
        );
        if let Some(kind) = recover.and_then(|recover| recover.state.session_kind.as_ref()) {
            session["kind"] = json!(kind);
        }
        session["component"] = if self.embedded && record.pending_resolution.is_some() {
            json!(
                self.pins
                    .component(&record.id)
                    .await
                    .map_err(safe)?
                    .and_then(|pin| pin.component_digest)
            )
        } else {
            json!(
                pin.and_then(|pin| pin.component_digest)
                    .or_else(|| conversation_pin.and_then(|pin| pin.component_digest))
            )
        };
        let executions: Vec<_> = recover
            .as_ref()
            .map(|recover| {
                recover
                    .state
                    .executions
                    .iter()
                    .map(|row| {
                        let mut row = row.metadata();
                        if row.status.is_pending() {
                            row.status =
                                microcrab_session::runtime::execution::ExecutionStatus::Interrupted;
                        }
                        row
                    })
                    .collect()
            })
            .unwrap_or_default();
        view::link_client_results(&bridge, &record.id, &mut messages).await;
        let selected_invocation_ids = view::selected_client_invocations(&messages);
        let compactions = view::compactions(marker.as_ref(), &messages);
        let statistics = if !lazy_history && let Some(measurement) = measurement {
            super::statistics::Statistics::with_metadata(
                &self.config,
                self.storage.clone(),
                &record.owner,
                &record.id,
                self.model_metadata.clone(),
            )
            .detached(
                record,
                measurement,
                request_head.clone(),
                &operations,
                dormant.model_selection.as_ref(),
            )
            .await
            .map_err(safe)?
        } else {
            Value::Null
        };
        view::retain_context_failures(&mut operations, &messages);
        let superseded_failure_operation_ids =
            view::retry_supersession(&mut operations, &messages).map_err(safe)?;
        let retry_operation = if !record.archived
            && let Some(recover) = recover.as_ref()
            && recover
                .continuation
                .as_ref()
                .is_some_and(|continuation| continuation.request_prepared)
        {
            view::retry_operation_id(
                &operations,
                &view::retry_witness(&recover.context, &recover.state).map_err(safe)?,
            )
        } else {
            None
        };
        session["retry_ready"] = json!(retry_operation.is_some());
        session["auto_compaction_retry_available"] = json!(
            record
                .auto_compaction
                .as_ref()
                .unwrap_or(&self.config.auto_compaction)
                .enabled
                && recover
                    .as_ref()
                    .is_some_and(|recover| recover.context.auto_compaction_retry
                        && !recover
                            .continuation
                            .as_ref()
                            .is_some_and(|continuation| continuation.request_prepared))
        );
        session["retry_operation_id"] = json!(retry_operation);
        let agent_init = recover
            .as_ref()
            .map(|recover| recover.state.agent_init.clone())
            .unwrap_or_default();
        let agent_initialization_pending = recover
            .as_ref()
            .is_some_and(|recover| recover.state.agent_initialization_pending);
        let rebuild = super::assembly::resolution::interrupted(self, record).await?;
        let first_start = !rebuild
            && (record.pending_resolution.is_some()
                || recover
                    .as_ref()
                    .is_some_and(|point| point.state.unstarted_agent_fork()));
        session["agent_initialization_deferred"] = json!(first_start);
        session["agent_init_pending"] = json!(first_start);
        session["agent_init_retry_required"] = json!(
            rebuild
                || (!first_start
                    && recover.as_ref().is_some_and(|point| {
                        point.state.agent_startup()
                            != microcrab_session::state::AgentStartup::Published
                    }))
        );
        if rebuild {
            session["accepts_user_input"] = json!(false);
        }
        let mut page = view::page(messages.clone(), None, 64);
        if let Some(items) = page["items"].as_array_mut() {
            super::statistics::Statistics::new(
                &self.config,
                self.storage.clone(),
                &record.owner,
                &record.id,
            )
            .message_usage(request_head.clone(), &messages, items, &legacy_completions)
            .await;
        }
        let lineage = dormant.lineage(&self.instance);
        let epoch = recover.map_or(0, |recover| recover.state.epoch_id);
        let mut history_view = view::history_view(&messages, &page, &lineage, epoch, None);
        super::statistics::Statistics::new(
            &self.config,
            self.storage.clone(),
            &record.owner,
            &record.id,
        )
        .turn_usage(
            request_head,
            &display.historical_heads,
            &messages,
            &mut history_view,
        )
        .await;
        let (operations, truncated) = view::operation_page(operations, retry_operation.as_deref());
        let operations = view::project_operation_results(
            operations,
            &superseded_failure_operation_ids,
            retry_operation.as_deref(),
        );
        let mut client_tools = serde_json::to_value(bridge.snapshot().await)
            .map_err(|_| safe(Error::protocol("client tool snapshot serialization failed")))?;
        client_tools["selected_invocation_ids"] = json!(selected_invocation_ids);
        let display = display_revision
            .map(|revision| match revision {
                Some(high) => json!({"high_water":high,"coverage":"available"}),
                None => json!({"high_water":0,"coverage":"missing"}),
            })
            .unwrap_or_else(|_| json!({"high_water":0,"coverage":"unavailable"}));
        let mut state = dormant_current_state(recover, false).map_err(safe)?;
        state["agent_init"] = json!(agent_init);
        state["agent_initialization_pending"] = json!(agent_initialization_pending);
        let mut session = session;
        if let Some(recover) = recover {
            let sealed_vault = recover.state.sealed_vault_box();
            let status = match sealed_vault.as_deref() {
                None => "unlocked",
                Some(b64) => {
                    use base64::Engine as _;
                    match base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(b64.as_bytes()) {
                        Ok(raw) if raw.len() >= 5 && raw[4] == 0x01 => {
                            "expired_process_incarnation"
                        }
                        _ => "awaiting_caller_key",
                    }
                }
            };
            session["vault"] = json!({
                "status": status,
                "sealed_vault": sealed_vault,
                "surrogates": recover.state.public_vault_surrogates(),
            });
        }
        Ok(view::complete_snapshot(
            json!({"history_page_error":dormant.page_error,"display":display,"inbox":{"items":[],"active":false,"paused":false},"statistics":statistics,"compactions":compactions,"history_available":history_available,"travel_failure":dormant.travel_failure,"client_tools":client_tools,"slash_catalog":[],"session":session,"messages":page["items"],"messages_truncated":page["truncated"],"next_cursor":page["next_cursor"],"history_view":history_view,"history":history,"operations":operations,"superseded_failure_operation_ids":superseded_failure_operation_ids,"operations_truncated":truncated,"state":state,"executions":executions,"host_connected":false}),
        ))
    }
    pub(super) async fn inspect_detached_cursor(
        &self,
        id: &str,
    ) -> Result<Option<microcrab_storage::JournalCursor>, Error> {
        let Some(owner) = self.directory.session_owner(id).await? else {
            return Ok(None);
        };
        let scope = microcrab_storage::ir::OwnerScope::new(&owner)
            .map_err(crate::storage::orchestrator::map_store_error)?;
        let head = microcrab_storage::ir::JournalPort::get_head(
            self.storage.backend().as_ref(),
            &scope,
            id,
        )
        .await
        .map_err(crate::storage::orchestrator::map_store_error)?;
        let cursor = match head.and_then(|h| h.selected) {
            Some(node_d) => {
                let node = self
                    .storage
                    .backend()
                    .get_node(&scope, id, node_d)
                    .await
                    .map_err(crate::storage::orchestrator::map_store_error)?;
                node.map(|n| microcrab_storage::JournalCursor {
                    session_id: id.to_owned(),
                    checkpoint_id: n.node.to_hex(),
                    epoch: n.epoch,
                })
            }
            None => None,
        };
        if cursor
            .as_ref()
            .is_some_and(|cursor| cursor.session_id != id)
        {
            return Err(Error::protocol("Journal cursor belongs to another Session"));
        }
        Ok(cursor)
    }

    /// Owner inspection never admits a Guest or manufactures a live edit witness.
    pub(super) async fn inspect_state(
        &self,
        owner: &str,
        id: &str,
        method: &str,
    ) -> Result<Value, WireError> {
        use super::commands::{STATE_GET, STATE_METADATA};
        let _gate = self.journal_open_gate(id).lock_owned().await;
        let record = self.visible_record(owner, id).await?;
        if let Some(managed) = super::settings::active(self, &record.id).await
            && managed.session.agent_initialization_complete()
            && !managed
                .flags
                .suspended
                .load(std::sync::atomic::Ordering::Acquire)
            && !managed
                .flags
                .closing
                .load(std::sync::atomic::Ordering::Acquire)
            && !managed
                .flags
                .faulted
                .load(std::sync::atomic::Ordering::Acquire)
        {
            let state = managed.session.state_handle();
            return match method {
                STATE_GET => state.view_all().map_err(safe),
                STATE_METADATA => state.variable_metadata().map_err(safe),
                _ => Ok(json!(state.inspection().map_err(safe)?)),
            };
        }
        let point = self
            .inspect_detached_head(&record.id)
            .await
            .map_err(safe)?
            .ok_or_else(|| {
                WireError::new("history_unavailable", "No saved Session State is available")
            })?;
        if point.cursor.session_id != record.id || point.checkpoint.session_id != record.id {
            return Err(WireError::new(
                "storage_unavailable",
                "Saved State belongs to another Session",
            ));
        }
        let recover = &point.checkpoint.recover;
        let metadata = recover.state.inspection_metadata().map_err(safe)?;
        if method == STATE_METADATA {
            return Ok(metadata);
        }
        let mut values = dormant_current_state(Some(recover), true).map_err(safe)?;
        values["agent_init"] = json!(recover.state.agent_init);
        values["agent_initialization_pending"] = json!(recover.state.agent_initialization_pending);
        if method == STATE_GET {
            return Ok(values);
        }
        let mut descriptors = serde_json::Map::new();
        for name in values
            .as_object()
            .expect("State projection is an object")
            .keys()
        {
            let custom = metadata.get(name).is_some()
                && !matches!(name.as_str(), "agent_init" | "agent_initialization_pending");
            descriptors.insert(
                name.clone(),
                json!({
                    "kind": if custom { "custom" } else { "framework" },
                    "editable": false, "owner_editable": false, "deletable": false,
                    "reason": "Saved Session State is read-only",
                }),
            );
        }
        Ok(
            json!({"values":values, "metadata":metadata, "descriptors":descriptors,
            "witness":{"checkpoint_id":point.cursor.checkpoint_id}}),
        )
    }

    /// Inspect a selected head without opening or creating a journal. Callers
    /// hold journal-open admission and verify the checkpoint's Session identity.
    pub(super) async fn inspect_detached_head(
        &self,
        id: &str,
    ) -> Result<Option<microcrab_storage::history::RestorePoint>, Error> {
        let Some(owner) = self.directory.session_owner(id).await? else {
            return Ok(None);
        };
        let scope = microcrab_storage::ir::OwnerScope::new(&owner)
            .map_err(crate::storage::orchestrator::map_store_error)?;
        let head = microcrab_storage::ir::JournalPort::get_head(
            self.storage.backend().as_ref(),
            &scope,
            id,
        )
        .await
        .map_err(crate::storage::orchestrator::map_store_error)?;
        let Some(node_d) = head.and_then(|h| h.selected) else {
            return Ok(None);
        };
        microcrab_storage::load_history_point(self.storage.runtime_port(), &owner, id, node_d)
            .await
            .map(Some)
    }

    pub(super) async fn inspect_last_travel(
        &self,
        id: &str,
    ) -> Result<Option<microcrab_storage::history::TravelCommit>, Error> {
        let Some(owner) = self
            .storage
            .backend()
            .session_owner_global(id)
            .await
            .map_err(crate::storage::orchestrator::map_store_error)?
        else {
            return Ok(None);
        };
        let scope = microcrab_storage::ir::OwnerScope::new(&owner)
            .map_err(crate::storage::orchestrator::map_store_error)?;
        let Some(intent) = self
            .storage
            .backend()
            .get_latest_travel_intent(&scope, id)
            .await
            .map_err(crate::storage::orchestrator::map_store_error)?
        else {
            return Ok(None);
        };
        Ok(serde_json::from_str(&intent.direction).ok())
    }

    /// Both callers retain journal-open admission until the returned Journal is
    /// closed. This helper must not be used by unguarded transport handlers.
    pub(super) async fn inspect_journal(
        &self,
        record: &SessionRecord,
    ) -> Result<(CreatorJournal, Option<microcrab_session::Recover>), Error> {
        CreatorJournal::open(
            self.storage.runtime_port(),
            record.owner.clone(),
            record.id.clone(),
            true,
        )
        .await
    }
    #[cfg(test)]
    pub(super) async fn inspect_subscription(
        &self,
        record: &SessionRecord,
    ) -> Result<super::Subscription, WireError> {
        self.inspect_subscription_with_lineage(record, None).await
    }

    pub(super) async fn inspect_subscription_with_lineage(
        &self,
        record: &SessionRecord,
        lineage: Option<&str>,
    ) -> Result<super::Subscription, WireError> {
        Box::pin(self.inspect_subscription_with_lineage_inner(record, lineage)).await
    }

    async fn inspect_subscription_with_lineage_inner(
        &self,
        record: &SessionRecord,
        lineage: Option<&str>,
    ) -> Result<super::Subscription, WireError> {
        let started = std::time::Instant::now();
        let _journal_open = self.journal_open_gate(&record.id).lock_owned().await;
        let gate_wait_ms = started.elapsed().as_millis() as u64;
        // Authorization and record availability can change while waiting for the gate.
        let current = self
            .directory
            .get(&record.owner, &record.id)
            .await
            .map_err(safe)?
            .ok_or_else(super::unavailable)?;
        if !self.project_visible(&current).await {
            return Err(super::unavailable());
        }
        let record = &current;
        let slot = self
            .registry
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(&record.id)
            .cloned();
        struct PendingAttachGuard(Arc<super::Slot>);
        impl Drop for PendingAttachGuard {
            fn drop(&mut self) {
                self.0
                    .pending_attaches
                    .fetch_sub(1, std::sync::atomic::Ordering::Release);
            }
        }
        let (active, _attach_guard) = match slot {
            Some(slot) => {
                let guard = slot.active.lock().await;
                let attach = guard.as_ref().map(|_| {
                    slot.pending_attaches
                        .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                    PendingAttachGuard(slot.clone())
                });
                (guard.clone(), attach)
            }
            None => (None, None),
        };
        if let Some(managed) = active.as_ref() {
            if let Some(lineage) = lineage {
                let before = managed.journal.display_witness().await;
                let subscription = managed.hub.subscribe();
                let committed = managed.journal.display_witness().await;
                if before.lineage == committed.lineage
                    && lineage == committed.lineage
                    && subscription.snapshot["history_view"]["lineage"].as_str() == Some(lineage)
                {
                    tracing::info!(
                        event = "ws.attach.phase",
                        path = "published_resume",
                        gate_wait_ms,
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        "Prepared Session subscription"
                    );
                    return Ok(subscription);
                }
            }
            // First attachment and genuine lineage changes preserve the already
            // admitted input guarantee; only verified same-lineage resumes use
            // the published barrier directly. The existing transition publisher
            // is the sole background refresh owner and supplies later increments.
            let refresh_started = std::time::Instant::now();
            let refresh = view::refresh_for_attach(
                self.directory.as_ref(),
                managed,
                &self.config.provider.model,
            )
            .await;
            tracing::info!(
                event = "ws.attach.phase",
                path = "initial_refresh",
                gate_wait_ms,
                refresh_ms = refresh_started.elapsed().as_millis() as u64,
                ok = refresh.is_ok(),
                "Prepared Session subscription"
            );
            refresh.map_err(super::safe)?;
            let subscription = managed.hub.subscribe();
            let history_pending = subscription.snapshot["history_available"].is_null();
            if let Some(manager) = self.self_ref.upgrade() {
                let managed = managed.clone();
                let expected = subscription.snapshot["history"].clone();
                let lineage = view_lineage(&subscription.snapshot);
                let _ = self.track(async move {
                    let before = managed.journal.display_witness().await;
                    if lineage.as_deref() != Some(before.lineage.as_str())
                        || serde_json::to_value(&before.cursor).ok().as_ref() != Some(&expected)
                    {
                        return;
                    }
                    if history_pending {
                        let result = managed.journal.history_available().await;
                        let travel_failure = managed.journal.travel_failure().await;
                        if managed.journal.display_witness().await == before {
                            managed.hub.patch_history(
                                &expected,
                                lineage.as_deref(),
                                view::history_fields(result, travel_failure),
                            );
                        }
                    }
                    if let Err(error) = manager.refresh(&managed).await {
                        tracing::debug!(reason = %error.diagnostic_reason(), "deferred active Session projection unavailable");
                    }
                });
            }
            return Ok(subscription);
        }
        let snapshot = self.inspect_view(record, true).await?;
        let deferred = snapshot["history_recovery_error"].is_null()
            && (snapshot["history_available"].is_null() || snapshot["statistics"].is_null());
        let (hub, subscription) = {
            let mut hubs = self
                .read_hubs
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            // The registry never owns conversation bytes. Serialize pruning,
            // reuse and lease creation so a last disconnect cannot retire another
            // subscriber's Hub or admit more concurrent owners than the cap.
            let mut owners = Vec::new();
            hubs.retain(|_, hub| match hub.upgrade() {
                Some(hub) => {
                    owners.push(hub);
                    true
                }
                None => false,
            });
            let existing = hubs.get(&record.id).and_then(std::sync::Weak::upgrade);
            let _ = &self.config.max_active_sessions;
            let hub = existing.unwrap_or_else(|| Arc::new(Hub::new()));
            hubs.insert(record.id.clone(), Arc::downgrade(&hub));
            hub.replace(snapshot);
            let mut subscription = hub.subscribe();
            subscription._observation_owner = Some(hub.clone());
            (hub, subscription)
        };
        if deferred && let Some(manager) = self.self_ref.upgrade() {
            self.probe_history(
                manager,
                record.clone(),
                hub,
                subscription.snapshot["history"].clone(),
                view_lineage(&subscription.snapshot),
            );
        }
        Ok(subscription)
    }
    /// Undo/redo availability can traverse several headers, so a
    /// dormant attach answers first and publishes it as a `session.meta` patch.
    /// The probe re-enters journal-open admission, so it is ordered against
    /// activation, archive and deletion; a hub that is no longer the session's
    /// read hub (activated or retired meanwhile) is left untouched.
    fn probe_history(
        &self,
        manager: Arc<Manager>,
        record: SessionRecord,
        hub: Arc<Hub>,
        expected: Value,
        lineage: Option<String>,
    ) {
        let hub = Arc::downgrade(&hub);
        let _ = self.track(async move {
            let _journal_open = manager.journal_open_gate(&record.id).lock_owned().await;
            let current = manager
                .read_hubs
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .get(&record.id)
                .is_some_and(|current| current.ptr_eq(&hub) && current.strong_count() > 0);
            if !current {
                return;
            }
            let dormant = match manager.dormant(&record, true).await {
                Ok(dormant) => dormant,
                Err(error) => {
                    if let Some(hub) = hub.upgrade() {
                        hub.patch_history(
                            &expected,
                            lineage.as_deref(),
                            view::history_fields(Err(error), Ok(None)),
                        );
                    }
                    return;
                }
            };
            if lineage.as_deref() != Some(dormant.lineage(&manager.instance).as_str())
                || serde_json::to_value(&dormant.history).ok().as_ref() != Some(&expected)
            {
                return;
            }
            if let Some(available) = dormant.history_available.get().copied()
                && let Some(hub) = hub.upgrade()
            {
                hub.patch_history(
                    &expected,
                    lineage.as_deref(),
                    view::history_fields(Ok(available), Ok(dormant.travel_failure.clone())),
                );
            }
            drop(_journal_open);
            let Some(measurement) = dormant.measurement.as_ref() else { return; };
            let optional = async {
                let operations = manager.directory.list_operations(&record.owner, &record.id).await?;
                super::statistics::Statistics::with_metadata(
                    &manager.config, manager.storage.clone(), &record.owner, &record.id,
                    manager.model_metadata.clone(),
                ).detached(
                    &record, measurement, dormant.request_head.clone(), &operations,
                    dormant.model_selection.as_ref(),
                ).await
            }.await;
            let mut fields = serde_json::Map::new();
            match optional {
                Ok(statistics) => { fields.insert("statistics".to_string(), statistics); }
                Err(error) => {
                    tracing::debug!(reason = %error.diagnostic_reason(), "deferred detached Session statistics unavailable");
                    fields.insert("statistics_error".to_string(), json!({"code":"history_statistics_unavailable","stage":"statistics"}));
                }
            }
            let still_current = manager.read_hubs.lock().unwrap_or_else(|error| error.into_inner())
                .get(&record.id)
                .is_some_and(|published| published.ptr_eq(&hub));
            if still_current && let Some(hub) = hub.upgrade() {
                hub.patch_history(&expected, lineage.as_deref(), fields);
            }
        });
    }
}

fn view_lineage(snapshot: &Value) -> Option<String> {
    super::publication::lineage(snapshot).map(str::to_owned)
}

/// A dormant Session has no live resource producer. Reuse execution recovery's
/// delivery semantics to distinguish retained buffered output from Final history;
/// this creates no Session, starts no effects and never calls reference/Host code.
fn dormant_current_state(
    recover: Option<&microcrab_session::Recover>,
    owner_inspection: bool,
) -> Result<Value, Error> {
    let Some(recover) = recover else {
        return Ok(json!({}));
    };
    let mut values = if owner_inspection {
        recover.state.variables.all_values()
    } else {
        recover.state.variables.as_value()
    };
    values
        .as_object_mut()
        .expect("Variables is an object")
        .retain(|key, _| {
            key != "references"
                && key != "vault_surrogates"
                && !microcrab_protocol::is_system_reserved_state_key(key)
        });
    let vault_surrogates = recover.state.public_vault_surrogates();
    if !vault_surrogates.is_empty() {
        values["vault_surrogates"] = json!(vault_surrogates);
    }
    let registry =
        microcrab_session::runtime::execution::ExecutionRegistry::new(recover.state.limits.clone());
    registry.restore(&recover.state.executions)?;
    let executions = registry.model_projection();
    if !executions.is_empty() {
        values["executions"] = json!(executions);
    }
    if let Some(mode) = &recover.state.selected_mode {
        values["mode"] = json!(mode);
    }
    values["session"] = json!({"epoch":recover.state.epoch_id,"turn":recover.state.turn_id,"round":recover.state.round_id});
    if let Some(kind) = &recover.state.session_kind {
        values["session"]["kind"] = json!(kind);
    }
    Ok(values)
}

#[cfg(test)]
mod budget_tests {
    use super::*;

    fn assert_exact_budget(value: &impl serde::Serialize) {
        let exact = serde_json::to_vec(value).unwrap().len();
        assert!(
            budget_check(value, exact),
            "budget_check rejected exact compact JSON length {exact}"
        );
        if exact > 0 {
            assert!(
                !budget_check(value, exact - 1),
                "budget_check accepted length {} below exact {exact}",
                exact - 1
            );
        }
    }

    #[test]
    fn budget_counter_matches_serde_json_and_rejects_overflow() {
        let sample = json!({
            "null": null,
            "t": true,
            "f": false,
            "ints": [i64::MIN, -7, 0, 42, u64::MAX],
            "floats": [0.0, -0.0, 1.5, -3.25e12],
            "str": "hello \"world\" \\\n\t\r\x08\x0c\x00\x1bλ🦀",
            "nested": [{"a": [], "b": [1, 2, 3]}]
        });
        assert_exact_budget(&sample);

        #[derive(serde::Serialize)]
        struct UnitS;
        #[derive(serde::Serialize)]
        enum Kind {
            Unit,
            Newtype(u32),
            Tuple(char, bool),
            Struct { x: i128 },
        }
        let rich = (
            i128::MIN,
            u128::MAX,
            f64::NAN,
            f64::INFINITY,
            f32::NEG_INFINITY,
            'λ',
            UnitS,
            Kind::Unit,
            Kind::Newtype(7),
            Kind::Tuple('"', false),
            Kind::Struct { x: -99 },
            std::collections::BTreeMap::from([(true, 1u8), (false, 2u8)]),
        );
        assert_exact_budget(&rich);
        let bytes = serde_json::json!([1u8, 255u8, 0u8]);
        assert_exact_budget(&bytes);

        let big_msg = vec![json!({"text": "x".repeat(DORMANT_NODE_BYTES)})];
        assert!(!fits_dormant_budget(&None, &big_msg));
        let ok_msg = vec![json!({"text": "hello"})];
        assert!(fits_dormant_budget(&None, &ok_msg));
    }
}
