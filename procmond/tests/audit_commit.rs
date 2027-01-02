//! What the collector commits to the audit ledger, checked against the WAL it committed from.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::as_conversions,
    clippy::cast_lossless,
    clippy::collapsible_if,
    clippy::doc_markdown,
    clippy::equatable_if_let,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::integer_division,
    clippy::items_after_statements,
    clippy::map_unwrap_or,
    clippy::missing_assert_message,
    clippy::needless_pass_by_value,
    clippy::panic,
    clippy::pattern_type_mismatch,
    clippy::print_stdout,
    clippy::semicolon_outside_block,
    clippy::shadow_reuse,
    clippy::shadow_unrelated,
    clippy::str_to_string,
    clippy::uninlined_format_args,
    clippy::unwrap_used,
    clippy::use_debug,
    clippy::wildcard_enum_match_arm,
    dead_code
)]

mod common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use common::{create_isolated_connector, create_test_event};
use daemoneye_lib::audit::entry::{Action, Entry, Kind};
use daemoneye_lib::audit::event_hash::{BatchCheck, EventProjection, EventType, check_batch};
use daemoneye_lib::audit::reader::LedgerReader;
use daemoneye_lib::audit::verify::{Verification, VerifyOptions, verify};
use procmond::audit_writer::AuditWriter;
use procmond::audit_writer::projection::{event_type, projection};
use procmond::collector_audit::{CollectorAudit, CycleBatch, config_update, integrity_drift};
use procmond::event_bus_connector::{EventBusConnector, ProcessEventType};
use procmond::monitor_collector::{ActorHandle, ProcmondMonitorCollector, ProcmondMonitorConfig};
use procmond::wal::WalEntry;
use tempfile::TempDir;
use tokio::sync::mpsc;

fn ledger_path(dir: &TempDir) -> PathBuf {
    dir.path().join("audit.redb")
}

/// Signing is off so the first entry is the start action, not the key record.
fn started(path: &Path) -> CollectorAudit {
    CollectorAudit::start(
        AuditWriter::open(path, false),
        Some(vec!["cap_a".to_owned()]),
    )
}

#[test]
fn failed_privilege_detection_writes_no_privileges_entry() {
    let dir = TempDir::new().unwrap();
    let path = ledger_path(&dir);

    drop(CollectorAudit::start(AuditWriter::open(&path, false), None));

    let recorded = entries(&path);
    let kinds: Vec<&Kind> = recorded.iter().map(|entry| &entry.kind).collect();
    assert!(matches!(
        kinds.as_slice(),
        [Kind::Action(Action::ProcessStart { .. })]
    ));
}

fn entries(path: &Path) -> Vec<Entry> {
    let reader = LedgerReader::open(path).unwrap();
    assert!(matches!(
        verify(&reader, &VerifyOptions::new()).unwrap(),
        Verification::Consistent(_)
    ));
    reader
        .entries(0)
        .map(|row| Entry::decode(&row.unwrap().1).unwrap())
        .collect()
}

fn projections(wal: &[WalEntry], first: u64, last: u64) -> Vec<EventProjection> {
    wal.iter()
        .filter(|entry| (first..=last).contains(&entry.sequence))
        .map(|entry| {
            let kind = event_type(entry.event_type.as_deref().unwrap()).unwrap();
            projection(entry.sequence, &entry.event, kind)
        })
        .collect()
}

/// Publishes `pids` as one cycle and returns the batch the cycle would commit.
async fn cycle(connector: &mut EventBusConnector, pids: std::ops::Range<u32>) -> CycleBatch {
    let mut batch = CycleBatch::default();
    for pid in pids {
        let published = connector
            .publish_hashed(create_test_event(pid), ProcessEventType::Start)
            .await
            .unwrap();
        batch.push(published.sequence, published.leaf);
    }
    batch
}

