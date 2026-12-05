//! Verification of real ledger files: untouched, tampered, rebuilt and truncated.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::missing_const_for_fn,
    clippy::unused_self,
    clippy::semicolon_outside_block,
    clippy::integer_division,
    clippy::wildcard_enum_match_arm,
    reason = "fixtures index and count fixed-size vectors"
)]

mod audit_verify_support;

use std::collections::BTreeSet;

use redb::ReadableTable;

use audit_verify_support::{
    Choice, Spec, Workspace, change_entry, consistent, create_bare, edit, failure, interval,
    reader, run, write_rows,
};
use daemoneye_lib::audit::LedgerReadError;
use daemoneye_lib::audit::checkpoint::{Checkpoint, SignatureVerdict};
use daemoneye_lib::audit::entry::{Entry, GapReason, Kind};
use daemoneye_lib::audit::merkle::Frontier;
use daemoneye_lib::audit::reader::{LedgerReader, ReaderError};
use daemoneye_lib::audit::signing::SigningState;
use daemoneye_lib::audit::verify::{
    CAVEAT, Check, CheckpointSigning, ProofAnchor, TrustedDisagreement, Verification, VerifyError,
    VerifyOptions, export_checkpoint, prove,
};

const SHORT: u64 = 50;
const ENTRY: u64 = 20;

fn long() -> u64 {
    2 * interval() + 10
}

#[test]
fn payload_hash_altered_fails_as_entry_hash() {
    let ws = Workspace::new();
    let path = ws.ledger("a.redb", Spec::signed(SHORT));
    consistent(&path);
    change_entry(&path, ENTRY, |entry| entry.payload_hash[0] ^= 1);
    assert_eq!(
        failure(run(&path, &VerifyOptions::new())),
        (ENTRY, Check::EntryHash)
    );
}

#[test]
fn entry_rewritten_with_fresh_hashes_fails_at_the_next_chain_link() {
    let ws = Workspace::new();
    let rows = ws.build_rows(Spec::signed(SHORT));
    let path = ws.path("a.redb");
    write_rows(&path, &rows);
    consistent(&path);
    let mut before = Frontier::new();
    for entry in rows.entries.iter().take(20) {
        before.append(entry.ledger_leaf()).unwrap();
    }
    let kind = Kind::Gap {
        missed: 9_999,
        reason: GapReason::LedgerUnavailable,
    };
    let (rewritten, _after) = Entry::next(rows.entries.get(19), kind, 1_000, &before).unwrap();
    rewritten.verify_self().unwrap();
    edit(&path, |ledger, _checkpoints| {
        ledger
            .insert(ENTRY, rewritten.encode().unwrap().as_slice())
            .unwrap();
    });
    assert_eq!(
        failure(run(&path, &VerifyOptions::new())),
        (ENTRY + 1, Check::ChainLink)
    );
}

#[test]
fn entries_rebuilt_under_an_old_checkpoint_fail_at_that_checkpoint() {
    let ws = Workspace::new();
    let original = ws.build_rows(Spec::signed(long()));
    let mut rebuilt = ws.build_rows(Spec {
        salt_from: interval() / 2,
        ..Spec::signed(long())
    });
    let path = ws.path("a.redb");
    write_rows(&path, &original);
    consistent(&path);
    // Entries from half an interval on are rebuilt with correct hashes, links and roots, but
    // the checkpoints are the originals.
    rebuilt.checkpoints = original.checkpoints;
    let tampered = ws.path("b.redb");
    write_rows(&tampered, &rebuilt);
    assert_eq!(
        failure(run(&tampered, &VerifyOptions::new())),
        (interval(), Check::CheckpointRoot)
    );
}

#[test]
fn removed_entry_fails_as_sequence_gap_at_the_next_one() {
    let ws = Workspace::new();
    let path = ws.ledger("a.redb", Spec::signed(SHORT));
    consistent(&path);
    edit(&path, |ledger, _checkpoints| {
        ledger.remove(ENTRY).unwrap();
    });
    assert_eq!(
        failure(run(&path, &VerifyOptions::new())),
        (ENTRY + 1, Check::SequenceGap)
    );
}

#[test]
fn recorded_root_altered_fails_as_merkle_root() {
    let ws = Workspace::new();
    let path = ws.ledger("a.redb", Spec::signed(SHORT));
    consistent(&path);
    change_entry(&path, ENTRY, |entry| entry.root[0] ^= 1);
    assert_eq!(
        failure(run(&path, &VerifyOptions::new())),
        (ENTRY, Check::MerkleRoot)
    );
}

