//! Database abstractions and storage management.
//!
//! This module provides database operations using redb for optimal performance and security.
//! It includes table definitions, transaction handling, and data serialization.
//!
//! # Module layout (T3 · M2 event store)
//!
//! The event-store engine is organized by domain under `storage/`:
//! - `error` — [`StorageError`], shared across the engine and the legacy
//!   [`DatabaseManager`].
//! - `codec` — custom `redb::Value`/`redb::Key` impls (fixed-width `(ts_ms,
//!   seq)` keys, version-tagged postcard values).
//! - `bucket` — time-bucket partitioning of `processes.events`.
//! - `index` — secondary multimap indexes over pid, ppid, name, and
//!   `exe_hash`, each mapping a term to `(ts_ms, seq)` pointers.
//!
//! [`EventStore`] is the agent-owned, single-writer store that supersedes the
//! stubbed [`DatabaseManager`]; the latter is retained so procmond's existing
//! callers keep working until its storage is reconciled (T8).

mod bucket;
mod codec;
mod deliveries;
mod error;
mod index;
pub mod ingest;
pub mod mrc;
#[cfg(test)]
mod page_cache_tests;
/// Bounded LRU cache of closed-bucket posting lists (R12, KTD8).
///
/// Gated on `detection-engine` with the `lru` dependency it wraps.
#[cfg(feature = "detection-engine")]
pub mod postings_cache;
/// `DataFusion` `TableProvider` over the event store (ADR-0006, KTD2).
///
/// Gated on `detection-engine` so `storage` stays buildable without the
/// execution engine.
#[cfg(feature = "detection-engine")]
pub mod provider;
pub mod read;
mod records;
pub mod schema;

pub use bucket::DAILY_MS;
pub use deliveries::{
    Claimed, CompleteOutcome, DeliveryExpectation, EnqueueReport, OpenDeliveries, PruneReport,
    RedriveReport,
};
pub use error::StorageError;
pub use records::DELIVERY_KEY_SEP;
pub use schema::{
    BundleManifest, BundleSigner, GapRecord, MigrationReport, SCHEMA_VERSION, SchemaClassification,
    SignerError,
};

use crate::config::{DatabaseConfig, MIB};
use crate::models::{Alert, DeliveryRecord, DetectionRule, ProcessRecord, SystemInfo, Uuid};
use bucket::{
    bucket_id, bucket_table_name, choose_granularity, parse_bucket_name, retention_cutoff,
};
use codec::{TsSeqKey, decode_value, encode_value};
use index::{
    exe_hash_prefix, exe_index_name, hash_index_def, name_hash128, name_index_name, pid_index_name,
    ppid_index_name, u32_index_def,
};
use ingest::IngestRecord;
use mrc::MrcMap;
use redb::{
    Database, MultimapTable, ReadTransaction, ReadableDatabase, ReadableMultimapTable as _,
    ReadableTable, ReadableTableMetadata, Table, TableDefinition, TableHandle,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    fs, io,
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

/// redb table type for a process-event bucket: `(ts_ms, seq)` → versioned bytes.
type EventTable<'a> = TableDefinition<'a, TsSeqKey, &'static [u8]>;

/// `ingest_watermarks` — collector id → highest committed `source_seq`.
const WATERMARK_TABLE: TableDefinition<'static, &str, u64> =
    TableDefinition::new("ingest_watermarks");

/// `detection_cursor` — collector id → the `collection_time` (ms) through which rules have
/// evaluated that collector's rows. Written after a cycle's alerts are stored, read at startup.
const CURSOR_TABLE: TableDefinition<'static, &str, u64> = TableDefinition::new("detection_cursor");

/// Raise each batch collector's stored watermark to the batch maximum, inside
/// the write transaction that carries the rows.
fn persist_watermarks(
    txn: &redb::WriteTransaction,
    records: &[IngestRecord],
) -> Result<(), StorageError> {
    let mut batch_max: HashMap<&str, u64> = HashMap::new();
    for rec in records {
        let entry = batch_max.entry(rec.collector_id()).or_insert(0);
        *entry = (*entry).max(rec.source_seq());
    }
    let mut table = txn.open_table(WATERMARK_TABLE)?;
    for (collector, mark) in batch_max {
        let stored = table.get(collector)?.map(|guard| guard.value());
        if stored.is_none_or(|current| current < mark) {
            table.insert(collector, mark)?;
        }
    }
    Ok(())
}

/// Build the redb table definition for a bucket table name.
const fn bucket_def(name: &str) -> EventTable<'_> {
    TableDefinition::new(name)
}

/// Write one record's primary row and its index postings against already-open
/// table handles.
///
/// The `ppid_idx` / `exe_idx` handles are optional because the two callers differ
/// in table lifecycle, not just in shape: the batch path opens all four indexes
/// once per bucket, while the single-event path opens these two only when the
/// record carries the field. Opening a table inside a write transaction creates
/// it, so passing `None` is what keeps a single-event write from persisting an
/// empty index table the record has no posting for.
fn insert_record(
    base: &mut Table<'_, TsSeqKey, &'static [u8]>,
    pid_idx: &mut MultimapTable<'_, u32, TsSeqKey>,
    name_idx: &mut MultimapTable<'_, u128, TsSeqKey>,
    ppid_idx: Option<&mut MultimapTable<'_, u32, TsSeqKey>>,
    exe_idx: Option<&mut MultimapTable<'_, u128, TsSeqKey>>,
    wanted: (u64, u32),
    record: &ProcessRecord,
) -> Result<(), StorageError> {
    let bytes = encode_value(record)?;
    let key = free_key(base, wanted)?;
    base.insert(key, bytes.as_slice())?;
    pid_idx.insert(record.pid.raw(), key)?;
    name_idx.insert(name_hash128(&record.name), key)?;

    if let (Some(ppid), Some(index)) = (record.ppid, ppid_idx) {
        index.insert(ppid.raw(), key)?;
    }
    if let (Some(prefix), Some(index)) = (
        record.executable_hash.as_deref().and_then(exe_hash_prefix),
        exe_idx,
    ) {
        index.insert(prefix, key)?;
    }
    Ok(())
}

/// `key` unless a row already holds it, then the next sequence above the highest stored at that
/// millisecond.
///
/// `seq` is the cycle's row index, so two cycles stamped the same millisecond (a clock step-back
/// landing on an earlier scan's timestamp) would otherwise overwrite each other's rows. Sequences
/// at a millisecond only grow, so one above the highest is always free.
fn free_key(
    base: &Table<'_, TsSeqKey, &'static [u8]>,
    key: (u64, u32),
) -> Result<(u64, u32), StorageError> {
    if base.get(key)?.is_none() {
        return Ok(key);
    }
    let (ts_ms, _seq) = key;
    let highest = base
        .range((ts_ms, 0)..=(ts_ms, u32::MAX))?
        .next_back()
        .transpose()?
        .map_or(0, |(stored, _value)| stored.value().1);
    let next = highest
        .checked_add(1)
        .ok_or_else(|| StorageError::Overflow {
            context: "event key sequence at one millisecond".to_owned(),
        })?;
    Ok((ts_ms, next))
}

/// Epoch milliseconds of a record's start, falling back to its collection time when the start is
/// unknown. Pre-epoch values clamp to 0.
#[must_use]
pub fn effective_start_ms(record: &ProcessRecord) -> u64 {
    record.start_time.map_or_else(
        || u64::try_from(record.collection_time.timestamp_millis()).unwrap_or(0),
        |start| {
            start
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        },
    )
}

/// Collect the live process-event bucket ids from a read transaction, ascending.
fn collect_bucket_ids(txn: &ReadTransaction) -> Result<Vec<u64>, StorageError> {
    let mut ids: Vec<u64> = txn
        .list_tables()?
        .filter_map(|handle| parse_bucket_name(handle.name()))
        .collect();
    ids.sort_unstable();
    Ok(ids)
}

/// Agent-owned, single-writer event store (T3 · M2).
///
/// Supersedes the stubbed [`DatabaseManager`]. `processes.events` is partitioned
/// into per-time-window bucket tables (`processes.events@<id>`, U3) over the U2
/// codecs; secondary indexes (U4), the single-writer ingest pipeline (U5/U6),
/// the read handle + MRC (U7), and the signed schema-rebuild path (U8) build on
/// this foundation.
///
/// `Debug` is derived because `TableProvider` and `ExecutionPlan` both require it
/// of whatever a provider holds. It is safe to derive here only because
/// `redb::Database`'s own `Debug` is opaque — it renders as `Database`, with no
/// file path — so nothing in this struct locates the store on disk. A field added
/// later that does would start leaking through every plan `explain` and
/// `DataFusion` error message; `event_store_debug_reports_bucketing_without_locating_the_store`
/// is the guard that fails when one is.
#[derive(Debug)]
pub struct EventStore {
    db: Database,
    /// The page cache the database was opened with, for callers that need to show their wiring.
    page_cache_bytes: usize,
    /// Bucket granularity in milliseconds (hourly by default; coarsens to daily
    /// for long retention windows so the live-bucket count stays bounded).
    granularity_ms: u64,
    /// Retention window in milliseconds; buckets older than this are dropped.
    retention_ms: u64,
    /// Recent window (ms) the in-memory MRC parent map is rebuilt from on start.
    mrc_window_ms: u64,
    /// Writes that landed in a bucket already closed at write time (a clock step-back). Folded
    /// into the postings-cache key, so a cached list for that bucket is reloaded, not served stale.
    closed_bucket_writes: AtomicU64,
}

impl EventStore {
    /// Default retention window: 7 days, in milliseconds.
    const DEFAULT_RETENTION_MS: u64 = 604_800_000;

    /// Default MRC rebuild window: 30 minutes, in milliseconds (§11.7.7).
    const DEFAULT_MRC_WINDOW_MS: u64 = 1_800_000;

    /// Create (or open) the event store at `path` with the default page cache.
    pub fn new<P: AsRef<Path>>(path: P) -> Result<Self, StorageError> {
        Self::new_with_page_cache(path, default_page_cache_bytes())
    }

    /// Create (or open) the event store at `path`, capping redb's page cache at `cache_bytes`.
    pub fn new_with_page_cache<P: AsRef<Path>>(
        path: P,
        cache_bytes: usize,
    ) -> Result<Self, StorageError> {
        Self::from_database(create_database(path.as_ref(), cache_bytes)?, cache_bytes)
    }

    /// Create (or open) the event store at `path` with the page cache `database` configures.
    pub fn new_configured<P: AsRef<Path>>(
        path: P,
        database: &DatabaseConfig,
    ) -> Result<Self, StorageError> {
        Self::new_with_page_cache(path, database.page_cache_bytes())
    }

    /// Open an existing event store at `path` with the default page cache.
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self, StorageError> {
        Self::open_with_page_cache(path, default_page_cache_bytes())
    }

