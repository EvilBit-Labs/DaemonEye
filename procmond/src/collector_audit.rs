//! The collector's side of the audit ledger: what it records, and when.

use daemoneye_lib::audit::entry::{Action, GapReason, Privileges};
use daemoneye_lib::audit::event_hash::EventType;
use daemoneye_lib::audit::merkle::{Frontier, Hash};
use tracing::{error, warn};

use crate::audit_writer::projection::{event_type, projection};
use crate::audit_writer::{AuditWriter, WriterState};
use crate::lifecycle::ProcessLifecycleEvent;
use crate::wal::WalEntry;

/// The events one collection cycle wrote to the WAL, in sequence order.
#[derive(Debug, Default)]
pub struct CycleBatch {
    first_seq: u64,
    last_seq: u64,
    tree: Frontier,
}

impl CycleBatch {
    /// Adds the next event. Sequences must arrive in increasing order, as the WAL assigns them.
    pub fn push(&mut self, sequence: u64, leaf: Hash) {
        if let Err(e) = self.tree.append(leaf) {
            error!(sequence, error = %e, "Audit batch cannot hold another event");
            return;
        }
        if self.tree.leaf_count() == 1 {
            self.first_seq = sequence;
        }
        self.last_seq = sequence;
    }

    fn of_wal_entries(mut entries: Vec<WalEntry>) -> Self {
        entries.sort_unstable_by_key(|entry| entry.sequence);
        let mut batch = Self::default();
        for entry in entries {
            // No recorded type is a legacy entry, redelivered as a start and so hashed as one.
            // An unrecognised type is left out, as `replay_wal` skips it: hashing it as a start
            // would record a type the WAL never stored.
            let kind = match entry.event_type.as_deref().map(event_type) {
                None => EventType::Start,
                Some(Some(kind)) => kind,
                Some(None) => {
                    error!(
                        sequence = entry.sequence,
                        "Leaving a WAL entry with an unrecognised event type out of the audit batch"
                    );
                    continue;
                }
            };
            batch.push(
                entry.sequence,
                projection(entry.sequence, &entry.event, kind).leaf(),
            );
        }
        batch
    }
}

/// BLAKE3 of an executable hash together with its algorithm name.
fn content_id(algorithm: Option<&str>, hash: &str) -> Hash {
    let algorithm_name = algorithm.unwrap_or_default();
    *blake3::hash(format!("{algorithm_name}:{hash}").as_bytes()).as_bytes()
}

/// The action recording that a running process's executable changed on disk.
#[must_use]
pub fn integrity_drift(previous: (Option<&str>, &str), current: (Option<&str>, &str)) -> Action {
    Action::IntegrityDriftReported {
        subject: content_id(previous.0, previous.1),
        observed: content_id(current.0, current.1),
    }
}

/// The drift action for a lifecycle event, if it is a change of a running process's executable
/// hash with a hash known on both sides.
#[must_use]
pub fn drift_action(event: &ProcessLifecycleEvent) -> Option<Action> {
    let ProcessLifecycleEvent::Modified {
        ref previous,
        ref current,
        ref modified_fields,
        ..
    } = *event
    else {
        return None;
    };
    if !modified_fields.iter().any(|f| f == "executable_hash") {
        return None;
    }
    Some(integrity_drift(
        (
            previous.hash_algorithm.as_deref(),
            previous.executable_hash.as_deref()?,
        ),
        (
            current.hash_algorithm.as_deref(),
            current.executable_hash.as_deref()?,
        ),
    ))
}

/// The action recording that a configuration update arrived; it holds no configuration value.
#[must_use]
pub fn config_update(rendered_config: &str) -> Action {
    Action::ConfigUpdateReceived {
        config_hash: *blake3::hash(rendered_config.as_bytes()).as_bytes(),
    }
}

/// Owns the writer and keeps its disk writes off the async threads.
pub struct CollectorAudit {
    /// `None` only after a write task was lost.
    writer: Option<AuditWriter>,
}

impl std::fmt::Debug for CollectorAudit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CollectorAudit")
            .field("degraded", &self.degraded())
            .finish()
    }
}