#[test]
fn checkpoint_signature_altered_fails_as_checkpoint_signature() {
    let ws = Workspace::new();
    let path = ws.ledger("a.redb", Spec::signed(long()));
    consistent(&path);
    edit(&path, |_ledger, checkpoints| {
        let mut checkpoint =
            Checkpoint::decode(checkpoints.get(interval()).unwrap().unwrap().value()).unwrap();
        let SigningState::Signed {
            ref mut signature, ..
        } = checkpoint.signing
        else {
            panic!("checkpoint is not signed");
        };
        signature[0] ^= 1;
        checkpoints
            .insert(interval(), checkpoint.encode().unwrap().as_slice())
            .unwrap();
    });
    assert_eq!(
        failure(run(&path, &VerifyOptions::new())),
        (interval(), Check::CheckpointSignature)
    );
}

#[test]
fn garbage_entry_row_fails_as_entry_hash() {
    let ws = Workspace::new();
    let path = ws.ledger("a.redb", Spec::signed(SHORT));
    consistent(&path);
    edit(&path, |ledger, _checkpoints| {
        ledger.insert(ENTRY, [0xff_u8; 12].as_slice()).unwrap();
    });
    assert_eq!(
        failure(run(&path, &VerifyOptions::new())),
        (ENTRY, Check::EntryHash)
    );
}

#[test]
fn garbage_checkpoint_row_fails_as_checkpoint_root() {
    let ws = Workspace::new();
    let path = ws.ledger("a.redb", Spec::signed(long()));
    consistent(&path);
    edit(&path, |_ledger, checkpoints| {
        checkpoints
            .insert(interval(), [0xff_u8; 5].as_slice())
            .unwrap();
    });
    assert_eq!(
        failure(run(&path, &VerifyOptions::new())),
        (interval(), Check::CheckpointRoot)
    );
}

#[test]
fn checkpoint_beyond_the_last_entry_fails_as_checkpoint_root() {
    let ws = Workspace::new();
    let path = ws.ledger("a.redb", Spec::signed(long()));
    let last = long();
    let extra = ws.build_rows(Spec::signed(3 * interval()));
    let stray = extra.checkpoints.last().unwrap().clone();
    consistent(&path);
    edit(&path, |_ledger, checkpoints| {
        checkpoints
            .insert(stray.tree_size, stray.encode().unwrap().as_slice())
            .unwrap();
    });
    assert!(stray.tree_size > last);
    assert_eq!(
        failure(run(&path, &VerifyOptions::new())),
        (stray.tree_size, Check::CheckpointRoot)
    );
}

#[test]
fn untouched_ledger_is_consistent_and_reports_the_caveat() {
    let ws = Workspace::new();
    let path = ws.ledger("a.redb", Spec::signed(long()));
    let report = consistent(&path);
    assert_eq!(report.entry_count, long());
    assert_ne!(report.caveat(), "");
    assert_eq!(report.caveat(), CAVEAT);
    let latest = report.latest_checkpoint().unwrap();
    assert_eq!(latest.tree_size, 2 * interval());
    assert_eq!(
        latest.signing,
        CheckpointSigning::Signed {
            key_id: ws.key_id(0)
        }
    );
    assert_eq!(report.key_changes, Vec::<u64>::new());
    assert_eq!(report.signing_downgrades, Vec::<u64>::new());
}

#[test]
fn trusted_checkpoint_from_the_same_ledger_stays_consistent() {
    let ws = Workspace::new();
    let path = ws.ledger("a.redb", Spec::signed(long()));
    let blob = export_checkpoint(&reader(&path), interval()).unwrap();
    let verdict = run(&path, &VerifyOptions::new().with_trusted_checkpoint(&blob));
    assert!(
        matches!(verdict, Verification::Consistent(_)),
        "got {verdict:?}"
    );
}

#[test]
fn trusted_checkpoint_with_a_foreign_root_is_a_mismatch() {
    let ws = Workspace::new();
    let path = ws.ledger("a.redb", Spec::signed(long()));
    let other = ws.ledger(
        "other.redb",
        Spec {
            salt_from: 0,
            ..Spec::signed(long())
        },
    );
    let blob = export_checkpoint(&reader(&other), interval()).unwrap();
    let verdict = run(&path, &VerifyOptions::new().with_trusted_checkpoint(&blob));
    let Verification::TrustedDisagreement { disagreement, .. } = verdict else {
        panic!("expected a trusted disagreement, got {verdict:?}");
    };
    assert_eq!(
        disagreement,
        TrustedDisagreement::RootMismatch {
            tree_size: interval()
        }
    );
}