    /// Open an existing event store at `path`, capping redb's page cache at `cache_bytes`.
    pub fn open_with_page_cache<P: AsRef<Path>>(
        path: P,
        cache_bytes: usize,
    ) -> Result<Self, StorageError> {
        Self::from_database(open_database(path.as_ref(), cache_bytes)?, cache_bytes)
    }

    /// The page-cache cap this store was opened with.
    #[must_use]
    pub const fn page_cache_bytes(&self) -> usize {
        self.page_cache_bytes
    }

    fn from_database(db: Database, page_cache_bytes: usize) -> Result<Self, StorageError> {
        let retention_ms = Self::DEFAULT_RETENTION_MS;
        let store = Self {
            db,
            page_cache_bytes,
            granularity_ms: choose_granularity(retention_ms),
            retention_ms,
            mrc_window_ms: Self::DEFAULT_MRC_WINDOW_MS,
            closed_bucket_writes: AtomicU64::new(0),
        };
        store.classify_and_init()?;
        Ok(store)
    }

    /// Classify the store's `schema_version` (U8): a fresh store is stamped with
    /// the current version; a match proceeds; a mismatch is surfaced so the agent
    /// can run the export → rebuild path ([`schema::migrate`]) before reopening.
    fn classify_and_init(&self) -> Result<(), StorageError> {
        match schema::classify(&self.db)? {
            SchemaClassification::FirstInit => schema::write_current_version(&self.db),
            SchemaClassification::Match => Ok(()),
            SchemaClassification::Mismatch { found, expected } => {
                Err(StorageError::SchemaVersionMismatch { found, expected })
            }
        }
    }

    /// Persist a single process event keyed by `(ts_ms, seq)`, routed to the
    /// time bucket for `ts_ms`. ACID: one write transaction per call. The ingest
    /// pipeline (U5) batches many of these into a single group commit.
    pub fn put_event(
        &self,
        ts_ms: u64,
        seq: u32,
        record: &ProcessRecord,
    ) -> Result<(), StorageError> {
        let id = bucket_id(ts_ms, self.granularity_ms)?;
        let key = (ts_ms, seq);
        let txn = self.db.begin_write()?;

        let mut base = txn.open_table(bucket_def(&bucket_table_name(id)))?;
        let mut pid_idx = txn.open_multimap_table(u32_index_def(&pid_index_name(id)))?;
        let mut name_idx = txn.open_multimap_table(hash_index_def(&name_index_name(id)))?;

        // Opening a table creates it, so these two stay unopened for a record that
        // carries neither field.
        let mut ppid_idx = match record.ppid {
            Some(_) => Some(txn.open_multimap_table(u32_index_def(&ppid_index_name(id)))?),
            None => None,
        };
        let mut exe_idx = match record.executable_hash.as_deref().and_then(exe_hash_prefix) {
            Some(_) => Some(txn.open_multimap_table(hash_index_def(&exe_index_name(id)))?),
            None => None,
        };

        insert_record(
            &mut base,
            &mut pid_idx,
            &mut name_idx,
            ppid_idx.as_mut(),
            exe_idx.as_mut(),
            key,
            record,
        )?;

        drop(exe_idx);
        drop(ppid_idx);
        drop(name_idx);
        drop(pid_idx);
        drop(base);

        txn.commit()?;
        self.note_write(id);
        Ok(())
    }

