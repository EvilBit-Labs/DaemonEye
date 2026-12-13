#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    clippy::as_conversions
)]

use std::fs;
use std::path::{Path, PathBuf};

use daemoneye_lib::audit::checkpoint::{
    CHECKPOINT_INTERVAL, Checkpoint, CheckpointVerdict, SignatureVerdict,
};
use daemoneye_lib::audit::entry::{Action, Entry, GENESIS_PREV_HASH, GapReason, Kind};
use daemoneye_lib::audit::merkle::Frontier;
use daemoneye_lib::audit::open_ledger_read_only;
use daemoneye_lib::audit::reader::LedgerReader;
use daemoneye_lib::audit::signing::SigningState;
use daemoneye_lib::audit::tables::{AUDIT_CHECKPOINTS, AUDIT_FRONTIER, AUDIT_LEDGER, AUDIT_META};
use daemoneye_lib::audit::verify::{ProofAnchor, Verification, VerifyOptions, prove, verify};
use redb::{ReadableDatabase as _, ReadableTable as _};
use tempfile::TempDir;

use super::{AppendError, AuditWriter, META_LAST_WAL_SEQ, RefuseReason, WriterState};

const READ_CACHE: usize = 1024 * 1024;

fn ledger_path(dir: &TempDir) -> PathBuf {
    dir.path().join("audit.redb")
}

fn key_file(path: &Path) -> PathBuf {
    super::open::key_path(path)
}

fn start(pid: u32) -> Action {
    Action::ProcessStart { pid }
}

fn entries(path: &Path) -> Vec<Entry> {
    let db = open_ledger_read_only(path, READ_CACHE).unwrap();
    let table = db.begin_read().unwrap().open_table(AUDIT_LEDGER).unwrap();
    table
        .iter()
        .unwrap()
        .map(|row| Entry::decode(row.unwrap().1.value()).unwrap())
        .collect()
}

fn checkpoints(path: &Path) -> Vec<Checkpoint> {
    let db = open_ledger_read_only(path, READ_CACHE).unwrap();
    let table = db
        .begin_read()
        .unwrap()
        .open_table(AUDIT_CHECKPOINTS)
        .unwrap();
    table
        .iter()
        .unwrap()
        .map(|row| Checkpoint::decode(row.unwrap().1.value()).unwrap())
        .collect()
}

fn append_n(writer: &mut AuditWriter, count: u32) {
    for pid in 0..count {
        writer.append_action(start(pid)).unwrap();
    }
}

#[test]
fn hundred_entries_chain_and_roots_agree() {
    let dir = TempDir::new().unwrap();
    let path = ledger_path(&dir);
    let mut writer = AuditWriter::open(&path, true);
    // Seq 0 is the key-created entry the open wrote; the other 99 are appended here.
    append_n(&mut writer, 99);
    let all = entries(&path);
    assert_eq!(all.len(), 100);
    assert!(matches!(
        all[0].kind,
        Kind::Action(Action::SigningKeyCreated { .. })
    ));
    let mut tree = Frontier::new();
    let mut prev = GENESIS_PREV_HASH;
    for (index, entry) in all.iter().enumerate() {
        assert_eq!(entry.seq, index as u64, "sequence layout");
        assert_eq!(entry.prev_hash, prev, "prev hash at {index}");
        entry.verify_self().unwrap();
        tree.append(entry.ledger_leaf()).unwrap();
        assert_eq!(entry.root, tree.root(), "root at {index}");
        prev = entry.entry_hash;
    }
    assert_eq!(writer.tree_size(), Some(100));
    assert_eq!(writer.root(), Some(tree.root()));
}