#[test]
fn trusted_checkpoint_with_a_bad_signature_is_an_error_not_a_ledger_failure() {
    let ws = Workspace::new();
    let path = ws.ledger("a.redb", Spec::signed(long()));
    let mut blob = export_checkpoint(&reader(&path), interval()).unwrap();
    let SigningState::Signed {
        ref mut signature, ..
    } = blob.signing
    else {
        panic!("blob is not signed");
    };
    signature[0] ^= 1;
    assert_eq!(blob.verify(), SignatureVerdict::BadSignature);
    let outcome = daemoneye_lib::audit::verify::verify(
        &reader(&path),
        &VerifyOptions::new().with_trusted_checkpoint(&blob),
    );
    assert!(
        matches!(outcome, Err(VerifyError::TrustedCheckpointInvalid)),
        "got {outcome:?}"
    );
}

#[test]
fn ledger_rebuilt_under_a_new_key_is_consistent_until_the_old_key_is_trusted() {
    let ws = Workspace::new();
    let original = ws.ledger("a.redb", Spec::signed(long()));
    let trusted = VerifyOptions::new().with_trusted_key_id(ws.key_id(0));
    assert!(matches!(
        run(&original, &trusted),
        Verification::Consistent(_)
    ));
    let rebuilt = ws.ledger(
        "b.redb",
        Spec {
            choose: |_size| Choice::Key(1),
            ..Spec::signed(long())
        },
    );
    let report = consistent(&rebuilt);
    let keys: BTreeSet<_> = report
        .checkpoints
        .iter()
        .map(|summary| format!("{:?}", summary.signing))
        .collect();
    assert_eq!(keys.len(), 1);
    assert_eq!(
        failure(run(&rebuilt, &trusted)),
        (interval(), Check::CheckpointKey)
    );
}

#[test]
fn key_change_part_way_is_reported_at_the_first_checkpoint_of_the_new_key() {
    let ws = Workspace::new();
    let path = ws.ledger(
        "a.redb",
        Spec {
            choose: |size| {
                if size <= 64 {
                    Choice::Key(0)
                } else {
                    Choice::Key(1)
                }
            },
            ..Spec::signed(3 * interval() + 5)
        },
    );
    let report = consistent(&path);
    assert_eq!(report.key_changes, vec![2 * interval()]);
    assert_eq!(report.signing_downgrades, Vec::<u64>::new());
}

#[test]
fn signing_turned_off_part_way_is_reported_once_at_the_first_unsigned_checkpoint() {
    let ws = Workspace::new();
    let path = ws.ledger(
        "a.redb",
        Spec {
            choose: |size| {
                if size <= 64 {
                    Choice::Key(0)
                } else {
                    Choice::Config
                }
            },
            ..Spec::signed(3 * interval() + 5)
        },
    );
    let report = consistent(&path);
    assert_eq!(report.signing_downgrades, vec![2 * interval()]);
    assert_eq!(report.key_changes, Vec::<u64>::new());
}

#[test]
fn ledger_unsigned_by_configuration_throughout_has_no_downgrade() {
    let ws = Workspace::new();
    let path = ws.ledger(
        "a.redb",
        Spec {
            choose: |_size| Choice::Config,
            ..Spec::signed(long())
        },
    );
    let report = consistent(&path);
    assert_eq!(report.signing_downgrades, Vec::<u64>::new());
    assert_eq!(
        report.latest_checkpoint().unwrap().signing,
        CheckpointSigning::UnsignedByConfig
    );
    // Someone who brought a key must not be told an unsigned ledger is signed by it.
    let trusted = VerifyOptions::new().with_trusted_key_id(ws.key_id(0));
    assert_eq!(
        failure(run(&path, &trusted)),
        (interval(), Check::CheckpointKey)
    );
}

#[test]
fn trusted_key_with_no_checkpoint_in_the_ledger_is_a_disagreement() {
    let ws = Workspace::new();
    // Short of the first checkpoint: no row in the ledger is signed by anyone.
    let short = ws.ledger("short.redb", Spec::signed(interval() - 1));
    assert_eq!(consistent(&short).checkpoints.len(), 0);

    let trusted = VerifyOptions::new().with_trusted_key_id(ws.key_id(0));
    let Verification::TrustedDisagreement { disagreement, .. } = run(&short, &trusted) else {
        panic!("a key-pinned run that met no checkpoint must not be consistent");
    };
    assert_eq!(
        disagreement,
        TrustedDisagreement::NoCheckpointForTrustedKey {
            ledger_entries: interval() - 1
        }
    );

    // With a checkpoint signed by that key, the same options are consistent.
    let long_enough = ws.ledger("long.redb", Spec::signed(interval()));
    assert!(matches!(
        run(&long_enough, &trusted),
        Verification::Consistent(_)
    ));
}