    /// Count a committed write into a bucket that was already closed, so the postings cache
    /// stops serving the list it holds for that bucket.
    fn note_write(&self, bucket: u64) {
        let open = u64::try_from(chrono::Utc::now().timestamp_millis())
            .ok()
            .and_then(|now_ms| now_ms.checked_div(self.granularity_ms))
            .unwrap_or(0);
        if bucket < open {
            self.closed_bucket_writes.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// How many committed writes landed in a bucket that was already closed; a postings-cache
    /// key carries this so a late write invalidates the lists cached before it.
    #[must_use]
    pub fn closed_bucket_writes(&self) -> u64 {
        self.closed_bucket_writes.load(Ordering::Relaxed)
    }

    /// Group-commit a batch of records in a single write transaction — the
    /// ingest pipeline's (U5) commit path. Records are grouped by time bucket so
    /// each bucket's tables are opened once. Commits use redb's default
    /// `Durability::Immediate` (one fsync per group), so the R7/R8 durability
    /// guarantees hold. `collector_id` / `source_seq` on each record are the
    /// pipeline's dedup concern and are not persisted here.
    pub fn put_batch(&self, records: &[IngestRecord]) -> Result<(), StorageError> {
        if records.is_empty() {
            return Ok(());
        }
        let mut by_bucket: BTreeMap<u64, Vec<&IngestRecord>> = BTreeMap::new();
        for rec in records {
            let id = bucket_id(rec.ts_ms(), self.granularity_ms)?;
            by_bucket.entry(id).or_default().push(rec);
        }
        let txn = self.db.begin_write()?;
        for (id, recs) in &by_bucket {
            let mut base = txn.open_table(bucket_def(&bucket_table_name(*id)))?;
            let mut pid_idx = txn.open_multimap_table(u32_index_def(&pid_index_name(*id)))?;
            let mut ppid_idx = txn.open_multimap_table(u32_index_def(&ppid_index_name(*id)))?;
            let mut name_idx = txn.open_multimap_table(hash_index_def(&name_index_name(*id)))?;
            let mut exe_idx = txn.open_multimap_table(hash_index_def(&exe_index_name(*id)))?;
            for rec in recs {
                insert_record(
                    &mut base,
                    &mut pid_idx,
                    &mut name_idx,
                    Some(&mut ppid_idx),
                    Some(&mut exe_idx),
                    (rec.ts_ms(), rec.seq()),
                    rec.record(),
                )?;
            }
            drop(exe_idx);
            drop(name_idx);
            drop(ppid_idx);
            drop(pid_idx);
            drop(base);
        }
        persist_watermarks(&txn, records)?;
        txn.commit()?;
        if let Some(&oldest) = by_bucket.keys().next() {
            self.note_write(oldest);
        }
        Ok(())
    }

    /// The per-collector ingest watermarks (highest committed `source_seq`),
    /// committed in the same transaction as the rows they cover. The ingest
    /// pipeline seeds itself from these so its idempotency gate survives a restart.
    pub fn ingest_watermarks(&self) -> Result<HashMap<String, u64>, StorageError> {
        let txn = self.db.begin_read()?;
        let table = match txn.open_table(WATERMARK_TABLE) {
            Ok(table) => table,
            Err(redb::TableError::TableDoesNotExist(_)) => return Ok(HashMap::new()),
            Err(err) => return Err(err.into()),
        };
        let mut marks = HashMap::new();
        for entry in table.iter()? {
            let (collector, mark) = entry?;
            marks.insert(collector.value().to_owned(), mark.value());
        }
        Ok(marks)
    }

    /// The `collection_time` (ms) through which rules have evaluated `collector_id`'s rows, if a
    /// completed cycle has recorded one.
    pub fn evaluated_through_ms(&self, collector_id: &str) -> Result<Option<u64>, StorageError> {
        let txn = self.db.begin_read()?;
        let table = match txn.open_table(CURSOR_TABLE) {
            Ok(table) => table,
            Err(redb::TableError::TableDoesNotExist(_)) => return Ok(None),
            Err(err) => return Err(err.into()),
        };
        Ok(table.get(collector_id)?.map(|guard| guard.value()))
    }

    /// Record that rules have evaluated `collector_id`'s rows through `through_ms`, so a restart
    /// resumes its first window there instead of at the current time. Never moves backwards.
    pub fn set_evaluated_through_ms(
        &self,
        collector_id: &str,
        through_ms: u64,
    ) -> Result<(), StorageError> {
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(CURSOR_TABLE)?;
            let stored = table.get(collector_id)?.map(|guard| guard.value());
            if stored.is_none_or(|current| current < through_ms) {
                table.insert(collector_id, through_ms)?;
            }
        }
        txn.commit()?;
        Ok(())
    }

    /// All process records whose `pid` matches, across every live bucket, via
    /// the `idx:pid` secondary index.
    pub fn find_by_pid(&self, pid: u32) -> Result<Vec<ProcessRecord>, StorageError> {
        let txn = self.db.begin_read()?;
        let mut out = Vec::new();
        for id in collect_bucket_ids(&txn)? {
            let idx = match txn.open_multimap_table(u32_index_def(&pid_index_name(id))) {
                Ok(idx) => idx,
                Err(redb::TableError::TableDoesNotExist(_)) => continue,
                Err(other) => return Err(other.into()),
            };
            let base = txn.open_table(bucket_def(&bucket_table_name(id)))?;
            for posting in idx.get(pid)? {
                let (ts, seq) = posting?.value();
                if let Some(guard) = base.get((ts, seq))? {
                    out.push(decode_value(guard.value())?);
                }
            }
        }
        Ok(out)
    }

    /// The most recently ingested record for `pid` whose effective start ([`effective_start_ms`])
    /// is not later than `not_after_ms`, or `None`. Newest means ingest order (buckets and
    /// postings walked in reverse), not start time. Scanning stops at the first hit, so a
    /// recycled pid cannot name a process that started after `not_after_ms`.
    pub fn latest_by_pid(
        &self,
        pid: u32,
        not_after_ms: u64,
    ) -> Result<Option<ProcessRecord>, StorageError> {
        let txn = self.db.begin_read()?;
        for id in collect_bucket_ids(&txn)?.into_iter().rev() {
            let idx = match txn.open_multimap_table(u32_index_def(&pid_index_name(id))) {
                Ok(idx) => idx,
                Err(redb::TableError::TableDoesNotExist(_)) => continue,
                Err(other) => return Err(other.into()),
            };
            let base = txn.open_table(bucket_def(&bucket_table_name(id)))?;
            for posting in idx.get(pid)?.rev() {
                let key = posting?.value();
                let Some(guard) = base.get(key)? else {
                    continue;
                };
                let record: ProcessRecord = decode_value(guard.value())?;
                if effective_start_ms(&record) <= not_after_ms {
                    return Ok(Some(record));
                }
            }
        }
        Ok(None)
    }

    /// All process records whose `name` matches, across every live bucket. The
    /// `idx:name` index is keyed by a 128-bit hash, so each candidate posting is
    /// verified against the primary row's exact name before inclusion — this is
    /// the collision-verify path that guards against hash collisions.
    pub fn find_by_name(&self, name: &str) -> Result<Vec<ProcessRecord>, StorageError> {
        let hash = name_hash128(name);
        // The index lowercases names, so the collision verify is case-insensitive
        // too — a candidate matches when its lowercased name equals the query's.
        let lowered_query = name.to_lowercase();
        let txn = self.db.begin_read()?;
        let mut out = Vec::new();
        for id in collect_bucket_ids(&txn)? {
            let idx = match txn.open_multimap_table(hash_index_def(&name_index_name(id))) {
                Ok(idx) => idx,
                Err(redb::TableError::TableDoesNotExist(_)) => continue,
                Err(other) => return Err(other.into()),
            };
            let base = txn.open_table(bucket_def(&bucket_table_name(id)))?;
            for posting in idx.get(hash)? {
                let (ts, seq) = posting?.value();
                if let Some(guard) = base.get((ts, seq))? {
                    let record: ProcessRecord = decode_value(guard.value())?;
                    if record.name.to_lowercase() == lowered_query {
                        out.push(record);
                    }
                }
            }
        }
        Ok(out)
    }

    /// Fetch the process event stored at `(ts_ms, seq)`, if any.
    pub fn get_event(&self, ts_ms: u64, seq: u32) -> Result<Option<ProcessRecord>, StorageError> {
        let name = bucket_table_name(bucket_id(ts_ms, self.granularity_ms)?);
        let txn = self.db.begin_read()?;
        let table = match txn.open_table(bucket_def(&name)) {
            Ok(table) => table,
            Err(redb::TableError::TableDoesNotExist(_)) => return Ok(None),
            Err(other) => return Err(other.into()),
        };
        match table.get((ts_ms, seq))? {
            Some(guard) => Ok(Some(decode_value(guard.value())?)),
            None => Ok(None),
        }
    }

    /// Range scan: every process record with `ts_ms` in `[start_ms, end_ms)`,
    /// ascending. The agent's internal read handle (R9); the CLI consumes it over
    /// IPC. Resolves the time window to the bucket subset (U3), then a key range
    /// per bucket via redb's MVCC read snapshot.
    pub fn scan_range(
        &self,
        start_ms: u64,
        end_ms: u64,
    ) -> Result<Vec<ProcessRecord>, StorageError> {
        if end_ms <= start_ms {
            return Ok(Vec::new());
        }
        let start_bucket = bucket_id(start_ms, self.granularity_ms)?;
        let end_bucket = bucket_id(end_ms.saturating_sub(1), self.granularity_ms)?;
        let txn = self.db.begin_read()?;
        let mut out = Vec::new();
        for id in collect_bucket_ids(&txn)? {
            if id < start_bucket || id > end_bucket {
                continue;
            }
            let table = match txn.open_table(bucket_def(&bucket_table_name(id))) {
                Ok(table) => table,
                Err(redb::TableError::TableDoesNotExist(_)) => continue,
                Err(other) => return Err(other.into()),
            };
            for entry in table.range((start_ms, 0_u32)..(end_ms, 0_u32))? {
                let (_key, value) = entry?;
                out.push(decode_value(value.value())?);
            }
        }
        Ok(out)
    }

    /// Sorted `(ts_ms, seq)` postings for a pid across all buckets — the
    /// cache-shaped index-scan primitive T6's planner/LRU wraps (pointers only,
    /// no primary-row fetch, no intersection).
    pub fn pid_postings(&self, pid: u32) -> Result<Vec<(u64, u32)>, StorageError> {
        let txn = self.db.begin_read()?;
        let mut out = Vec::new();
        for id in collect_bucket_ids(&txn)? {
            let idx = match txn.open_multimap_table(u32_index_def(&pid_index_name(id))) {
                Ok(idx) => idx,
                Err(redb::TableError::TableDoesNotExist(_)) => continue,
                Err(other) => return Err(other.into()),
            };
            for posting in idx.get(pid)? {
                out.push(posting?.value());
            }
        }
        out.sort_unstable();
        Ok(out)
    }

    /// Build the in-memory MRC parent map from the recent window
    /// `[now_ms - mrc_window, now_ms]`. Rebuilt on start; a cache, never a
    /// persistence dependency.
    pub fn build_mrc(&self, now_ms: u64) -> Result<MrcMap, StorageError> {
        let start = now_ms.saturating_sub(self.mrc_window_ms);
        let records = self.scan_range(start, now_ms.saturating_add(1))?;
        Ok(mrc::build_mrc(&records))
    }

    // ---- Plain-table persistence (rules, alerts, scans) — U9 ---------------
    //
    // These small, directly-keyed tables live alongside the time-bucketed events
    // under the same `schema_version` governance. Implementations live in
    // [`records`]; the methods here are the public facade the agent and CLI use.

    /// Persist (upsert) a detection rule. Reloading these on start is the fix for
    /// the origin "zero rules after restart" bug.
    pub fn store_rule(&self, rule: &DetectionRule) -> Result<(), StorageError> {
        records::store_rule(&self.db, rule)
    }

    /// Fetch a detection rule by id.
    pub fn get_rule(&self, id: &str) -> Result<Option<DetectionRule>, StorageError> {
        records::get_rule(&self.db, id)
    }

    /// Fetch every persisted detection rule.
    pub fn get_all_rules(&self) -> Result<Vec<DetectionRule>, StorageError> {
        records::all_rules(&self.db)
    }

    /// Persist (upsert) an alert keyed by its uuid.
    pub fn store_alert(&self, alert: &Alert) -> Result<(), StorageError> {
        records::store_alert(&self.db, alert)
    }

    /// Fetch an alert by its uuid string.
    pub fn get_alert(&self, id: &str) -> Result<Option<Alert>, StorageError> {
        records::get_alert(&self.db, id)
    }

    /// Write `alert` and one delivery row per sink in a single transaction.
    ///
    /// Writes nothing and returns [`EnqueueReport::AlreadyEnqueued`] when any `(sink, alert)`
    /// row already exists. With `suppressed_by` set every row is a terminal duplicate of that
    /// alert; otherwise a sink at `max_open_rows_per_sink` open rows dead-letters the new row
    /// (`QueueFull`), unless the alert is High or Critical and a strictly lower-severity
    /// `Pending` row can be displaced instead.
    pub fn enqueue_alert(
        &self,
        alert: &Alert,
        sinks: &[&str],
        suppressed_by: Option<Uuid>,
        max_open_rows_per_sink: usize,
        now_ms: u64,
    ) -> Result<EnqueueReport, StorageError> {
        deliveries::enqueue_alert(
            &self.db,
            alert,
            sinks,
            suppressed_by,
            max_open_rows_per_sink,
            now_ms,
        )
    }

    /// Fetch one delivery row in any state.
    pub fn get_delivery(
        &self,
        sink: &str,
        alert_id: Uuid,
    ) -> Result<Option<DeliveryRecord>, StorageError> {
        deliveries::get_delivery(&self.db, sink, alert_id)
    }

    /// Non-terminal rows of `sink`, oldest enqueue first; undecodable rows and dead letters are
    /// counted from the same scan.
    pub fn open_deliveries(&self, sink: &str) -> Result<OpenDeliveries, StorageError> {
        deliveries::open_deliveries(&self.db, sink)
    }

    /// Claim a `Pending` or `Retrying` row: `Retrying`, `attempts + 1`, `next_attempt_ms = now_ms`.
    ///
    /// # Errors
    ///
    /// [`StorageError::DeliveryStale`] when the row is missing or not claimable.
    pub fn claim(&self, sink: &str, alert_id: Uuid, now_ms: u64) -> Result<Claimed, StorageError> {
        deliveries::claim(&self.db, sink, alert_id, now_ms)
    }

    /// Replace a row only if it still matches `expected`.
    pub fn complete(
        &self,
        sink: &str,
        alert_id: Uuid,
        expected: DeliveryExpectation,
        new: &DeliveryRecord,
    ) -> Result<CompleteOutcome, StorageError> {
        deliveries::complete(&self.db, sink, alert_id, expected, new)
    }

    /// Dead-lettered rows of `sink`, oldest terminal first.
    pub fn dead_letters(&self, sink: &str) -> Result<Vec<(Uuid, DeliveryRecord)>, StorageError> {
        deliveries::dead_letters(&self.db, sink)
    }

    /// Number of dead-lettered rows on `sink`, counted without decoding them.
    pub fn dead_letter_count(&self, sink: &str) -> Result<usize, StorageError> {
        deliveries::dead_letter_count(&self.db, sink)
    }

    /// Move up to `limit` of the oldest dead letters back to `Pending`, but never past
    /// `max_open_rows` open rows on the sink (only the remaining open capacity moves). Rows at
    /// `max_redrives` stay dead-lettered with `RedrivesExhausted` and do not count toward `limit`.
    /// The report's `remaining` counts eligible dead letters left behind.
    pub fn redrive_batch(
        &self,
        sink: &str,
        limit: usize,
        max_open_rows: usize,
        max_redrives: u32,
        now_ms: u64,
    ) -> Result<RedriveReport, StorageError> {
        deliveries::redrive_batch(&self.db, sink, limit, max_open_rows, max_redrives, now_ms)
    }

    /// Remove dead letters of `sink` beyond `keep`, lowest severity then oldest first.
    pub fn evict_dead_letters(&self, sink: &str, keep: usize) -> Result<usize, StorageError> {
        deliveries::evict_dead_letters(&self.db, sink, keep)
    }

    /// Delete terminal rows (any sink) that went terminal more than `retention_ms` ago.
    /// Alerts and non-terminal rows are never touched.
    pub fn prune_deliveries(
        &self,
        now_ms: u64,
        retention_ms: u64,
    ) -> Result<PruneReport, StorageError> {
        deliveries::prune_deliveries(&self.db, now_ms, retention_ms)
    }

    /// `(deduplication_key, enqueued_at_ms, alert_id)`, newest per key, for alerts enqueued within
    /// `window_ms` that have at least one row that was not a suppressed duplicate.
    pub fn seed_dedup_window(
        &self,
        now_ms: u64,
        window_ms: u64,
    ) -> Result<Vec<(String, u64, Uuid)>, StorageError> {
        deliveries::seed_dedup_window(&self.db, now_ms, window_ms)
    }

    /// Fetch every persisted alert.
    pub fn get_all_alerts(&self) -> Result<Vec<Alert>, StorageError> {
        records::all_alerts(&self.db)
    }

    /// The underlying redb handle. Test seam: redb admits one handle per file, so a test that
    /// wants to break and repair a table under a running store has to go through this one.
    #[doc(hidden)]
    #[must_use]
    pub const fn database(&self) -> &Database {
        &self.db
    }

    /// Persist (upsert) scan metadata (carrying host identity, U9).
    pub fn store_scan(&self, scan: &ScanMetadata) -> Result<(), StorageError> {
        records::store_scan(&self.db, scan)
    }

    /// Fetch scan metadata by scan id.
    pub fn get_scan(&self, id: &str) -> Result<Option<ScanMetadata>, StorageError> {
        records::get_scan(&self.db, id)
    }

    /// Fetch every persisted scan metadata record.
    pub fn get_all_scans(&self) -> Result<Vec<ScanMetadata>, StorageError> {
        records::all_scans(&self.db)
    }

    /// List the live bucket ids in ascending order (discovered via `list_tables`).
    pub fn list_buckets(&self) -> Result<Vec<u64>, StorageError> {
        let txn = self.db.begin_read()?;
        collect_bucket_ids(&txn)
    }

    /// Count the events across all buckets (test/diagnostic helper).
    pub fn event_count(&self) -> Result<u64, StorageError> {
        let txn = self.db.begin_read()?;
        let mut total = 0_u64;
        for id in collect_bucket_ids(&txn)? {
            let table = txn.open_table(bucket_def(&bucket_table_name(id)))?;
            total = total.saturating_add(table.len()?);
        }
        Ok(total)
    }

    /// Drop every bucket entirely older than the retention window relative to
    /// `now_ms`. Returns the number of buckets dropped (an O(1) `delete_table`
    /// each). Callers observe the count to assert retention actually ran.
    pub fn drop_expired(&self, now_ms: u64) -> Result<usize, StorageError> {
        let cutoff = retention_cutoff(now_ms, self.retention_ms, self.granularity_ms)?;
        let expired_ids: Vec<u64> = {
            let rtxn = self.db.begin_read()?;
            collect_bucket_ids(&rtxn)?
                .into_iter()
                .filter(|&id| id < cutoff)
                .collect()
        };
        if expired_ids.is_empty() {
            return Ok(0);
        }
        let txn = self.db.begin_write()?;
        let mut dropped = 0_usize;
        for id in &expired_ids {
            if txn.delete_table(bucket_def(&bucket_table_name(*id)))? {
                dropped = dropped.saturating_add(1);
            }
            // Drop the bucket's secondary indexes alongside the base table.
            txn.delete_multimap_table(u32_index_def(&pid_index_name(*id)))?;
            txn.delete_multimap_table(u32_index_def(&ppid_index_name(*id)))?;
            txn.delete_multimap_table(hash_index_def(&name_index_name(*id)))?;
            txn.delete_multimap_table(hash_index_def(&exe_index_name(*id)))?;
        }
        txn.commit()?;
        Ok(dropped)
    }
}

/// Validates that the directory containing the database file exists and is accessible.
/// This provides platform-agnostic error messages before attempting to open the database.
/// redb's page cache when nothing configures one: `DatabaseConfig::PAGE_CACHE_MB_DEFAULT`, not
/// redb's own 1 GiB. Every open in this crate goes through here or takes an explicit cap.
pub(crate) const fn default_page_cache_bytes() -> usize {
    DatabaseConfig::PAGE_CACHE_MB_DEFAULT.saturating_mul(MIB)
}

/// Create (or open) the redb file at `db_path`, capping its page cache at `cache_bytes`.
pub(crate) fn create_database(
    db_path: &Path,
    cache_bytes: usize,
) -> Result<Database, StorageError> {
    ensure_db_dir(db_path)?;
    Database::builder()
        .set_cache_size(cache_bytes)
        .create(db_path)
        .map_err(|source| StorageError::DatabaseCreationFailed {
            path: db_path.to_path_buf(),
            source,
        })
}

/// Open the existing redb file at `db_path`, capping its page cache at `cache_bytes`.
pub(crate) fn open_database(db_path: &Path, cache_bytes: usize) -> Result<Database, StorageError> {
    ensure_db_dir(db_path)?;
    Database::builder()
        .set_cache_size(cache_bytes)
        .open(db_path)
        .map_err(|source| StorageError::DatabaseCreationFailed {
            path: db_path.to_path_buf(),
            source,
        })
}

fn ensure_db_dir(db_path: &Path) -> Result<(), StorageError> {
    if let Some(dir) = db_path.parent() {
        match fs::metadata(dir) {
            Ok(metadata) => {
                if !metadata.is_dir() {
                    return Err(StorageError::NotADirectory {
                        path: dir.to_path_buf(),
                    });
                }
                Ok(())
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Err(StorageError::MissingDirectory {
                dir: dir.to_path_buf(),
                source: Some(e),
            }),
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                Err(StorageError::DirectoryPermissionDenied {
                    path: dir.to_path_buf(),
                    source: e,
                })
            }
            Err(e) => Err(StorageError::IoError {
                path: dir.to_path_buf(),
                source: e,
            }),
        }
    } else {
        // Paths like "test.db" (no parent directory) are acceptable
        Ok(())
    }
}

/// Scan metadata for tracking collection operations.
///
/// Carries the host's **static** identity (hostname, OS, architecture) folded in
/// from `SystemInfo` (U9), so every scan is self-describing for cross-host
/// stitching. The volatile `SystemInfo` stats (cpu cores, total memory, uptime)
/// are deliberately *not* folded — they are point-in-time samples, not identity.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScanMetadata {
    /// Scan ID
    pub scan_id: String,
    /// Scan timestamp
    pub timestamp: chrono::DateTime<chrono::Utc>,
    /// Number of processes collected
    pub process_count: usize,
    /// Scan duration in milliseconds
    pub duration_ms: u64,
    /// Scan status
    pub status: ScanStatus,
    /// Error message if scan failed
    pub error_message: Option<String>,
    /// Host name the scan ran on (folded from `SystemInfo`).
    pub hostname: String,
    /// Operating system name (folded from `SystemInfo`).
    pub os_name: String,
    /// Operating system version (folded from `SystemInfo`).
    pub os_version: String,
    /// CPU architecture (folded from `SystemInfo`).
    pub architecture: String,
}

