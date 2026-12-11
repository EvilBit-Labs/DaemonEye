//! Golden bytes and hashes for ledger entries and recorded events, and the batch check.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::string_slice,
    reason = "fixtures index vectors and hex strings of known length"
)]

use std::fmt::Write as _;

use daemoneye_lib::audit::entry::{
    Action, Entry, EntryError, GENESIS_PREV_HASH, GapReason, Kind, MAX_PRIVILEGE_LEN,
    MAX_PRIVILEGES, Privileges,
};
use daemoneye_lib::audit::event_hash::{
    BatchCheck, EventProjection, EventType, batch_root, check_batch,
};
use daemoneye_lib::audit::merkle::{Frontier, Hash, empty_root};

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut out, byte| {
        write!(out, "{byte:02x}").unwrap();
        out
    })
}

fn full_event() -> EventProjection {
    EventProjection {
        wal_sequence: 7,
        event_type: EventType::Start,
        pid: 4242,
        ppid: Some(1),
        name: "bash".to_owned(),
        executable_path: Some("/bin/bash".to_owned()),
        command_line: Some("bash -c id".to_owned()),
        start_time_ns: Some(1_700_000_000_123_456_789),
        executable_hash: Some("ab".repeat(32)),
        hash_algorithm: Some("sha256".to_owned()),
        collection_time_ns: 1_700_000_001_000_000_000,
    }
}

const fn bare_event() -> EventProjection {
    EventProjection {
        wal_sequence: 0,
        event_type: EventType::Stop,
        pid: 1,
        ppid: None,
        name: String::new(),
        executable_path: None,
        command_line: None,
        start_time_ns: None,
        executable_hash: None,
        hash_algorithm: None,
        collection_time_ns: 0,
    }
}

fn kinds() -> Vec<Kind> {
    vec![
        Kind::Batch {
            first_seq: 10,
            last_seq: 19,
            count: 10,
            batch_root: [0x11; 32],
            recovered: false,
        },
        Kind::Batch {
            first_seq: 20,
            last_seq: 20,
            count: 1,
            batch_root: [0x22; 32],
            recovered: true,
        },
        Kind::Action(Action::ProcessStart { pid: 4242 }),
        Kind::Action(Action::CleanStop { pid: 4242 }),
        Kind::Action(Action::PrivilegesDetected {
            privileges: Privileges::new(vec!["root".to_owned(), "cap_sys_ptrace".to_owned()])
                .unwrap(),
        }),
        Kind::Action(Action::ConfigUpdateReceived {
            config_hash: [0x33; 32],
        }),
        Kind::Action(Action::IntegrityDriftReported {
            subject: [0x44; 32],
            observed: [0x55; 32],
        }),
        Kind::Action(Action::SigningKeyCreated { key_id: [0x66; 32] }),
        Kind::Action(Action::SigningKeyFailed),
        Kind::Gap {
            missed: 3,
            reason: GapReason::CommitFailed,
        },
        Kind::Gap {
            missed: 1,
            reason: GapReason::LedgerUnavailable,
        },
        Kind::Gap {
            missed: 2,
            reason: GapReason::WalFileQuarantined,
        },
    ]
}

/// Builds a chain with one entry per kind, at fixed timestamps.
fn chain(kinds: Vec<Kind>) -> Vec<Entry> {
    let mut entries: Vec<Entry> = Vec::new();
    let mut tree = Frontier::new();
    for (index, kind) in kinds.into_iter().enumerate() {
        let ts = 1_700_000_000_000 + i64::try_from(index).unwrap();
        let (entry, after) = Entry::next(entries.last(), kind, ts, &tree).unwrap();
        tree = after;
        entries.push(entry);
    }
    entries
}

#[test]
fn entries_encode_to_the_committed_bytes_and_decode_back() {
    let entries = chain(kinds());
    let actual: Vec<String> = entries.iter().map(|e| hex(&e.encode().unwrap())).collect();
    assert_eq!(
        actual,
        GOLDEN_ENTRIES
            .iter()
            .map(|s| (*s).to_owned())
            .collect::<Vec<_>>()
    );
    for (entry, golden) in entries.iter().zip(GOLDEN_ENTRIES) {
        let bytes: Vec<u8> = (0..golden.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&golden[i..i + 2], 16).unwrap())
            .collect();
        assert_eq!(&Entry::decode(&bytes).unwrap(), entry);
    }
}