impl CollectorAudit {
    /// Records the start of this process and the privileges it detected. `None` means
    /// detection failed, so no privileges entry is written: an empty one would attest that
    /// the process holds none.
    #[must_use]
    pub fn start(mut writer: AuditWriter, privilege_names: Option<Vec<String>>) -> Self {
        // A failed append is counted by the writer and shows in `degraded`.
        let _started = writer.append_action(Action::ProcessStart {
            pid: std::process::id(),
        });
        match privilege_names.map(Privileges::new) {
            Some(Ok(privileges)) => {
                let _recorded = writer.append_action(Action::PrivilegesDetected { privileges });
            }
            Some(Err(e)) => warn!(error = %e, "Detected privileges do not fit an audit entry"),
            None => warn!("Privilege detection failed; the audit ledger records no privileges"),
        }
        Self {
            writer: Some(writer),
        }
    }

    /// The last WAL sequence the ledger committed.
    #[must_use]
    pub fn last_wal_seq(&self) -> Option<u64> {
        self.writer.as_ref().and_then(AuditWriter::last_wal_seq)
    }

    /// The sequence the WAL must keep its files above. A ledger that is not committing holds
    /// nothing back, so its failure cannot grow the WAL without limit.
    #[must_use]
    pub fn wal_retention_bound(&self) -> u64 {
        if self.degraded().is_some() {
            return u64::MAX;
        }
        self.last_wal_seq().unwrap_or(0)
    }

    /// Why the ledger is not committing, or `None` when it is.
    #[must_use]
    pub fn degraded(&self) -> Option<String> {
        match self.writer.as_ref().map(AuditWriter::state) {
            None => Some("audit ledger writer was lost".to_owned()),
            Some(WriterState::Committing) => None,
            Some(WriterState::Failing { missed }) => {
                Some(format!("audit ledger: {missed} commits failed"))
            }
            Some(WriterState::Refusing(reason)) => Some(format!("audit ledger refused: {reason}")),
        }
    }