impl ScanMetadata {
    /// Build scan metadata for a completed scan, folding the host's static
    /// identity from `system`.
    pub fn new(
        scan_id: impl Into<String>,
        timestamp: chrono::DateTime<chrono::Utc>,
        process_count: usize,
        duration_ms: u64,
        status: ScanStatus,
        system: &SystemInfo,
    ) -> Self {
        Self {
            scan_id: scan_id.into(),
            timestamp,
            process_count,
            duration_ms,
            status,
            error_message: None,
            hostname: system.hostname.clone(),
            os_name: system.os_name.clone(),
            os_version: system.os_version.clone(),
            architecture: system.architecture.clone(),
        }
    }

    /// Attach a failure message (builder-style), marking the scan errored.
    #[must_use]
    pub fn with_error(mut self, message: impl Into<String>) -> Self {
        self.error_message = Some(message.into());
        self.status = ScanStatus::Failed;
        self
    }
}

/// Scan status enumeration.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[non_exhaustive]
pub enum ScanStatus {
    InProgress,
    Completed,
    Failed,
}

/// Database manager for `DaemonEye` storage operations.
pub struct DatabaseManager {
    db: Database,
}

impl DatabaseManager {
    /// Create a new database manager, with the default page cache.
    pub fn new<P: AsRef<Path>>(path: P) -> Result<Self, StorageError> {
        let manager = Self {
            db: create_database(path.as_ref(), default_page_cache_bytes())?,
        };
        manager.initialize_schema()?;
        Ok(manager)
    }

    /// Open an existing database, with the default page cache.
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self, StorageError> {
        Ok(Self {
            db: open_database(path.as_ref(), default_page_cache_bytes())?,
        })
    }

    /// Initialize the database schema.
    fn initialize_schema(&self) -> Result<(), StorageError> {
        // TODO: Implement in Task 8 - redb database integration
        let _write_txn = self.db.begin_write()?;
        // Implementation will be added in Task 8
        Ok(())
    }

    /// Store a process record.
    pub fn store_process(&self, _id: u64, _process: &ProcessRecord) -> Result<(), StorageError> {
        // TODO: Implement in Task 8 - redb database integration
        let _write_txn = self.db.begin_write()?;
        // Implementation will be added in Task 8
        Ok(())
    }

    /// Store multiple process records in a batch.
    pub fn store_processes_batch(
        &self,
        _processes: &[(u64, ProcessRecord)],
    ) -> Result<(), StorageError> {
        // TODO: Implement in Task 8 - redb database integration
        let _write_txn = self.db.begin_write()?;
        // Implementation will be added in Task 8
        Ok(())
    }

    /// Get a process record by ID.
    pub fn get_process(&self, _id: u64) -> Result<Option<ProcessRecord>, StorageError> {
        // TODO: Implement in Task 8 - redb database integration
        let _read_txn = self.db.begin_read()?;
        // Implementation will be added in Task 8
        Ok(None)
    }

    /// Get all process records.
    pub fn get_all_processes(&self) -> Result<Vec<ProcessRecord>, StorageError> {
        // TODO: Implement in Task 8 - redb database integration
        let _read_txn = self.db.begin_read()?;
        // Implementation will be added in Task 8
        Ok(Vec::new())
    }

    /// Store a detection rule.
    pub fn store_rule(&self, _rule: &DetectionRule) -> Result<(), StorageError> {
        // TODO: Implement in Task 8 - redb database integration
        let _write_txn = self.db.begin_write()?;
        // Implementation will be added in Task 8
        Ok(())
    }

    /// Get a detection rule by ID.
    pub fn get_rule(&self, _id: &str) -> Result<Option<DetectionRule>, StorageError> {
        // TODO: Implement in Task 8 - redb database integration
        let _read_txn = self.db.begin_read()?;
        // Implementation will be added in Task 8
        Ok(None)
    }

    /// Get all detection rules.
    pub fn get_all_rules(&self) -> Result<Vec<DetectionRule>, StorageError> {
        // TODO: Implement in Task 8 - redb database integration
        let _read_txn = self.db.begin_read()?;
        // Implementation will be added in Task 8
        Ok(Vec::new())
    }

    /// Store an alert.
    pub fn store_alert(&self, _id: u64, _alert: &Alert) -> Result<(), StorageError> {
        // TODO: Implement in Task 8 - redb database integration
        let _write_txn = self.db.begin_write()?;
        // Implementation will be added in Task 8
        Ok(())
    }

    /// Get an alert by ID.
    pub fn get_alert(&self, _id: u64) -> Result<Option<Alert>, StorageError> {
        // TODO: Implement in Task 8 - redb database integration
        let _read_txn = self.db.begin_read()?;
        Ok(None)
    }

    /// Get all alerts.
    pub fn get_all_alerts(&self) -> Result<Vec<Alert>, StorageError> {
        // TODO: Implement in Task 8 - redb database integration
        let _read_txn = self.db.begin_read()?;
        Ok(Vec::new())
    }

    /// Store system information.
    pub fn store_system_info(
        &self,
        _id: u64,
        _system_info: &SystemInfo,
    ) -> Result<(), StorageError> {
        // TODO: Implement in Task 8 - redb database integration
        let _write_txn = self.db.begin_write()?;
        Ok(())
    }

    /// Get the latest system information.
    pub fn get_latest_system_info(&self) -> Result<Option<SystemInfo>, StorageError> {
        // TODO: Implement in Task 8 - redb database integration
        let _read_txn = self.db.begin_read()?;
        Ok(None)
    }

    /// Store scan metadata.
    pub fn store_scan_metadata(
        &self,
        _id: u64,
        _metadata: &ScanMetadata,
    ) -> Result<(), StorageError> {
        // TODO: Implement in Task 8 - redb database integration
        let _write_txn = self.db.begin_write()?;
        Ok(())
    }

    /// Get scan metadata by ID.
    pub fn get_scan_metadata(&self, _id: u64) -> Result<Option<ScanMetadata>, StorageError> {
        // TODO: Implement in Task 8 - redb database integration
        let _read_txn = self.db.begin_read()?;
        // Implementation will be added in Task 8
        Ok(None)
    }