#[test]
fn event_hashes_match_the_committed_values() {
    assert_eq!(hex(&full_event().data_hash()), GOLDEN_FULL_EVENT);
    assert_eq!(hex(&bare_event().data_hash()), GOLDEN_BARE_EVENT);
}

#[test]
fn any_single_field_change_changes_the_event_hash() {
    let base = full_event();
    let variants: Vec<(&str, EventProjection)> = vec![
        (
            "wal_sequence",
            EventProjection {
                wal_sequence: 8,
                ..base.clone()
            },
        ),
        (
            "event_type",
            EventProjection {
                event_type: EventType::Modify,
                ..base.clone()
            },
        ),
        (
            "pid",
            EventProjection {
                pid: 4243,
                ..base.clone()
            },
        ),
        (
            "ppid",
            EventProjection {
                ppid: Some(2),
                ..base.clone()
            },
        ),
        (
            "name",
            EventProjection {
                name: "bashx".to_owned(),
                ..base.clone()
            },
        ),
        (
            "executable_path",
            EventProjection {
                executable_path: Some("/bin/sh".to_owned()),
                ..base.clone()
            },
        ),
        (
            "command_line",
            EventProjection {
                command_line: Some("bash".to_owned()),
                ..base.clone()
            },
        ),
        (
            "start_time_ns",
            EventProjection {
                start_time_ns: Some(1),
                ..base.clone()
            },
        ),
        (
            "executable_hash",
            EventProjection {
                executable_hash: Some("cd".repeat(32)),
                ..base.clone()
            },
        ),
        (
            "hash_algorithm",
            EventProjection {
                hash_algorithm: Some("blake3".to_owned()),
                ..base.clone()
            },
        ),
        (
            "collection_time_ns",
            EventProjection {
                collection_time_ns: 1,
                ..base.clone()
            },
        ),
    ];
    for (field, variant) in variants {
        assert_ne!(
            variant.data_hash(),
            base.data_hash(),
            "{field} did not affect the hash"
        );
    }
}

#[test]
fn an_absent_optional_field_hashes_differently_from_a_present_empty_one() {
    let base = bare_event();
    let variants: Vec<(&str, EventProjection)> = vec![
        (
            "ppid",
            EventProjection {
                ppid: Some(0),
                ..base.clone()
            },
        ),
        (
            "executable_path",
            EventProjection {
                executable_path: Some(String::new()),
                ..base.clone()
            },
        ),
        (
            "command_line",
            EventProjection {
                command_line: Some(String::new()),
                ..base.clone()
            },
        ),
        (
            "start_time_ns",
            EventProjection {
                start_time_ns: Some(0),
                ..base.clone()
            },
        ),
        (
            "executable_hash",
            EventProjection {
                executable_hash: Some(String::new()),
                ..base.clone()
            },
        ),
        (
            "hash_algorithm",
            EventProjection {
                hash_algorithm: Some(String::new()),
                ..base.clone()
            },
        ),
    ];
    for (field, variant) in variants {
        assert_ne!(
            variant.data_hash(),
            base.data_hash(),
            "{field}: present-empty equals absent"
        );
    }
}

#[test]
fn field_boundaries_cannot_be_shifted_between_events() {
    let first = EventProjection {
        name: "a".to_owned(),
        command_line: Some("bc".to_owned()),
        ..bare_event()
    };
    let second = EventProjection {
        name: "ab".to_owned(),
        command_line: Some("c".to_owned()),
        ..bare_event()
    };
    let colon = EventProjection {
        name: "a:1".to_owned(),
        executable_path: Some("2:b".to_owned()),
        ..bare_event()
    };
    let digits = EventProjection {
        name: "a:12".to_owned(),
        executable_path: Some(":b".to_owned()),
        ..bare_event()
    };
    // A name that spells out a length prefix and the next field's presence byte.
    let forged = EventProjection {
        name: "a".to_owned(),
        ..bare_event()
    };
    let spoof_name = "a\u{0}\u{0}\u{0}\u{0}\u{0}\u{0}\u{0}\u{0}\u{1}".to_owned();
    let spoofed = EventProjection {
        name: spoof_name,
        ..bare_event()
    };
    assert_ne!(first.data_hash(), second.data_hash());
    assert_ne!(colon.data_hash(), digits.data_hash());
    assert_ne!(forged.data_hash(), spoofed.data_hash());
}