#[tokio::test]
async fn cycle_commits_one_batch_that_matches_the_wal() {
    let dir = TempDir::new().unwrap();
    let path = ledger_path(&dir);
    // No broker: every event is buffered, and must be in the batch all the same.
    let (mut connector, _wal_dir) = create_isolated_connector().await;
    let mut audit = started(&path);
    // Nothing committed yet: the WAL holds everything.
    assert_eq!(audit.wal_retention_bound(), 0);

    let batch = cycle(&mut connector, 100..105).await;
    audit.batch(batch).await;
    // A cycle that published nothing commits nothing.
    audit.batch(CycleBatch::default()).await;
    assert_eq!(audit.degraded(), None);
    let wal = connector.wal_entries().await.unwrap();
    assert_eq!(audit.wal_retention_bound(), wal.last().unwrap().sequence);
    drop(audit);

    let batches: Vec<Kind> = entries(&path)
        .into_iter()
        .map(|entry| entry.kind)
        .filter(|kind| matches!(kind, Kind::Batch { .. }))
        .collect();
    let [
        Kind::Batch {
            first_seq,
            last_seq,
            count,
            batch_root,
            recovered,
        },
    ] = batches.as_slice()
    else {
        panic!("expected exactly one batch, got {batches:?}");
    };
    assert_eq!((*count, *recovered), (5, false));
    assert_eq!(*first_seq, wal.first().unwrap().sequence);
    assert_eq!(*last_seq, wal.last().unwrap().sequence);
    assert_eq!(
        check_batch(*count, batch_root, projections(&wal, *first_seq, *last_seq)).unwrap(),
        BatchCheck::Match
    );
}

#[tokio::test]
async fn leaf_is_over_the_sanitised_event() {
    let (mut connector, _wal_dir) = create_isolated_connector().await;
    let mut raw = create_test_event(7);
    raw.command_line = vec![
        "tool".to_owned(),
        "--password".to_owned(),
        "hunter2".to_owned(),
    ];

    let published = connector
        .publish_hashed(raw.clone(), ProcessEventType::Start)
        .await
        .unwrap();

    let wal = connector.wal_entries().await.unwrap();
    let stored = &wal[0].event;
    assert_ne!(stored.command_line, raw.command_line);
    assert_eq!(
        published.leaf,
        projection(published.sequence, stored, EventType::Start).leaf()
    );
    assert_ne!(
        published.leaf,
        projection(published.sequence, &raw, EventType::Start).leaf()
    );
}

#[tokio::test]
async fn restart_commits_uncovered_wal_entries_as_one_recovered_batch() {
    let dir = TempDir::new().unwrap();
    let path = ledger_path(&dir);
    let wal_dir = TempDir::new().unwrap();

    // First run: one committed cycle, then three WAL writes and no batch.
    let mut connector = EventBusConnector::new(wal_dir.path().to_path_buf())
        .await
        .unwrap();
    let mut audit = started(&path);
    let committed = cycle(&mut connector, 1..3).await;
    audit.batch(committed).await;
    let lost = cycle(&mut connector, 10..13).await;
    drop((lost, audit, connector));

    // Second run.
    let mut connector = EventBusConnector::new(wal_dir.path().to_path_buf())
        .await
        .unwrap();
    let mut audit = started(&path);
    audit.recover(connector.wal_entries().await.unwrap()).await;
    assert_eq!(
        audit.wal_retention_bound(),
        connector
            .wal_entries()
            .await
            .unwrap()
            .last()
            .unwrap()
            .sequence
    );
    let next = cycle(&mut connector, 20..21).await;
    audit.batch(next).await;
    drop(audit);

    let wal = connector.wal_entries().await.unwrap();
    let batches: Vec<(u64, u64, u64, bool)> = entries(&path)
        .into_iter()
        .filter_map(|entry| match entry.kind {
            Kind::Batch {
                first_seq,
                last_seq,
                count,
                batch_root,
                recovered,
            } => {
                assert_eq!(
                    check_batch(count, &batch_root, projections(&wal, first_seq, last_seq))
                        .unwrap(),
                    BatchCheck::Match
                );
                Some((first_seq, last_seq, count, recovered))
            }
            Kind::Action(_) | Kind::Gap { .. } => None,
        })
        .collect();
    let seqs: Vec<u64> = wal.iter().map(|entry| entry.sequence).collect();
    assert_eq!(
        batches,
        vec![
            (seqs[0], seqs[1], 2, false),
            (seqs[2], seqs[4], 3, true),
            (seqs[5], seqs[5], 1, false),
        ]
    );
}