/// The writer and the verifier live in different crates; this is where they must agree.
#[test]
fn verifier_accepts_what_the_writer_wrote_and_proves_an_entry() {
    let dir = TempDir::new().unwrap();
    let path = ledger_path(&dir);
    let mut writer = AuditWriter::open(&path, true);
    append_n(&mut writer, 149);
    writer.append_batch(10, 19, 10, [7; 32], false).unwrap();
    writer.checkpoint_now().unwrap();
    // Read while the writer is still live, as the agent will.
    let reader = LedgerReader::open(&path).unwrap();
    let Verification::Consistent(report) = verify(&reader, &VerifyOptions::new()).unwrap() else {
        panic!("writer output did not verify");
    };
    assert_eq!(report.entry_count, 151);
    assert_eq!(Some(report.final_root), writer.root());
    assert_eq!(report.checkpoints.len(), 3);
    assert_eq!(report.key_changes, Vec::<u64>::new());
    let proof = prove(&reader, 70, ProofAnchor::CurrentRoot).unwrap();
    assert!(proof.verify());
    assert_eq!(proof.root, report.final_root);
}

#[test]
fn checkpoints_at_interval_and_shutdown_are_signed_by_one_key() {
    let dir = TempDir::new().unwrap();
    let path = ledger_path(&dir);
    let mut writer = AuditWriter::open(&path, true);
    append_n(&mut writer, 149);
    writer.checkpoint_now().unwrap();
    writer.checkpoint_now().unwrap();
    let sizes: Vec<u64> = checkpoints(&path).iter().map(|c| c.tree_size).collect();
    assert_eq!(
        sizes,
        vec![CHECKPOINT_INTERVAL, CHECKPOINT_INTERVAL * 2, 150]
    );
    let mut key_ids = Vec::new();
    for checkpoint in checkpoints(&path) {
        let CheckpointVerdict::Signature(SignatureVerdict::ValidSigned { key_id }) =
            checkpoint.verify()
        else {
            panic!("checkpoint not signed");
        };
        key_ids.push(key_id);
    }
    key_ids.dedup();
    assert_eq!(key_ids.len(), 1);
}

#[test]
fn clean_reopen_continues_with_same_root_and_wal_sequence() {
    let dir = TempDir::new().unwrap();
    let path = ledger_path(&dir);
    let mut writer = AuditWriter::open(&path, false);
    append_n(&mut writer, 3);
    writer.append_batch(10, 19, 10, [7; 32], false).unwrap();
    writer.checkpoint_now().unwrap();
    let (root, size) = (writer.root(), writer.tree_size());
    drop(writer);

    let mut reopened = AuditWriter::open(&path, false);
    assert_eq!(reopened.state(), WriterState::Committing);
    assert_eq!((reopened.root(), reopened.tree_size()), (root, size));
    assert_eq!(reopened.last_wal_seq(), Some(19));
    reopened.append_action(start(9)).unwrap();
    assert_eq!(entries(&path).last().unwrap().seq, 4);
}

#[test]
fn writer_dropped_without_shutdown_checkpoint_reopens_and_continues() {
    let dir = TempDir::new().unwrap();
    let path = ledger_path(&dir);
    let mut writer = AuditWriter::open(&path, true);
    append_n(&mut writer, 70);
    drop(writer);
    let mut reopened = AuditWriter::open(&path, true);
    assert_eq!(reopened.state(), WriterState::Committing);
    assert_eq!(reopened.tree_size(), Some(71));
    reopened.append_action(start(1)).unwrap();
    assert_eq!(entries(&path).len(), 72);
}

fn rewrite_frontier(path: &Path, frontier: &Frontier) {
    let db = redb::Database::open(path).unwrap();
    let txn = db.begin_write().unwrap();
    let bytes = postcard::to_allocvec(frontier).unwrap();
    txn.open_table(AUDIT_FRONTIER)
        .unwrap()
        .insert((), bytes.as_slice())
        .unwrap();
    txn.commit().unwrap();
}