    /// Get all scan metadata.
    pub fn get_all_scan_metadata(&self) -> Result<Vec<ScanMetadata>, StorageError> {
        // TODO: Implement in Task 8 - redb database integration
        let _read_txn = self.db.begin_read()?;
        // Implementation will be added in Task 8
        Ok(Vec::new())
    }

    /// Clean up old data based on retention policy.
    pub fn cleanup_old_data(&self, retention_days: u32) -> Result<usize, StorageError> {
        // TODO: Implement in Task 8 - redb database integration
        let _cutoff_time = chrono::Utc::now()
            .checked_sub_signed(chrono::Duration::days(i64::from(retention_days)))
            .unwrap_or_else(chrono::Utc::now);
        let _write_txn = self.db.begin_write()?;
        // Implementation will be added in Task 8
        Ok(0)
    }

    /// Get database statistics.
    pub fn get_stats(&self) -> Result<DatabaseStats, StorageError> {
        // TODO: Implement in Task 8 - redb database integration
        let _read_txn = self.db.begin_read()?;
        // Implementation will be added in Task 8
        Ok(DatabaseStats::default())
    }
}

/// Database statistics.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DatabaseStats {
    pub processes: usize,
    pub rules: usize,
    pub alerts: usize,
    pub system_info: usize,
    pub scans: usize,
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::let_underscore_must_use)]
mod tests {
    use super::*;
    use crate::models::{AlertSeverity, Completeness};
    use tempfile::tempdir;

    #[test]
    fn test_database_creation() {
        let temp_dir = tempdir().expect("Failed to create temp dir");
        let db_path = temp_dir.path().join("test.db");
        let _manager = DatabaseManager::new(&db_path).expect("Failed to create database manager");
        assert!(db_path.exists());
    }

    /// `Debug` prints the bucketing parameters and nothing that locates the store
    /// on disk. A physical plan is rendered by `RuleExecutor::explain` and by
    /// `DataFusion`'s own error text, both of which print whatever the provider
    /// holds, so a store path reaching `Debug` would publish deployment topology
    /// through an error message. Asserting the absence is what makes a later
    /// `derive(Debug)`, or a `db` field added to this impl, fail here instead of
    /// silently widening what a plan prints.
    #[test]
    fn event_store_debug_reports_bucketing_without_locating_the_store() {
        let temp_dir = tempdir().expect("Failed to create temp dir");
        let marker = "topology-marker";
        let db_path = temp_dir.path().join(format!("{marker}.redb"));
        let store = EventStore::new(&db_path).expect("create event store");

        let rendered = format!("{store:?}");

        assert!(rendered.starts_with("EventStore"), "names the type");
        assert!(rendered.contains("granularity_ms"), "reports granularity");
        assert!(rendered.contains("retention_ms"), "reports retention");
        assert!(rendered.contains("mrc_window_ms"), "reports mrc window");
        // The two absence assertions are the point of the test.
        assert!(
            !rendered.contains(marker),
            "Debug must not print the store file name"
        );
        let dir = temp_dir.path().display().to_string();
        assert!(
            !rendered.contains(&dir),
            "Debug must not print the store directory"
        );
    }

    #[test]
    fn event_store_round_trips_a_process_record_through_real_redb() {
        let temp_dir = tempdir().expect("Failed to create temp dir");
        let db_path = temp_dir.path().join("events.redb");
        let store = EventStore::new(&db_path).expect("create event store");

        let record = ProcessRecord::new(4321, "subscribed-collector".to_owned());
        store
            .put_event(1_700_000_000_000, 7, &record)
            .expect("put event");

        let fetched = store
            .get_event(1_700_000_000_000, 7)
            .expect("get event")
            .expect("event present");
        assert_eq!(fetched.pid, record.pid);
        assert_eq!(fetched.name, record.name);
        assert_eq!(store.event_count().expect("count"), 1);

        // A different key returns None, not the stored row.
        assert!(
            store
                .get_event(1_700_000_000_000, 8)
                .expect("get miss")
                .is_none()
        );
    }

    #[test]
    fn event_store_get_on_fresh_store_returns_none_not_error() {
        let temp_dir = tempdir().expect("Failed to create temp dir");
        let db_path = temp_dir.path().join("fresh.redb");
        let store = EventStore::new(&db_path).expect("create event store");
        assert!(store.get_event(1, 1).expect("get on empty").is_none());
        assert_eq!(store.event_count().expect("count empty"), 0);
    }

    #[test]
    fn event_store_routes_events_into_per_hour_buckets() {
        let temp_dir = tempdir().expect("Failed to create temp dir");
        let db_path = temp_dir.path().join("buckets.redb");
        let store = EventStore::new(&db_path).expect("create event store");

        // Three events: two in the same hour, one in the next hour.
        let hour = 3_600_000_u64;
        let base = hour.saturating_mul(100);
        store
            .put_event(base, 1, &ProcessRecord::new(1, "a".to_owned()))
            .expect("put a");
        store
            .put_event(
                base.saturating_add(1000),
                2,
                &ProcessRecord::new(2, "b".to_owned()),
            )
            .expect("put b");
        store
            .put_event(
                base.saturating_add(hour),
                3,
                &ProcessRecord::new(3, "c".to_owned()),
            )
            .expect("put c");

        // Two distinct buckets discovered, ascending; all three events counted.
        let buckets = store.list_buckets().expect("list buckets");
        assert_eq!(buckets.len(), 2, "two distinct hour buckets");
        let first = buckets.first().copied().expect("first bucket");
        let last = buckets.last().copied().expect("last bucket");
        assert!(first < last, "buckets ascending and distinct");
        assert_eq!(store.event_count().expect("count"), 3);

        // Each event is retrievable from its routed bucket.
        assert!(store.get_event(base, 1).expect("get a").is_some());
        assert!(
            store
                .get_event(base.saturating_add(hour), 3)
                .expect("get c")
                .is_some()
        );
    }

    #[test]
    fn event_store_retention_drops_expired_buckets_only() {
        let temp_dir = tempdir().expect("Failed to create temp dir");
        let db_path = temp_dir.path().join("retention.redb");
        let store = EventStore::new(&db_path).expect("create event store");

        let hour = 3_600_000_u64;
        // An old event (hour 1) and a recent event (hour 1000).
        store
            .put_event(hour, 1, &ProcessRecord::new(1, "old".to_owned()))
            .expect("put old");
        let recent_ts = hour.saturating_mul(1000);
        store
            .put_event(recent_ts, 2, &ProcessRecord::new(2, "recent".to_owned()))
            .expect("put recent");
        assert_eq!(store.list_buckets().expect("list").len(), 2);

        // "now" = hour 1001 with the default 7-day (168-hour) retention: the
        // hour-1 bucket is far expired; the hour-1000 bucket is inside the window.
        let now = hour.saturating_mul(1001);
        let dropped = store.drop_expired(now).expect("drop expired");
        assert_eq!(dropped, 1, "exactly the expired bucket dropped (mechanism)");

        // The recent event survives; the old one is gone.
        assert!(store.get_event(recent_ts, 2).expect("get recent").is_some());
        assert!(store.get_event(hour, 1).expect("get old").is_none());
        assert_eq!(store.list_buckets().expect("list after").len(), 1);
        assert_eq!(store.event_count().expect("count after"), 1);
    }

    #[test]
    fn event_store_retention_noop_when_nothing_expired() {
        let temp_dir = tempdir().expect("Failed to create temp dir");
        let db_path = temp_dir.path().join("retention-noop.redb");
        let store = EventStore::new(&db_path).expect("create event store");
        let hour = 3_600_000_u64;
        let ts = hour.saturating_mul(1000);
        store
            .put_event(ts, 1, &ProcessRecord::new(1, "recent".to_owned()))
            .expect("put");
        // now just after the event; nothing is past the retention window.
        let dropped = store.drop_expired(ts.saturating_add(hour)).expect("drop");
        assert_eq!(dropped, 0);
        assert_eq!(store.event_count().expect("count"), 1);
    }

    #[test]
    fn event_store_finds_records_by_pid_via_index() {
        let temp_dir = tempdir().expect("Failed to create temp dir");
        let db_path = temp_dir.path().join("idx-pid.redb");
        let store = EventStore::new(&db_path).expect("create event store");
        let hour = 3_600_000_u64;
        let base = hour.saturating_mul(500);

        // pid 1234 appears twice (different ts/seq); pid 9999 once.
        store
            .put_event(base, 1, &ProcessRecord::new(1234, "bash".to_owned()))
            .expect("put 1");
        store
            .put_event(
                base.saturating_add(hour),
                2,
                &ProcessRecord::new(1234, "bash".to_owned()),
            )
            .expect("put 2");
        store
            .put_event(base, 3, &ProcessRecord::new(9999, "zsh".to_owned()))
            .expect("put 3");

        let hits = store.find_by_pid(1234).expect("find pid");
        assert_eq!(hits.len(), 2, "both pid-1234 rows returned via idx:pid");
        assert!(hits.iter().all(|r| r.pid.raw() == 1234));
        assert_eq!(store.find_by_pid(9999).expect("find pid").len(), 1);
        assert_eq!(
            store.find_by_pid(4242).expect("find miss"),
            Vec::<crate::models::process::ProcessRecord>::new()
        );
    }

    #[test]
    fn event_store_finds_records_by_name_with_collision_verify() {
        let temp_dir = tempdir().expect("Failed to create temp dir");
        let db_path = temp_dir.path().join("idx-name.redb");
        let store = EventStore::new(&db_path).expect("create event store");
        let hour = 3_600_000_u64;
        let base = hour.saturating_mul(500);

        // Two "nginx" rows and one "redis" row.
        store
            .put_event(base, 1, &ProcessRecord::new(1, "nginx".to_owned()))
            .expect("put 1");
        store
            .put_event(base, 2, &ProcessRecord::new(2, "nginx".to_owned()))
            .expect("put 2");
        store
            .put_event(base, 3, &ProcessRecord::new(3, "redis".to_owned()))
            .expect("put 3");

        // find_by_name returns ONLY exact-name matches (the primary-row verify
        // guards against hash collisions), and is case-insensitive on the term.
        let nginx = store.find_by_name("NGINX").expect("find nginx");
        assert_eq!(nginx.len(), 2, "both nginx rows returned");
        assert!(nginx.iter().all(|r| r.name == "nginx"));
        assert_eq!(store.find_by_name("redis").expect("find redis").len(), 1);
        assert_eq!(
            store.find_by_name("absent").expect("find absent"),
            Vec::<crate::models::process::ProcessRecord>::new()
        );
    }