#[test]
fn truncated_ledger_is_consistent_alone_but_shorter_than_a_trusted_checkpoint() {
    let ws = Workspace::new();
    let original = ws.ledger("a.redb", Spec::signed(long()));
    let blob = export_checkpoint(&reader(&original), 2 * interval()).unwrap();
    let cut = ws.ledger("cut.redb", Spec::signed(interval() + 10));
    consistent(&cut);
    let verdict = run(&cut, &VerifyOptions::new().with_trusted_checkpoint(&blob));
    let Verification::TrustedDisagreement { disagreement, .. } = verdict else {
        panic!("expected a trusted disagreement, got {verdict:?}");
    };
    assert_eq!(
        disagreement,
        TrustedDisagreement::LedgerShorter {
            ledger_entries: interval() + 10,
            trusted_tree_size: 2 * interval(),
        }
    );
}

#[test]
fn earlier_timestamp_is_noted_but_consistent() {
    let ws = Workspace::new();
    let path = ws.ledger(
        "a.redb",
        Spec {
            regress_at: Some(30),
            ..Spec::signed(SHORT)
        },
    );
    let report = consistent(&path);
    assert_eq!(report.timestamp_regressions, vec![30]);
    assert_eq!(report.timestamp_regression_count, 1);
}

#[test]
fn proofs_verify_against_the_current_root_and_against_a_checkpoint() {
    let ws = Workspace::new();
    let path = ws.ledger("a.redb", Spec::signed(long()));
    let report = consistent(&path);
    let handle = reader(&path);
    for seq in 0..long() {
        let proof = prove(&handle, seq, ProofAnchor::CurrentRoot).unwrap();
        assert!(proof.verify(), "proof for {seq} does not verify");
        assert_eq!(proof.root, report.final_root);
    }
    let checkpoint_root = handle.checkpoint(interval()).unwrap().unwrap().root;
    for seq in 0..interval() {
        let proof = prove(&handle, seq, ProofAnchor::Checkpoint(interval())).unwrap();
        assert!(proof.verify(), "checkpoint proof for {seq} does not verify");
        assert_eq!(proof.root, checkpoint_root);
    }
    let beyond = prove(&handle, interval(), ProofAnchor::Checkpoint(interval()));
    assert!(
        matches!(beyond, Err(VerifyError::SequenceOutOfRange { .. })),
        "got {beyond:?}"
    );
    let missing = prove(&handle, 0, ProofAnchor::Checkpoint(interval() + 1));
    assert!(
        matches!(missing, Err(VerifyError::NoCheckpoint { .. })),
        "got {missing:?}"
    );
    let past_end = prove(&handle, long(), ProofAnchor::CurrentRoot);
    assert!(
        matches!(past_end, Err(VerifyError::SequenceOutOfRange { .. })),
        "got {past_end:?}"
    );
}

#[test]
fn exported_checkpoint_verifies_alone_and_matches_the_stored_one() {
    let ws = Workspace::new();
    let path = ws.ledger("a.redb", Spec::signed(long()));
    let handle = reader(&path);
    let blob = export_checkpoint(&handle, interval()).unwrap();
    assert_eq!(
        blob.verify(),
        SignatureVerdict::ValidSigned {
            key_id: ws.key_id(0)
        }
    );
    assert_eq!(
        blob,
        handle.checkpoint(interval()).unwrap().unwrap().export()
    );
    let missing = export_checkpoint(&handle, interval() + 1);
    assert!(
        matches!(missing, Err(VerifyError::NoCheckpoint { .. })),
        "got {missing:?}"
    );
}

#[test]
fn empty_ledgers_verify_with_zero_entries() {
    let ws = Workspace::new();
    let written = ws.ledger("empty.redb", Spec::signed(0));
    let bare = ws.path("bare.redb");
    create_bare(&bare);
    for path in [written, bare] {
        let report = consistent(&path);
        assert_eq!(report.entry_count, 0);
        assert_eq!(report.checkpoints, Vec::new());
    }
}

#[test]
fn missing_file_surfaces_as_missing() {
    let ws = Workspace::new();
    let outcome = LedgerReader::open(&ws.path("absent.redb"));
    assert!(
        matches!(outcome, Err(ReaderError::Open(LedgerReadError::Missing))),
        "got {outcome:?}"
    );
}