#[test]
fn privilege_names_cannot_be_regrouped_into_the_same_entry_hash() {
    let hash_for = |names: &[&str]| {
        let privileges = Privileges::new(names.iter().map(|n| (*n).to_owned()).collect()).unwrap();
        chain(vec![Kind::Action(Action::PrivilegesDetected {
            privileges,
        })])[0]
            .entry_hash
    };
    let hashes = [
        hash_for(&["a", "bc"]),
        hash_for(&["ab", "c"]),
        hash_for(&["abc"]),
        hash_for(&["1:a", "2"]),
        hash_for(&["1", ":a2"]),
        hash_for(&["a", "b", "c"]),
    ];
    for (i, left) in hashes.iter().enumerate() {
        for right in hashes.iter().skip(i + 1) {
            assert_ne!(left, right);
        }
    }
}

#[test]
fn privilege_bounds_are_enforced_at_construction() {
    let long = "x".repeat(MAX_PRIVILEGE_LEN + 1);
    assert_eq!(
        Privileges::new(vec![long]),
        Err(EntryError::PrivilegeTooLong {
            len: MAX_PRIVILEGE_LEN + 1
        })
    );
    let many = vec!["p".to_owned(); MAX_PRIVILEGES + 1];
    assert_eq!(
        Privileges::new(many),
        Err(EntryError::TooManyPrivileges {
            count: MAX_PRIVILEGES + 1
        })
    );
    assert!(Privileges::new(vec!["x".repeat(MAX_PRIVILEGE_LEN); MAX_PRIVILEGES]).is_ok());
}

#[test]
fn an_unknown_version_byte_is_a_typed_decode_error() {
    let mut bytes = chain(kinds())[0].encode().unwrap();
    bytes[0] = 2;
    assert_eq!(
        Entry::decode(&bytes),
        Err(EntryError::UnsupportedVersion(2))
    );
    assert_eq!(Entry::decode(&[]), Err(EntryError::Empty));
}

#[test]
fn trailing_bytes_after_an_entry_are_rejected() {
    let mut bytes = chain(kinds())[0].encode().unwrap();
    bytes.push(0);
    assert_eq!(Entry::decode(&bytes), Err(EntryError::TrailingBytes(1)));
}

fn ten_events() -> Vec<EventProjection> {
    (0..10)
        .map(|i| EventProjection {
            wal_sequence: 100 + i,
            pid: u32::try_from(i).unwrap() + 10,
            name: format!("proc{i}"),
            ..full_event()
        })
        .collect()
}

#[test]
fn a_batch_checks_against_its_own_entry() {
    let events = ten_events();
    let summary = batch_root(&events).unwrap();
    assert_eq!(summary.count, 10);
    assert_eq!(
        check_batch(summary.count, &summary.root, &events),
        Ok(BatchCheck::Match)
    );

    let mut renamed = events.clone();
    renamed[4].name = "other".to_owned();
    assert_eq!(
        check_batch(summary.count, &summary.root, &renamed),
        Ok(BatchCheck::Mismatch)
    );

    let mut missing = events.clone();
    missing.remove(3);
    assert_eq!(
        check_batch(summary.count, &summary.root, &missing),
        Ok(BatchCheck::CountMismatch)
    );

    let reversed: Vec<EventProjection> = events.iter().rev().cloned().collect();
    assert_eq!(
        check_batch(summary.count, &summary.root, &reversed),
        Ok(BatchCheck::Match)
    );
}

#[test]
fn a_batch_of_zero_events_has_the_empty_root() {
    let none: Vec<EventProjection> = Vec::new();
    let summary = batch_root(&none).unwrap();
    assert_eq!(summary.count, 0);
    assert_eq!(summary.root, empty_root());
    assert_eq!(check_batch(0, &empty_root(), &none), Ok(BatchCheck::Match));
}

#[test]
fn duplicate_wal_sequences_in_one_batch_are_an_error() {
    let mut events = ten_events();
    events[5].wal_sequence = 100;
    assert!(matches!(
        batch_root(&events),
        Err(daemoneye_lib::audit::event_hash::EventHashError::DuplicateSequence(100))
    ));
}