#[test]
fn altered_frontier_refuses_and_leaves_file_untouched() {
    let dir = TempDir::new().unwrap();
    let path = ledger_path(&dir);
    let mut writer = AuditWriter::open(&path, false);
    append_n(&mut writer, 5);
    drop(writer);
    let mut forged = Frontier::new();
    forged.append([9; 32]).unwrap();
    rewrite_frontier(&path, &forged);

    let before = fs::read(&path).unwrap();
    let mut refused = AuditWriter::open(&path, false);
    assert_eq!(
        refused.state(),
        WriterState::Refusing(RefuseReason::Inconsistent)
    );
    assert!(matches!(
        refused.append_action(start(1)),
        Err(AppendError::Refusing(RefuseReason::Inconsistent))
    ));
    assert!(matches!(
        refused.checkpoint_now(),
        Err(AppendError::Refusing(RefuseReason::Inconsistent))
    ));
    assert_eq!(
        refused.state(),
        WriterState::Refusing(RefuseReason::Inconsistent)
    );
    drop(refused);
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[test]
fn file_that_is_not_a_database_refuses_and_is_untouched() {
    let dir = TempDir::new().unwrap();
    let path = ledger_path(&dir);
    fs::write(&path, vec![0x5a_u8; 4096]).unwrap();
    let writer = AuditWriter::open(&path, true);
    assert!(matches!(writer.state(), WriterState::Refusing(_)));
    assert_eq!(fs::read(&path).unwrap(), vec![0x5a_u8; 4096]);
    assert!(!key_file(&path).exists());
}

#[test]
fn empty_existing_file_refuses_and_is_untouched() {
    let dir = TempDir::new().unwrap();
    let path = ledger_path(&dir);
    fs::write(&path, b"").unwrap();
    let writer = AuditWriter::open(&path, true);
    assert!(matches!(writer.state(), WriterState::Refusing(_)));
    assert_eq!(fs::read(&path).unwrap(), Vec::<u8>::new());
}

fn tamper_entry(path: &Path, seq: u64) {
    let db = redb::Database::open(path).unwrap();
    let txn = db.begin_write().unwrap();
    let mut table = txn.open_table(AUDIT_LEDGER).unwrap();
    let mut entry = Entry::decode(table.get(seq).unwrap().unwrap().value()).unwrap();
    entry.ts_ms += 1;
    let bytes = entry.encode().unwrap();
    table.insert(seq, bytes.as_slice()).unwrap();
    drop(table);
    txn.commit().unwrap();
}

#[test]
fn altered_entry_after_latest_checkpoint_refuses() {
    let dir = TempDir::new().unwrap();
    let path = ledger_path(&dir);
    let mut writer = AuditWriter::open(&path, false);
    append_n(&mut writer, 70);
    drop(writer);
    tamper_entry(&path, 66);
    let tampered = AuditWriter::open(&path, false);
    assert_eq!(
        tampered.state(),
        WriterState::Refusing(RefuseReason::Inconsistent)
    );
}

#[test]
fn injected_failures_are_counted_then_a_gap_entry_precedes_the_next_append() {
    let dir = TempDir::new().unwrap();
    let path = ledger_path(&dir);
    let mut writer = AuditWriter::open(&path, false);
    append_n(&mut writer, 2);
    writer.fail_next_commits(2);

    assert!(matches!(
        writer.append_action(start(1)),
        Err(AppendError::Failed(_))
    ));
    assert_eq!(writer.state(), WriterState::Failing { missed: 1 });
    assert!(writer.append_action(start(2)).is_err());
    assert_eq!(writer.state(), WriterState::Failing { missed: 2 });
    assert_eq!(entries(&path).len(), 2, "failed commits leave no rows");

    writer.append_action(start(3)).unwrap();
    assert_eq!(writer.state(), WriterState::Committing);
    let all = entries(&path);
    assert_eq!(all.len(), 4);
    assert_eq!(
        all[2].kind,
        Kind::Gap {
            missed: 2,
            reason: GapReason::CommitFailed
        }
    );
    assert_eq!(all[3].kind, Kind::Action(start(3)));
}

#[test]
fn an_explicit_gap_is_committed_with_its_reason() {
    let dir = TempDir::new().unwrap();
    let path = ledger_path(&dir);
    let mut writer = AuditWriter::open(&path, false);
    let before = entries(&path).len();

    writer.append_gap(2, GapReason::WalFileQuarantined).unwrap();

    let all = entries(&path);
    assert_eq!(all.len(), before + 1);
    assert_eq!(
        all[before].kind,
        Kind::Gap {
            missed: 2,
            reason: GapReason::WalFileQuarantined
        }
    );
}

#[test]
fn deleted_key_on_non_empty_ledger_records_failure_and_signs_unsigned() {
    let dir = TempDir::new().unwrap();
    let path = ledger_path(&dir);
    let mut writer = AuditWriter::open(&path, true);
    append_n(&mut writer, 9);
    drop(writer);
    fs::remove_file(key_file(&path)).unwrap();

    let mut reopened = AuditWriter::open(&path, true);
    assert_eq!(reopened.state(), WriterState::Committing);
    assert!(!key_file(&path).exists());
    let all = entries(&path);
    assert_eq!(all.len(), 11);
    assert_eq!(all[10].kind, Kind::Action(Action::SigningKeyFailed));
    reopened.checkpoint_now().unwrap();
    let last = checkpoints(&path).pop().unwrap();
    assert_eq!(last.signing, SigningState::UnsignedKeyFailed);
}

#[test]
fn signing_disabled_writes_unsigned_by_config_and_no_key() {
    let dir = TempDir::new().unwrap();
    let path = ledger_path(&dir);
    let mut writer = AuditWriter::open(&path, false);
    append_n(&mut writer, 3);
    writer.checkpoint_now().unwrap();
    assert!(!key_file(&path).exists());
    assert_eq!(
        checkpoints(&path).pop().unwrap().signing,
        SigningState::UnsignedByConfig
    );
    assert_eq!(entries(&path).len(), 3);
}

#[test]
fn second_writer_is_refused_as_locked_and_first_keeps_working() {
    let dir = TempDir::new().unwrap();
    let path = ledger_path(&dir);
    let mut first = AuditWriter::open(&path, false);
    first.append_action(start(1)).unwrap();
    let second = AuditWriter::open(&path, false);
    assert_eq!(second.state(), WriterState::Refusing(RefuseReason::Locked));
    first.append_action(start(2)).unwrap();
    assert_eq!(first.state(), WriterState::Committing);
    assert_eq!(first.tree_size(), Some(2));
    let meta_ok = open_ledger_read_only(&path, READ_CACHE)
        .unwrap()
        .begin_read()
        .unwrap()
        .open_table(AUDIT_META)
        .unwrap()
        .get(META_LAST_WAL_SEQ)
        .unwrap()
        .is_none();
    assert!(
        meta_ok,
        "no batch was committed, so no WAL sequence is stored"
    );
}

#[cfg(unix)]
mod unix_mode {
    use std::os::unix::fs::PermissionsExt as _;
    use std::process::Command;

    use super::*;

    const CHILD_PATH_ENV: &str = "AUDIT_WRITER_UMASK_CHILD_PATH";

    /// Re-executed by the umask tests under a different process umask; never runs on its own.
    #[test]
    #[ignore = "child process of the umask tests"]
    fn umask_child() {
        let path = PathBuf::from(std::env::var(CHILD_PATH_ENV).unwrap());
        let writer = AuditWriter::open(&path, false);
        assert_eq!(writer.state(), WriterState::Committing);
    }

    fn mode_after_create_under_umask(umask: &str) -> u32 {
        let dir = TempDir::new().unwrap();
        let path = ledger_path(&dir);
        let status = Command::new("sh")
            .arg("-c")
            .arg(r#"umask "$1" && exec "$2" --exact audit_writer::tests::unix_mode::umask_child --ignored"#)
            .arg("sh")
            .arg(umask)
            .arg(std::env::current_exe().unwrap())
            .env(CHILD_PATH_ENV, &path)
            .status()
            .unwrap();
        assert!(status.success(), "child under umask {umask} failed");
        fs::metadata(&path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn ledger_is_0640_under_a_strict_umask() {
        assert_eq!(mode_after_create_under_umask("077"), 0o640);
    }

    #[test]
    fn ledger_is_0640_under_a_zero_umask() {
        assert_eq!(mode_after_create_under_umask("000"), 0o640);
    }
}