    #[test]
    fn event_store_retention_drops_indexes_with_their_bucket() {
        let temp_dir = tempdir().expect("Failed to create temp dir");
        let db_path = temp_dir.path().join("idx-retention.redb");
        let store = EventStore::new(&db_path).expect("create event store");
        let hour = 3_600_000_u64;

        // Old event (hour 1) indexed by pid 7; recent event (hour 1000) pid 8.
        store
            .put_event(hour, 1, &ProcessRecord::new(7, "old".to_owned()))
            .expect("put old");
        store
            .put_event(
                hour.saturating_mul(1000),
                2,
                &ProcessRecord::new(8, "new".to_owned()),
            )
            .expect("put new");
        assert_eq!(store.find_by_pid(7).expect("find 7 before").len(), 1);

        let dropped = store.drop_expired(hour.saturating_mul(1001)).expect("drop");
        assert_eq!(dropped, 1);
        // The expired bucket's index is gone; the recent one survives.
        assert_eq!(
            store.find_by_pid(7).expect("find 7 after"),
            Vec::<crate::models::process::ProcessRecord>::new()
        );
        assert_eq!(store.find_by_pid(8).expect("find 8 after").len(), 1);
    }

    /// The single-event write path opens the ppid and exe-hash index tables only
    /// inside its `if let` guards. Opening a table in a redb write transaction
    /// creates it, so those two tables must stay absent for a record that carries
    /// neither field — the guard that U3's shared helper did not turn conditional
    /// table creation into unconditional creation.
    #[test]
    fn event_store_put_event_creates_no_index_table_for_absent_fields() {
        use redb::MultimapTableHandle as _;

        let temp_dir = tempdir().expect("Failed to create temp dir");
        let db_path = temp_dir.path().join("conditional-idx.redb");
        let store = EventStore::new(&db_path).expect("create event store");
        let ts = 3_600_000_u64;

        let record = ProcessRecord::new(42, "bare".to_owned());
        assert!(record.ppid.is_none(), "fixture carries no ppid");
        assert!(
            record.executable_hash.is_none(),
            "fixture carries no executable hash"
        );
        store.put_event(ts, 1, &record).expect("put bare record");

        let id = bucket_id(ts, store.granularity_ms).expect("bucket id");
        let txn = store.db.begin_read().expect("read txn");
        // The indexes are multimap tables, which redb enumerates separately from
        // the plain tables that hold the primary rows.
        let names: Vec<String> = txn
            .list_multimap_tables()
            .expect("list multimap tables")
            .map(|handle| handle.name().to_owned())
            .collect();

        // The unconditional indexes are present.
        assert!(names.contains(&pid_index_name(id)), "pid index created");
        assert!(names.contains(&name_index_name(id)), "name index created");
        // The conditional ones were never opened, so they were never created.
        assert!(
            !names.contains(&ppid_index_name(id)),
            "ppid index must not be created for a record with no ppid"
        );
        assert!(
            !names.contains(&exe_index_name(id)),
            "exe_hash index must not be created for a record with no executable hash"
        );
    }

    /// The batch path is the one production writes go through, and it shares
    /// `insert_record` with the single-event path. This drives it across two
    /// time buckets and checks the postings themselves, not just the row count —
    /// the single-event tests cover routing, but nothing covered the batch
    /// path's index writes.
    /// Two batches stamped the same millisecond (a clock step-back landing on an earlier scan's
    /// timestamp) carry the same cycle-local row indexes; both batches' rows must survive.
    #[test]
    fn two_batches_stamped_the_same_millisecond_keep_every_row() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = EventStore::new(dir.path().join("same-ms.redb")).expect("create event store");
        let ts = 1_700_000_000_000_u64;
        let batch = |ordinal: u64| -> Vec<IngestRecord> {
            (0..3_u32)
                .map(|row| {
                    let mut record = ProcessRecord::new(1, format!("p{ordinal}-{row}"));
                    record.collection_time =
                        chrono::DateTime::from_timestamp_millis(i64::try_from(ts).expect("fits"))
                            .expect("valid");
                    IngestRecord::new("c", (ordinal << 32) | u64::from(row), row, record)
                        .expect("record")
                })
                .collect()
        };
        store.put_batch(&batch(0)).expect("first batch");
        store.put_batch(&batch(1)).expect("second batch");