#[test]
fn a_chain_links_by_previous_hash_and_detects_any_field_change() {
    let entries = chain(kinds().into_iter().take(3).collect());
    let sequences: Vec<u64> = entries.iter().map(|e| e.seq).collect();
    assert_eq!(sequences, vec![0, 1, 2]);
    assert_eq!(entries[0].prev_hash, GENESIS_PREV_HASH);
    assert_eq!(entries[1].prev_hash, entries[0].entry_hash);
    assert_eq!(entries[2].prev_hash, entries[1].entry_hash);
    for entry in &entries {
        assert_eq!(entry.verify_self(), Ok(()));
    }
    assert_eq!(entries[2].tree_size, 3);

    let middle = &entries[1];
    let other_hash: Hash = [0xee; 32];
    let tampered = [
        Entry {
            seq: middle.seq + 1,
            ..middle.clone()
        },
        Entry {
            ts_ms: middle.ts_ms + 1,
            ..middle.clone()
        },
        Entry {
            kind: Kind::Gap {
                missed: 9,
                reason: GapReason::CommitFailed,
            },
            ..middle.clone()
        },
        Entry {
            payload_hash: other_hash,
            ..middle.clone()
        },
        Entry {
            prev_hash: other_hash,
            ..middle.clone()
        },
        Entry {
            entry_hash: other_hash,
            ..middle.clone()
        },
        Entry {
            version: 9,
            ..middle.clone()
        },
    ];
    for entry in tampered {
        assert!(entry.verify_self().is_err());
    }
}

#[test]
fn the_ledger_leaf_and_tree_fields_follow_the_frontier() {
    let entries = chain(kinds());
    let mut tree = Frontier::new();
    for entry in &entries {
        tree.append(entry.ledger_leaf()).unwrap();
        assert_eq!(entry.tree_size, tree.leaf_count());
        assert_eq!(entry.root, tree.root());
    }
}

#[test]
fn building_against_the_wrong_tree_is_a_typed_error() {
    let entries = chain(kinds().into_iter().take(2).collect());
    let result = Entry::next(
        Some(&entries[1]),
        Kind::Action(Action::SigningKeyFailed),
        0,
        &Frontier::new(),
    );
    assert_eq!(
        result.unwrap_err(),
        EntryError::TreeSizeMismatch {
            expected: 2,
            found: 0
        }
    );
}