    async fn write<F>(&mut self, what: &'static str, work: F)
    where
        F: FnOnce(&mut AuditWriter) -> Result<(), crate::audit_writer::AppendError>
            + Send
            + 'static,
    {
        let Some(mut writer) = self.writer.take() else {
            error!(what, "Audit ledger writer is gone; this was not recorded");
            return;
        };
        let joined = tokio::task::spawn_blocking(move || {
            let outcome = work(&mut writer);
            (writer, outcome)
        })
        .await;
        match joined {
            Ok((returned, outcome)) => {
                if let Err(e) = outcome {
                    error!(what, error = %e, "Audit ledger did not record this");
                }
                self.writer = Some(returned);
            }
            Err(e) => error!(what, error = %e, "Audit ledger write task was lost"),
        }
    }

    /// Records one action.
    pub async fn action(&mut self, action: Action) {
        self.write("action", move |writer| writer.append_action(action))
            .await;
    }

    /// Records the events of one cycle; a cycle that wrote none records nothing.
    pub async fn batch(&mut self, batch: CycleBatch) {
        self.append_batch(batch, false).await;
    }

    /// Records, as one recovered batch, the WAL entries no earlier batch covered.
    pub async fn recover(&mut self, wal_entries: Vec<WalEntry>) {
        let committed = self.last_wal_seq();
        let uncovered = wal_entries
            .into_iter()
            .filter(|entry| committed.is_none_or(|last| entry.sequence > last))
            .collect();
        self.append_batch(CycleBatch::of_wal_entries(uncovered), true)
            .await;
    }

    /// Records WAL files that were quarantined; they may hold events no batch covers.
    pub async fn wal_files_quarantined(&mut self, files: u64) {
        if files == 0 {
            return;
        }
        self.write("gap", move |writer| {
            writer.append_gap(files, GapReason::WalFileQuarantined)
        })
        .await;
    }

    async fn append_batch(&mut self, batch: CycleBatch, recovered: bool) {
        let count = batch.tree.leaf_count();
        if count == 0 {
            return;
        }
        let root = batch.tree.root();
        self.write("batch", move |writer| {
            writer.append_batch(batch.first_seq, batch.last_seq, count, root, recovered)
        })
        .await;
    }

    /// Records a clean stop, then writes the final checkpoint.
    pub async fn stop(&mut self) {
        self.write("stop", |writer| {
            writer.append_action(Action::CleanStop {
                pid: std::process::id(),
            })?;
            writer.checkpoint_now()
        })
        .await;
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use std::time::SystemTime;

    use collector_core::event::ProcessEvent;

    use super::*;

    fn snapshot(hash: Option<&str>) -> Box<crate::lifecycle::ProcessSnapshot> {
        Box::new(
            ProcessEvent {
                pid: 7,
                ppid: None,
                name: "tool".to_owned(),
                executable_path: Some("/usr/bin/tool".to_owned()),
                command_line: Vec::new(),
                start_time: None,
                cpu_usage: None,
                memory_usage: None,
                executable_hash: hash.map(str::to_owned),
                hash_algorithm: hash.map(|_| "sha256".to_owned()),
                user_id: None,
                accessible: true,
                file_exists: true,
                timestamp: SystemTime::now(),
                platform_metadata: None,
            }
            .into(),
        )
    }

    fn modified(before: Option<&str>, after: Option<&str>, field: &str) -> ProcessLifecycleEvent {
        ProcessLifecycleEvent::Modified {
            previous: snapshot(before),
            current: snapshot(after),
            detected_at: SystemTime::now(),
            modified_fields: vec![field.to_owned()],
        }
    }

    #[test]
    fn drift_is_recorded_only_for_a_changed_hash_known_on_both_sides() {
        assert_eq!(
            drift_action(&modified(Some("aa"), Some("bb"), "executable_hash")),
            Some(integrity_drift(
                (Some("sha256"), "aa"),
                (Some("sha256"), "bb")
            ))
        );
        assert_eq!(
            drift_action(&modified(Some("aa"), Some("bb"), "name")),
            None
        );
        assert_eq!(
            drift_action(&modified(None, Some("bb"), "executable_hash")),
            None
        );
    }

    fn wal_entry(sequence: u64, event_type: Option<&str>) -> WalEntry {
        let mut event = ProcessEvent::from(*snapshot(None));
        event.timestamp = SystemTime::UNIX_EPOCH;
        WalEntry {
            sequence,
            event,
            checksum: 0,
            event_type: event_type.map(str::to_owned),
        }
    }

    #[test]
    fn recovery_hashes_legacy_entries_as_starts_and_leaves_out_unknown_types() {
        let batch = CycleBatch::of_wal_entries(vec![
            wal_entry(3, Some("start")),
            wal_entry(2, Some("not-a-type")),
            wal_entry(1, None),
        ]);
        let legacy_and_start = CycleBatch::of_wal_entries(vec![
            wal_entry(1, Some("start")),
            wal_entry(3, Some("start")),
        ]);

        assert_eq!(batch.tree.leaf_count(), 2);
        assert_eq!((batch.first_seq, batch.last_seq), (1, 3));
        assert_eq!(batch.tree.root(), legacy_and_start.tree.root());
    }

    #[tokio::test]
    async fn degraded_until_an_append_succeeds() {
        let dir = tempfile::TempDir::new().unwrap();
        let writer = AuditWriter::open(&dir.path().join("audit.redb"), false);
        let mut audit = CollectorAudit::start(writer, Some(Vec::new()));
        assert_eq!(audit.degraded(), None);

        audit.writer.as_ref().unwrap().fail_next_commits(1);
        audit.action(config_update("a")).await;
        assert_eq!(
            audit.degraded().as_deref(),
            Some("audit ledger: 1 commits failed")
        );

        audit.action(config_update("b")).await;
        assert_eq!(audit.degraded(), None);
    }

    #[tokio::test]
    async fn quarantined_files_write_one_gap_and_none_write_nothing() {
        let dir = tempfile::TempDir::new().unwrap();
        let writer = AuditWriter::open(&dir.path().join("audit.redb"), false);
        let mut audit = CollectorAudit::start(writer, Some(Vec::new()));
        let root = |a: &CollectorAudit| a.writer.as_ref().unwrap().root();
        let before = root(&audit);

        audit.wal_files_quarantined(0).await;
        assert_eq!(root(&audit), before);

        audit.wal_files_quarantined(2).await;
        assert_ne!(root(&audit), before);
    }
}