        assert_eq!(store.event_count().expect("count"), 6);
    }

    #[test]
    fn event_store_batch_indexes_every_record_across_buckets() {
        let temp_dir = tempdir().expect("Failed to create temp dir");
        let db_path = temp_dir.path().join("batch-index.redb");
        let store = EventStore::new(&db_path).expect("create event store");

        let hour = 3_600_000_u64;
        let base = hour.saturating_mul(200);
        let next = base.saturating_add(hour);

        let mut early = ProcessRecord::new(11, "early".to_owned());
        early.ppid = Some(crate::models::process::ProcessId::new(1));
        early.executable_hash =
            Some("abcdef0123456789abcdef0123456789ffffffffffffffffffffffffffffffff".to_owned());
        let late = ProcessRecord::new(22, "late".to_owned());

        let at = |mut record: ProcessRecord, ts_ms: u64| {
            record.collection_time =
                chrono::DateTime::from_timestamp_millis(i64::try_from(ts_ms).expect("ts fits i64"))
                    .expect("valid timestamp");
            record
        };
        let batch = vec![
            IngestRecord::new("c", 1, 1, at(early, base)).expect("early record"),
            IngestRecord::new("c", 2, 2, at(late, next)).expect("late record"),
        ];
        store.put_batch(&batch).expect("put batch");

        // Each record landed in its own bucket.
        assert_eq!(store.list_buckets().expect("buckets").len(), 2);
        assert_eq!(store.event_count().expect("count"), 2);

        // ...and each is reachable through the indexes the batch path wrote.
        assert_eq!(store.find_by_pid(11).expect("find 11").len(), 1);
        assert_eq!(store.find_by_pid(22).expect("find 22").len(), 1);
        let by_name = store.find_by_name("early").expect("find early");
        assert_eq!(by_name.len(), 1);
        assert_eq!(by_name.first().map(|r| r.pid.raw()), Some(11));

        // The parent-id posting is written from the batch path too.
        let postings = store.pid_postings(11).expect("postings");
        assert_eq!(postings, vec![(base, 1_u32)]);
    }

    #[test]
    fn event_store_scan_range_returns_window_ascending_across_buckets() {
        let temp_dir = tempdir().expect("Failed to create temp dir");
        let db_path = temp_dir.path().join("scan.redb");
        let store = EventStore::new(&db_path).expect("create event store");
        let hour = 3_600_000_u64;

        // hour 0: ts 1000, 2000; hour 1: ts hour+500; hour 5: ts 5*hour.
        store
            .put_event(1_000, 1, &ProcessRecord::new(1, "a".to_owned()))
            .expect("a");
        store
            .put_event(2_000, 2, &ProcessRecord::new(2, "b".to_owned()))
            .expect("b");
        store
            .put_event(
                hour.saturating_add(500),
                3,
                &ProcessRecord::new(3, "c".to_owned()),
            )
            .expect("c");
        store
            .put_event(
                hour.saturating_mul(5),
                4,
                &ProcessRecord::new(4, "d".to_owned()),
            )
            .expect("d");

        // Window [1500, hour+1000) spans hour 0 and hour 1: catches b and c, not a or d.
        let hits = store
            .scan_range(1_500, hour.saturating_add(1_000))
            .expect("scan");
        let names: Vec<&str> = hits.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["b", "c"],
            "in-window rows, ascending by (ts, seq)"
        );

        // Empty / inverted windows.
        assert_eq!(
            store.scan_range(10, 10).expect("empty"),
            Vec::<crate::models::process::ProcessRecord>::new()
        );
        assert_eq!(
            store.scan_range(5_000, 1_000).expect("inverted"),
            Vec::<crate::models::process::ProcessRecord>::new()
        );
    }

    #[test]
    fn event_store_pid_postings_returns_sorted_pointers() {
        let temp_dir = tempdir().expect("Failed to create temp dir");
        let db_path = temp_dir.path().join("postings.redb");
        let store = EventStore::new(&db_path).expect("create event store");
        let hour = 3_600_000_u64;

        // pid 7 appears at (hour, 9) and (0, 1) — postings must come back sorted.
        store
            .put_event(hour, 9, &ProcessRecord::new(7, "p".to_owned()))
            .expect("p1");
        store
            .put_event(100, 1, &ProcessRecord::new(7, "p".to_owned()))
            .expect("p2");
        store
            .put_event(100, 2, &ProcessRecord::new(8, "q".to_owned()))
            .expect("q");

        let postings = store.pid_postings(7).expect("postings");
        assert_eq!(
            postings,
            vec![(100, 1), (hour, 9)],
            "ascending (ts, seq) pointers"
        );
        assert_eq!(
            store.pid_postings(999).expect("miss"),
            Vec::<(u64, u32)>::new()
        );
    }

    #[test]
    fn event_store_build_mrc_resolves_parent_lineage_in_window() {
        let temp_dir = tempdir().expect("Failed to create temp dir");
        let db_path = temp_dir.path().join("mrc.redb");
        let store = EventStore::new(&db_path).expect("create event store");

        let now = 100_000_000_u64; // within one hourly bucket
        let mut parent = ProcessRecord::new(1, "init".to_owned());
        parent.ppid = None;
        let mut child = ProcessRecord::new(100, "bash".to_owned());
        child.ppid = Some(crate::models::process::ProcessId::new(1));
        store
            .put_event(now.saturating_sub(2_000), 1, &parent)
            .expect("parent");
        store
            .put_event(now.saturating_sub(1_000), 2, &child)
            .expect("child");

        let mrc = store.build_mrc(now).expect("build mrc");
        let bash = mrc.get(&100).expect("child in mrc");
        assert_eq!(bash.ppid, Some(1));
        assert_eq!(bash.parent_name.as_deref(), Some("init"));
    }

    // ---- Plain-table persistence (U9) -------------------------------------

    #[test]
    fn event_store_rules_persist_across_reopen() {
        // The headline "zero rules after restart" fix: a stored rule must survive
        // dropping and reopening the store.
        let temp_dir = tempdir().expect("temp dir");
        let db_path = temp_dir.path().join("events.redb");

        let rule = DetectionRule::new(
            crate::models::RuleId::new("apache-bash-spawn"),
            "Apache spawns bash",
            "Detects a bash child of an apache process",
            "SELECT 1",
            "lateral-movement",
            AlertSeverity::High,
        );
        let writer = EventStore::new(&db_path).expect("create store");
        writer.store_rule(&rule).expect("store rule");
        // Visible immediately within the same handle.
        assert_eq!(writer.get_all_rules().expect("all rules").len(), 1);
        drop(writer);

        // Reopen a fresh handle: the rule is still there (the actual regression).
        let store = EventStore::open(&db_path).expect("reopen store");
        let loaded = store.get_all_rules().expect("all rules after reopen");
        assert_eq!(loaded.len(), 1, "rule did not survive restart");
        assert_eq!(
            loaded.first().expect("one rule").id.raw(),
            "apache-bash-spawn"
        );

        let by_id = store
            .get_rule("apache-bash-spawn")
            .expect("get rule")
            .expect("rule present");
        assert_eq!(by_id, rule);
        assert!(
            store.get_rule("missing").expect("get miss").is_none(),
            "absent rule must read as None"
        );
    }

    #[test]
    fn event_store_store_rule_upserts_by_id() {
        let temp_dir = tempdir().expect("temp dir");
        let db_path = temp_dir.path().join("events.redb");
        let store = EventStore::new(&db_path).expect("create store");

        let v1 = DetectionRule::new(
            crate::models::RuleId::new("r1"),
            "first",
            "desc",
            "SELECT 1",
            "cat",
            AlertSeverity::Low,
        );
        let v2 = DetectionRule::new(
            crate::models::RuleId::new("r1"),
            "second",
            "desc",
            "SELECT 1",
            "cat",
            AlertSeverity::High,
        );
        store.store_rule(&v1).expect("store v1");
        store.store_rule(&v2).expect("store v2");

        // Same id → one row, latest wins.
        let all = store.get_all_rules().expect("all");
        assert_eq!(all.len(), 1);
        assert_eq!(all.first().expect("one rule").name, "second");
    }

    #[test]
    fn event_store_alerts_round_trip() {
        let temp_dir = tempdir().expect("temp dir");
        let db_path = temp_dir.path().join("events.redb");
        let writer = EventStore::new(&db_path).expect("create store");

        let proc = ProcessRecord::new(99, "suspect".to_owned());
        let alert = Alert::new(
            AlertSeverity::Critical,
            "lateral movement",
            "apache -> bash",
            "apache-bash-spawn",
            proc,
            Completeness::complete(),
        );
        writer.store_alert(&alert).expect("store alert");
        drop(writer);

        // Reopen a fresh handle to prove durability symmetric with rules/scans.
        let store = EventStore::open(&db_path).expect("reopen store");
        let fetched = store
            .get_alert(&alert.id.to_string())
            .expect("get alert")
            .expect("alert present");
        assert_eq!(fetched, alert);
        assert_eq!(store.get_all_alerts().expect("all alerts").len(), 1);
    }

    #[test]
    fn event_store_scans_persist_with_host_identity() {
        let temp_dir = tempdir().expect("temp dir");
        let db_path = temp_dir.path().join("events.redb");

        let mut system = SystemInfo::new();
        system.hostname = "edge-01".to_owned();
        system.os_name = "linux".to_owned();
        system.os_version = "6.1".to_owned();
        system.architecture = "aarch64".to_owned();
        // Volatile stats are present on SystemInfo but must NOT be folded in.
        system.cpu_cores = 8;
        system.total_memory = 16_000_000_000;

        let scan = ScanMetadata::new(
            "scan-001",
            chrono::Utc::now(),
            42,
            1234,
            ScanStatus::Completed,
            &system,
        );
        let writer = EventStore::new(&db_path).expect("create store");
        writer.store_scan(&scan).expect("store scan");
        drop(writer);

        let store = EventStore::open(&db_path).expect("reopen store");
        let loaded = store
            .get_scan("scan-001")
            .expect("get scan")
            .expect("scan present");
        // Host identity folded in.
        assert_eq!(loaded.hostname, "edge-01");
        assert_eq!(loaded.os_name, "linux");
        assert_eq!(loaded.os_version, "6.1");
        assert_eq!(loaded.architecture, "aarch64");
        // The scan carries identity, not the volatile stats (no such fields exist).
        assert_eq!(loaded.process_count, 42);
        assert_eq!(store.get_all_scans().expect("all scans").len(), 1);
    }

    #[test]
    fn event_store_plain_tables_empty_on_fresh_store() {
        let temp_dir = tempdir().expect("temp dir");
        let db_path = temp_dir.path().join("events.redb");
        let store = EventStore::new(&db_path).expect("create store");
        // Reads against never-created tables are empty, not errors.
        assert_eq!(
            store.get_all_rules().expect("rules"),
            Vec::<crate::models::rule::DetectionRule>::new()
        );
        assert_eq!(
            store.get_all_alerts().expect("alerts"),
            Vec::<crate::models::alert::Alert>::new()
        );
        assert_eq!(
            store.get_all_scans().expect("scans"),
            Vec::<crate::storage::ScanMetadata>::new()
        );
        assert!(store.get_rule("x").expect("rule").is_none());
    }

    #[test]
    fn test_database_creation_invalid_path() {
        // Test with a path that doesn't exist
        let invalid_path = Path::new("/nonexistent/path/test.db");
        let result = DatabaseManager::new(invalid_path);
        // This might succeed or fail depending on the system, but shouldn't panic
        let _ = result;
    }

    #[test]
    fn test_scan_metadata_creation() {
        let metadata = ScanMetadata {
            scan_id: "test-scan-1".to_owned(),
            timestamp: chrono::Utc::now(),
            process_count: 100,
            duration_ms: 5000,
            status: ScanStatus::Completed,
            error_message: None,
            hostname: "test-host".to_owned(),
            os_name: "linux".to_owned(),
            os_version: "1.0".to_owned(),
            architecture: "x86_64".to_owned(),
        };

        assert_eq!(metadata.scan_id, "test-scan-1");
        assert_eq!(metadata.process_count, 100);
        assert_eq!(metadata.duration_ms, 5000);
        assert_eq!(metadata.status, ScanStatus::Completed);
        assert!(metadata.error_message.is_none());
    }

    #[test]
    fn test_scan_metadata_with_error() {
        let metadata = ScanMetadata {
            scan_id: "test-scan-2".to_owned(),
            timestamp: chrono::Utc::now(),
            process_count: 0,
            duration_ms: 1000,
            status: ScanStatus::Failed,
            error_message: Some("Test error".to_owned()),
            hostname: "test-host".to_owned(),
            os_name: "linux".to_owned(),
            os_version: "1.0".to_owned(),
            architecture: "x86_64".to_owned(),
        };

        assert_eq!(metadata.status, ScanStatus::Failed);
        assert_eq!(metadata.error_message, Some("Test error".to_owned()));
    }

    #[test]
    fn test_scan_metadata_serialization() {
        let metadata = ScanMetadata {
            scan_id: "test-scan-3".to_owned(),
            timestamp: chrono::Utc::now(),
            process_count: 50,
            duration_ms: 2500,
            status: ScanStatus::InProgress,
            error_message: None,
            hostname: "test-host".to_owned(),
            os_name: "linux".to_owned(),
            os_version: "1.0".to_owned(),
            architecture: "x86_64".to_owned(),
        };

        let json = serde_json::to_string(&metadata).expect("Failed to serialize metadata");
        let deserialized: ScanMetadata =
            serde_json::from_str(&json).expect("Failed to deserialize metadata");

        assert_eq!(metadata.scan_id, deserialized.scan_id);
        assert_eq!(metadata.process_count, deserialized.process_count);
        assert_eq!(metadata.duration_ms, deserialized.duration_ms);
        assert_eq!(metadata.status, deserialized.status);
    }

    #[test]
    fn test_scan_status_variants() {
        let statuses = vec![
            ScanStatus::InProgress,
            ScanStatus::Completed,
            ScanStatus::Failed,
        ];

        for status in statuses {
            let json = serde_json::to_string(&status).expect("Failed to serialize status");
            let deserialized: ScanStatus =
                serde_json::from_str(&json).expect("Failed to deserialize status");
            assert_eq!(status, deserialized);
        }
    }

    #[test]
    fn test_database_stats_default() {
        let stats = DatabaseStats::default();
        assert_eq!(stats.processes, 0);
        assert_eq!(stats.rules, 0);
        assert_eq!(stats.alerts, 0);
        assert_eq!(stats.system_info, 0);
        assert_eq!(stats.scans, 0);
    }

    #[test]
    fn test_database_stats_creation() {
        let stats = DatabaseStats {
            processes: 100,
            rules: 10,
            alerts: 5,
            system_info: 1,
            scans: 50,
        };

        assert_eq!(stats.processes, 100);
        assert_eq!(stats.rules, 10);
        assert_eq!(stats.alerts, 5);
        assert_eq!(stats.system_info, 1);
        assert_eq!(stats.scans, 50);
    }

    #[test]
    fn test_database_stats_serialization() {
        let stats = DatabaseStats {
            processes: 100,
            rules: 10,
            alerts: 5,
            system_info: 1,
            scans: 50,
        };

        let json = serde_json::to_string(&stats).expect("Failed to serialize stats");
        let deserialized: DatabaseStats =
            serde_json::from_str(&json).expect("Failed to deserialize stats");
        assert_eq!(stats, deserialized);
    }

    #[test]
    fn test_storage_error_display() {
        let errors = vec![
            StorageError::TableNotFound {
                table: "test".to_owned(),
            },
            StorageError::RecordNotFound {
                id: "test-id".to_owned(),
            },
        ];

        for error in errors {
            let error_string = format!("{error}");
            assert_ne!(error_string, "");
        }
    }

    #[test]
    fn test_process_storage() {
        let temp_dir = tempdir().expect("Failed to create temp dir");
        let db_path = temp_dir.path().join("test.db");
        let manager = DatabaseManager::new(&db_path).expect("Failed to create database manager");

        let process = ProcessRecord::new(1234, "test-process".to_owned());

        // Test that store_process doesn't panic (currently stubbed)
        manager
            .store_process(1, &process)
            .expect("Failed to store process");

        // Test that get_process returns None (currently stubbed)
        let retrieved = manager.get_process(1).expect("Failed to get process");
        assert!(retrieved.is_none()); // Currently stubbed to return None
    }

    #[test]
    fn test_rule_storage() {
        let temp_dir = tempdir().expect("Failed to create temp dir");
        let db_path = temp_dir.path().join("test.db");
        let manager = DatabaseManager::new(&db_path).expect("Failed to create database manager");

        let rule = DetectionRule::new(
            "rule-1".to_owned(),
            "Test Rule".to_owned(),
            "Test detection rule".to_owned(),
            "SELECT * FROM processes WHERE name = 'test'".to_owned(),
            "test".to_owned(),
            AlertSeverity::Medium,
        );

        // Test that store_rule doesn't panic (currently stubbed)
        manager.store_rule(&rule).expect("Failed to store rule");

        // Test that get_rule returns None (currently stubbed)
        let retrieved = manager.get_rule("rule-1").expect("Failed to get rule");
        assert!(retrieved.is_none()); // Currently stubbed to return None
    }

    #[test]
    fn test_alert_storage() {
        let temp_dir = tempdir().expect("Failed to create temp dir");
        let db_path = temp_dir.path().join("test.db");
        let manager = DatabaseManager::new(&db_path).expect("Failed to create database manager");

        let process = ProcessRecord::new(1234, "test-process".to_owned());
        let alert = Alert::new(
            AlertSeverity::High,
            "Test Alert",
            "This is a test alert",
            "test-rule",
            process,
            Completeness::complete(),
        );

        // Test that store_alert doesn't panic (currently stubbed)
        manager
            .store_alert(1, &alert)
            .expect("Failed to store alert");

        // Test that get_alert returns None (currently stubbed)
        let retrieved = manager.get_alert(1).expect("Failed to get alert");
        assert!(retrieved.is_none()); // Currently stubbed to return None
    }

    #[test]
    fn test_get_all_alerts() {
        let temp_dir = tempdir().expect("Failed to create temp dir");
        let db_path = temp_dir.path().join("test.db");
        let manager = DatabaseManager::new(&db_path).expect("Failed to create database manager");

        // Test that get_all_alerts returns empty vector (currently stubbed)
        let alerts = manager.get_all_alerts().expect("Failed to get all alerts");
        assert_eq!(alerts, Vec::<crate::models::alert::Alert>::new());
    }

    #[test]
    fn test_system_info_storage() {
        let temp_dir = tempdir().expect("Failed to create temp dir");
        let db_path = temp_dir.path().join("test.db");
        let manager = DatabaseManager::new(&db_path).expect("Failed to create database manager");

        let system_info = SystemInfo {
            hostname: "test-host".to_owned(),
            os_name: "TestOS".to_owned(),
            os_version: "1.0".to_owned(),
            architecture: "x86_64".to_owned(),
            cpu_cores: 4,
            total_memory: 8192,
            uptime: 3600,
            capabilities: vec!["test_capability".to_owned()],
        };

        // Test that store_system_info doesn't panic (currently stubbed)
        manager
            .store_system_info(1, &system_info)
            .expect("Failed to store system info");

        // Test that get_latest_system_info returns None (currently stubbed)
        let retrieved = manager
            .get_latest_system_info()
            .expect("Failed to get latest system info");
        assert!(retrieved.is_none());
    }

    #[test]
    fn test_database_stats() {
        let temp_dir = tempdir().expect("Failed to create temp dir");
        let db_path = temp_dir.path().join("test.db");
        let manager = DatabaseManager::new(&db_path).expect("Failed to create database manager");

        let process = ProcessRecord::new(1234, "test-process".to_owned());

        // Test that store_process doesn't panic (currently stubbed)
        manager
            .store_process(1, &process)
            .expect("Failed to store process");

        // Test that get_stats returns default values (currently stubbed)
        let stats = manager.get_stats().expect("Failed to get stats");
        assert_eq!(stats.processes, 0); // Currently stubbed to return 0
    }

    #[test]
    fn test_database_manager_open() {
        let temp_dir = tempdir().expect("Failed to create temp dir");
        let db_path = temp_dir.path().join("test.db");

        // Create a database first
        let manager = DatabaseManager::new(&db_path).expect("Failed to create database manager");
        drop(manager); // Close the database so we can open it again

        // Now open the existing database
        let open_manager = DatabaseManager::open(&db_path).expect("Failed to open database");
        assert!(db_path.exists());

        // Test that we can call methods on the opened database
        let stats = open_manager.get_stats().expect("Failed to get stats");
        assert_eq!(stats.processes, 0);
    }

    #[test]
    fn test_batch_process_storage() {
        let temp_dir = tempdir().expect("Failed to create temp dir");
        let db_path = temp_dir.path().join("test.db");
        let manager = DatabaseManager::new(&db_path).expect("Failed to create database manager");

        let processes = vec![
            (1, ProcessRecord::new(1234, "process1".to_owned())),
            (2, ProcessRecord::new(5678, "process2".to_owned())),
            (3, ProcessRecord::new(9012, "process3".to_owned())),
        ];

        // Test that store_processes_batch doesn't panic (currently stubbed)
        manager
            .store_processes_batch(&processes)
            .expect("Failed to store processes batch");
    }

    #[test]
    fn test_get_all_processes() {
        let temp_dir = tempdir().expect("Failed to create temp dir");
        let db_path = temp_dir.path().join("test.db");
        let manager = DatabaseManager::new(&db_path).expect("Failed to create database manager");

        // Test that get_all_processes returns empty vector (currently stubbed)
        let processes = manager
            .get_all_processes()
            .expect("Failed to get all processes");
        assert_eq!(
            processes,
            Vec::<crate::models::process::ProcessRecord>::new()
        );
    }

    #[test]
    fn test_get_all_rules() {
        let temp_dir = tempdir().expect("Failed to create temp dir");
        let db_path = temp_dir.path().join("test.db");
        let manager = DatabaseManager::new(&db_path).expect("Failed to create database manager");

        // Test that get_all_rules returns empty vector (currently stubbed)
        let rules = manager.get_all_rules().expect("Failed to get all rules");
        assert_eq!(rules, Vec::<crate::models::rule::DetectionRule>::new());
    }

    #[test]
    fn test_scan_metadata_storage() {
        let temp_dir = tempdir().expect("Failed to create temp dir");
        let db_path = temp_dir.path().join("test.db");
        let manager = DatabaseManager::new(&db_path).expect("Failed to create database manager");

        let metadata = ScanMetadata {
            scan_id: "test-scan".to_owned(),
            timestamp: chrono::Utc::now(),
            process_count: 100,
            duration_ms: 5000,
            status: ScanStatus::Completed,
            error_message: None,
            hostname: "test-host".to_owned(),
            os_name: "linux".to_owned(),
            os_version: "1.0".to_owned(),
            architecture: "x86_64".to_owned(),
        };

        // Test that store_scan_metadata doesn't panic (currently stubbed)
        manager
            .store_scan_metadata(1, &metadata)
            .expect("Failed to store scan metadata");

        // Test that get_scan_metadata returns None (currently stubbed)
        let retrieved = manager
            .get_scan_metadata(1)
            .expect("Failed to get scan metadata");
        assert!(retrieved.is_none());
    }

    #[test]
    fn test_get_all_scan_metadata() {
        let temp_dir = tempdir().expect("Failed to create temp dir");
        let db_path = temp_dir.path().join("test.db");
        let manager = DatabaseManager::new(&db_path).expect("Failed to create database manager");

        // Test that get_all_scan_metadata returns empty vector (currently stubbed)
        let metadata = manager
            .get_all_scan_metadata()
            .expect("Failed to get scan metadata");
        assert_eq!(metadata, Vec::<crate::storage::ScanMetadata>::new());
    }

    #[test]
    fn test_cleanup_old_data() {
        let temp_dir = tempdir().expect("Failed to create temp dir");
        let db_path = temp_dir.path().join("test.db");
        let manager = DatabaseManager::new(&db_path).expect("Failed to create database manager");

        // Test that cleanup_old_data returns 0 (currently stubbed)
        let cleaned = manager
            .cleanup_old_data(30)
            .expect("Failed to cleanup old data");
        assert_eq!(cleaned, 0);
    }

    #[test]
    fn test_storage_error_friendly_variants() {
        // Test the new friendly error variants
        let missing_dir_error = StorageError::MissingDirectory {
            dir: "/tmp/missing".into(),
            source: Some(std::io::Error::other("test io error")),
        };
        let missing_dir_msg = format!("{missing_dir_error}");
        assert!(missing_dir_msg.contains("Database directory"));
        assert!(missing_dir_msg.contains("does not exist"));
        assert!(missing_dir_msg.contains("/tmp/missing"));

        let not_dir_error = StorageError::NotADirectory {
            path: "/tmp/file".into(),
        };
        let not_dir_msg = format!("{not_dir_error}");
        assert!(not_dir_msg.contains("is not a directory"));
        assert!(not_dir_msg.contains("/tmp/file"));
    }

    #[test]
    fn test_storage_error_from_serialization_error() {
        // Test that StorageError can be created from serde_json::Error
        let json_error = serde_json::from_str::<serde_json::Value>("invalid json")
            .expect_err("Expected JSON error");
        let storage_error = StorageError::from(json_error);
        assert!(format!("{storage_error}").contains("Serialization error"));
    }

    #[test]
    fn test_scan_metadata_with_all_fields() {
        let metadata = ScanMetadata {
            scan_id: "comprehensive-scan".to_owned(),
            timestamp: chrono::Utc::now(),
            process_count: 1000,
            duration_ms: 10000,
            status: ScanStatus::InProgress,
            error_message: Some("Test error message".to_owned()),
            hostname: "test-host".to_owned(),
            os_name: "linux".to_owned(),
            os_version: "1.0".to_owned(),
            architecture: "x86_64".to_owned(),
        };

        assert_eq!(metadata.scan_id, "comprehensive-scan");
        assert_eq!(metadata.process_count, 1000);
        assert_eq!(metadata.duration_ms, 10000);
        assert_eq!(metadata.status, ScanStatus::InProgress);
        assert_eq!(
            metadata.error_message,
            Some("Test error message".to_owned())
        );
    }

    #[test]
    fn test_database_stats_with_all_fields() {
        let stats = DatabaseStats {
            processes: 1000,
            rules: 50,
            alerts: 25,
            system_info: 5,
            scans: 100,
        };

        assert_eq!(stats.processes, 1000);
        assert_eq!(stats.rules, 50);
        assert_eq!(stats.alerts, 25);
        assert_eq!(stats.system_info, 5);
        assert_eq!(stats.scans, 100);
    }

    #[test]
    fn test_database_stats_clone() {
        let stats = DatabaseStats {
            processes: 100,
            rules: 10,
            alerts: 5,
            system_info: 1,
            scans: 50,
        };

        let cloned_stats = stats.clone();
        assert_eq!(stats, cloned_stats);
    }

    #[test]
    fn test_scan_metadata_clone() {
        let metadata = ScanMetadata {
            scan_id: "test-scan".to_owned(),
            timestamp: chrono::Utc::now(),
            process_count: 100,
            duration_ms: 5000,
            status: ScanStatus::Completed,
            error_message: None,
            hostname: "test-host".to_owned(),
            os_name: "linux".to_owned(),
            os_version: "1.0".to_owned(),
            architecture: "x86_64".to_owned(),
        };

        let cloned_metadata = metadata.clone();
        assert_eq!(metadata, cloned_metadata);
    }

    #[test]
    fn test_scan_status_clone() {
        let status = ScanStatus::InProgress;
        let cloned_status = status.clone();
        assert_eq!(status, cloned_status);
    }

    /// The evaluated-through mark is absent on a fresh store, round-trips, never moves backwards,
    /// and survives a reopen, which is what a restart reads.
    #[test]
    fn evaluated_through_mark_round_trips_and_only_advances() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db_path = dir.path().join("cursor.redb");
        let store = EventStore::new(&db_path).expect("create event store");
        assert_eq!(
            store.evaluated_through_ms("procmond").expect("read mark"),
            None
        );

        store
            .set_evaluated_through_ms("procmond", 5_000)
            .expect("set mark");
        store
            .set_evaluated_through_ms("procmond", 4_000)
            .expect("set mark");
        assert_eq!(
            store.evaluated_through_ms("procmond").expect("read mark"),
            Some(5_000)
        );
        assert_eq!(
            store.evaluated_through_ms("other").expect("read mark"),
            None
        );
        drop(store);

        let reopened = EventStore::open(&db_path).expect("reopen store");
        assert_eq!(
            reopened
                .evaluated_through_ms("procmond")
                .expect("read mark"),
            Some(5_000)
        );
    }
}