const GOLDEN_FULL_EVENT: &str = "92fe0e4d0d9f3b1712fd718e3f5e023f4ef87916afe42e5c699988d818b2d3c0";
const GOLDEN_BARE_EVENT: &str = "2629ae9d098fbcb0f361d4dc1529bb0129ecbc6c5458fb389053d4bbcded393a";
const GOLDEN_ENTRIES: [&str; 12] = [
    "01010080a0abfef962000a130a111111111111111111111111111111111111111111111111111111111111111100fbbd340ce81bfc36e095b5250e59673762fb1bffe19a3a89b46540d567f0378f00000000000000000000000000000000000000000000000000000000000000004db31f802446070e035d610763b3ce4ecdb2addfc831b80bb74026fffb7881b5013bbdadf9bd5ce788f3664eb9c0e4aec0190e57b9fe5a996bd06cf717eb187b4a",
    "01010182a0abfef9620014140122222222222222222222222222222222222222222222222222222222222222220184fd4261aad79006763dffec2644411126889082191f58f62fa43efe405dd55d4db31f802446070e035d610763b3ce4ecdb2addfc831b80bb74026fffb7881b51a5177861d6175002583d693125468c3112646a8b6a5661d666d296efb564460021cc857460b00c79cafa3799ff69f6d0cd342bf2e67e4abc7920ce3b9fe70a830",
    "01010284a0abfef962010092219842a4263e4f275a24fe8519d099e870c4a61d3f5ace1e89cdaa8daeea730b8f1a5177861d6175002583d693125468c3112646a8b6a5661d666d296efb564460c2b35d85b6b953fc254d62c7f1bd67430947bf101afc767e0df500bad565acd8036cea6e1733fa850a7bd438281fcfc80737ce8ff0e8f3e657852891a3978e6471",
    "01010386a0abfef962010192219059a317f3e1c6ae6cdae4f078a7dc3c0c9c2db152cad0ae80f623c7531b404cc2b35d85b6b953fc254d62c7f1bd67430947bf101afc767e0df500bad565acd871adfe665ce96121e527db3d90a72624e025122eb26ec8673fe177ae46ff4753041bba5740415107397a02281361ac07dbcc1ae916b77d3633f61b7774ee7eaa09",
    "01010488a0abfef96201020204726f6f740e6361705f7379735f707472616365e1d84fe07eeb9a32cdfaa9f850e8dd5134cac94c27d1f44786e41a2def1f39de71adfe665ce96121e527db3d90a72624e025122eb26ec8673fe177ae46ff4753cc7397fed6a910cd200a6ce0871b09a980bba19c439351093789901025494afe055d8a0f70e0ea3751cfa098dad55a72a5c5230befca89b1986a263594d9aa8e70",
    "0101058aa0abfef96201033333333333333333333333333333333333333333333333333333333333333333bb5c1c29041126fbb942d47db0142b65fb68a0ca364bc5f5a87f5396ede1fbe7cc7397fed6a910cd200a6ce0871b09a980bba19c439351093789901025494afe783b36142f5f0d13c56b5d778dae0e9dc807c982ef8576a43c7c1e6fff67a1a706eceba4e955fb49045d179a6d6c9f6ff112be47d1fa52be153c1bc53f3b29f91d",
    "0101068ca0abfef96201044444444444444444444444444444444444444444444444444444444444444444555555555555555555555555555555555555555555555555555555555555555552f35dc4084f54006eb4dba37d7a05f35bd3297eb0d7198cf2d6794d023888ba783b36142f5f0d13c56b5d778dae0e9dc807c982ef8576a43c7c1e6fff67a1a788d7b7d738f19d612b2219ee0c11457d9407a4ea4d076b7f4ef952aa1f2f989f076cb39efd11bac1d2c8bddfe6aa2e6c57687fdab695a42a47cdcfbc54e1920a82",
    "0101078ea0abfef962010566666666666666666666666666666666666666666666666666666666666666668ea235bb7659f23def8d6f95da0cd0d01868cd46d4c3c7d7e5d21d3997818cb988d7b7d738f19d612b2219ee0c11457d9407a4ea4d076b7f4ef952aa1f2f989ffb75df825812a8658045f7d9478e093f5eb94d05aeb40869109af44e297d0ce008cd2fd05d5bf161838a207212ed66a315a0013d2c40519160b3d2ae2c17bebdde",
    "01010890a0abfef962010607901d74955dc1f9dd5d8ae31aef8a2d455f98f3046e6822339d5051fcc6284dfb75df825812a8658045f7d9478e093f5eb94d05aeb40869109af44e297d0ce075c9c6b65316885ff857653d1a134e61fdeb5bddcab88d3d7920da456410014a092360bd1f2d62f9625686c7e5b93f3e5bdbd8e04b25de5a52133697d7718aceb8",
    "01010992a0abfef962020300f056660b26a79440c34d60cb3f425ab8859ed2624a13414ef4cb3b63df37cb9b75c9c6b65316885ff857653d1a134e61fdeb5bddcab88d3d7920da456410014ac6d72fdb489a99aca0725f245c835224169de7c02f1689560b8a776ee885b1380ae47f298f84fb4600388bfa58381525b67e87ba4018b04058c4bebe57fbe39998",
    "01010a94a0abfef9620201010098d3779f857600145c123db8a42c298a261cfa3c468a5ba4dbca9e70998af6c6d72fdb489a99aca0725f245c835224169de7c02f1689560b8a776ee885b138292a7822e00d5533a15c171dd4236127167f05d562dbf958843b2cea4d8ea0f20bbf8a65bcadf8be992cf9c62229e1edbe40cb28a2ce38ee15ded892492fb92f0e",
    "01010b96a0abfef962020202d2e016d03eb5f88da91f70d8d09b64fb1e41c73ce05e898f625ddbd4160dfcc2292a7822e00d5533a15c171dd4236127167f05d562dbf958843b2cea4d8ea0f2898db70f45fe6b3d801511c925d430a0488b16dedb5968b3ca905a10df657ac40ce173962916933964c344112968e897eef014a7164a19480a574f20a38a98ff76",
];