#[tokio::test]
async fn sequence_floor_survives_an_emptied_wal_directory() {
    let (mut connector, _wal_dir) = create_isolated_connector().await;

    connector.raise_sequence_floor(501);
    let first = connector
        .publish_hashed(create_test_event(1), ProcessEventType::Start)
        .await
        .unwrap();
    // A floor below the current sequence changes nothing.
    connector.raise_sequence_floor(3);
    let second = connector
        .publish_hashed(create_test_event(2), ProcessEventType::Start)
        .await
        .unwrap();

    assert_eq!((first.sequence, second.sequence), (501, 502));
}

#[test]
fn drift_and_config_actions_hold_hashes_only() {
    let drift = integrity_drift((Some("sha256"), "aa"), (Some("sha256"), "bb"));
    let Action::IntegrityDriftReported { subject, observed } = drift else {
        panic!("not a drift action");
    };
    assert_ne!(subject, observed);
    assert_eq!(
        drift,
        integrity_drift((Some("sha256"), "aa"), (Some("sha256"), "bb"))
    );

    let Action::ConfigUpdateReceived { config_hash } = config_update("interval = 30") else {
        panic!("not a config action");
    };
    assert_eq!(config_hash, *blake3::hash(b"interval = 30").as_bytes());
}

#[tokio::test]
async fn refused_ledger_reports_degraded_and_does_not_stop_writes() {
    let dir = TempDir::new().unwrap();
    let path = ledger_path(&dir);
    std::fs::write(&path, b"not a ledger").unwrap();

    let mut audit = started(&path);
    let (mut connector, _wal_dir) = create_isolated_connector().await;
    let batch = cycle(&mut connector, 1..3).await;
    audit.batch(batch).await;

    assert!(
        audit
            .degraded()
            .unwrap()
            .starts_with("audit ledger refused")
    );
    assert_eq!(audit.wal_retention_bound(), u64::MAX);
    assert_eq!(connector.wal_entries().await.unwrap().len(), 2);
}

async fn wait_for_cycles(handle: &ActorHandle, at_least: u64) {
    let reached = async {
        while handle.health_check().await.unwrap().collection_cycles < at_least {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(120), reached)
        .await
        .expect("collection cycles did not run");
}

#[tokio::test]
async fn start_cycle_and_clean_stop_are_recorded_in_order() {
    let dir = TempDir::new().unwrap();
    let path = ledger_path(&dir);
    let (connector, _wal_dir) = create_isolated_connector().await;

    let (handle, receiver) = ProcmondMonitorCollector::create_channel();
    let mut config = ProcmondMonitorConfig::default();
    config.base_config.collection_interval = Duration::from_secs(1);
    let mut collector = ProcmondMonitorCollector::new(config.clone(), receiver).unwrap();
    collector.set_audit(started(&path));
    collector.set_event_bus_connector(connector);

    let (event_tx, mut event_rx) = mpsc::channel(1000);
    let drain = tokio::spawn(async move { while event_rx.recv().await.is_some() {} });
    let actor = tokio::spawn(collector.run(event_tx));

    handle.begin_monitoring().unwrap();
    // The first cycle is the baseline; a process started after it is a start event later.
    wait_for_cycles(&handle, 1).await;
    handle.update_config(config).await.unwrap();
    #[cfg(unix)]
    let mut child = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .unwrap();
    wait_for_cycles(&handle, 3).await;
    #[cfg(unix)]
    {
        child.kill().unwrap();
        child.wait().unwrap();
    }
    handle.graceful_shutdown().await.unwrap();
    actor.await.unwrap().unwrap();
    drain.abort();

    let recorded = entries(&path);
    let kinds: Vec<&Kind> = recorded.iter().map(|entry| &entry.kind).collect();
    assert!(matches!(
        kinds.as_slice(),
        [
            Kind::Action(Action::ProcessStart { .. }),
            Kind::Action(Action::PrivilegesDetected { .. }),
            ..,
            Kind::Action(Action::CleanStop { .. }),
        ]
    ));
    assert!(
        kinds
            .iter()
            .any(|kind| matches!(kind, Kind::Action(Action::ConfigUpdateReceived { .. })))
    );
    #[cfg(unix)]
    assert!(kinds.iter().any(|kind| matches!(kind, Kind::Batch { .. })));

    let reader = LedgerReader::open(&path).unwrap();
    let last = reader.latest_checkpoint().unwrap().unwrap();
    assert_eq!(last.tree_size, recorded.len() as u64);
}
