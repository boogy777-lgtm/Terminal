use std::fs::OpenOptions;
use std::io::Write;
use std::num::NonZeroU64;
use std::process::Command;
use std::sync::Mutex;

use serde_json::json;
use terminal_update::{OwnerBoundary, OwnerPair, StateVersions, UpdateError};
use terminal_update_github::{FileRecoveryProfile, ProfileData, ProfilePhase};

// A child forked by another test can temporarily inherit an open profile lock
// until exec closes it. Keep profile handles and subprocess launches in this
// test binary from overlapping. The exec'd child has its own mutex.
static TEST_LOCK: Mutex<()> = Mutex::new(());

fn pair(build: u64, storage: u32) -> OwnerPair {
    OwnerPair {
        build_sequence: NonZeroU64::new(build).unwrap(),
        state: StateVersions {
            storage,
            checkpoint: storage,
        },
    }
}

fn data() -> ProfileData {
    ProfileData {
        settings: json!({"theme":"dark"}),
        watchlists: json!(["SBER", "AFLT"]),
        templates: json!({"user":"layout"}),
        checkpoints: json!({"cursor":42}),
        credential_references: json!({"vault":"credential://account/1"}),
        events: vec![json!({"sequence":1})],
    }
}

// Separate process, terminated without dropping its profile/lock.
#[test]
fn migration_interruption_child() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(root) = std::env::var("TERMINAL_RECOVERY_TEST_CHILD") else {
        return;
    };
    let mut profile = FileRecoveryProfile::open(root.as_ref()).unwrap();
    profile.append_event(json!({"sequence":2})).unwrap();
    profile.prepare(pair(1, 1)).unwrap();
    if std::env::var_os("TERMINAL_RECOVERY_AFTER_COMMIT").is_some() {
        profile
            .migrate(pair(2, 2), |payload| {
                payload.checkpoints = json!({"cursor":999});
                Ok(())
            })
            .unwrap();
        std::process::exit(0);
    }
    let _: Result<(), UpdateError> = profile.migrate(pair(2, 2), |payload| {
        payload.checkpoints = json!({"cursor":999});
        std::process::exit(0);
    });
    unreachable!();
}

#[test]
fn process_interruption_after_migration_commit_reopens_backup() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = tempfile::tempdir().unwrap();
    let initial = data();
    drop(FileRecoveryProfile::create(root.path(), pair(1, 1), initial.clone()).unwrap());
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "migration_interruption_child", "--nocapture"])
        .env("TERMINAL_RECOVERY_TEST_CHILD", root.path())
        .env("TERMINAL_RECOVERY_AFTER_COMMIT", "1")
        .status()
        .unwrap();
    assert!(status.success());
    let mut profile = FileRecoveryProfile::open(root.path()).unwrap();
    assert_eq!(profile.phase(), ProfilePhase::Recovery);
    assert_eq!(profile.boundary().pair, pair(2, 2));
    assert_eq!(profile.data().checkpoints, json!({"cursor":999}));
    assert_eq!(profile.rollback().unwrap().pair, pair(1, 1));
    let mut expected = initial;
    expected.events.push(json!({"sequence":2}));
    assert_eq!(profile.data(), &expected);
}

#[test]
fn process_interruption_reopens_and_rolls_back_committed_events_and_user_data() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = tempfile::tempdir().unwrap();
    let initial = data();
    drop(FileRecoveryProfile::create(root.path(), pair(1, 1), initial.clone()).unwrap());
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "migration_interruption_child", "--nocapture"])
        .env("TERMINAL_RECOVERY_TEST_CHILD", root.path())
        .status()
        .unwrap();
    assert!(status.success());

    let mut reopened = FileRecoveryProfile::open(root.path()).unwrap();
    assert_eq!(reopened.phase(), ProfilePhase::Updating);
    assert!(reopened
        .append_event(json!("must not be accepted"))
        .is_err());
    let boundary = reopened.rollback().unwrap();
    assert_eq!(
        boundary,
        OwnerBoundary {
            pair: pair(1, 1),
            accepted_events: 2
        }
    );
    let mut expected = initial;
    expected.events.push(json!({"sequence":2}));
    assert_eq!(reopened.data(), &expected);
    drop(reopened);
    let mut reopened = FileRecoveryProfile::open(root.path()).unwrap();
    assert_eq!(reopened.phase(), ProfilePhase::Recovery);
    assert_eq!(reopened.data(), &expected);
    assert!(reopened
        .finish_recovery(OwnerBoundary {
            pair: pair(2, 2),
            accepted_events: 2
        })
        .is_err());
    reopened.finish_recovery(boundary).unwrap();
    assert_eq!(reopened.phase(), ProfilePhase::Live);
}

#[test]
fn migration_failure_preserves_backup_and_never_opens_empty_state() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = tempfile::tempdir().unwrap();
    let initial = data();
    let mut profile =
        FileRecoveryProfile::create(root.path(), pair(1, 1), initial.clone()).unwrap();
    profile.prepare(pair(1, 1)).unwrap();
    assert!(profile
        .migrate(pair(2, 2), |value| {
            value.settings = json!(null);
            Err(UpdateError::Platform("migration failed".into()))
        })
        .is_err());
    drop(profile);
    let mut profile = FileRecoveryProfile::open(root.path()).unwrap();
    assert_eq!(profile.data(), &initial);
    profile.rollback().unwrap();
    assert_eq!(profile.data(), &initial);
}

#[test]
fn migrated_profile_keeps_fields_and_live_blocked_until_verified_recovery() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = tempfile::tempdir().unwrap();
    let initial = data();
    let mut profile =
        FileRecoveryProfile::create(root.path(), pair(1, 1), initial.clone()).unwrap();
    profile.prepare(pair(1, 1)).unwrap();
    profile
        .migrate(pair(2, 2), |value| {
            value.checkpoints = json!({"cursor":42,"schema":2});
            Ok(())
        })
        .unwrap();
    drop(profile);
    let mut profile = FileRecoveryProfile::open(root.path()).unwrap();
    assert_eq!(profile.phase(), ProfilePhase::Recovery);
    assert_eq!(profile.data().settings, initial.settings);
    assert_eq!(profile.data().watchlists, initial.watchlists);
    assert_eq!(profile.data().templates, initial.templates);
    assert_eq!(
        profile.data().credential_references,
        initial.credential_references
    );
    assert_eq!(profile.data().events, initial.events);
    assert!(profile.append_event(json!("blocked")).is_err());
    let boundary = profile.boundary();
    profile.finish_recovery(boundary).unwrap();
    profile.append_event(json!({"sequence":2})).unwrap();
    assert!(profile.rollback().is_err());
    drop(profile);
    assert_eq!(
        FileRecoveryProfile::open(root.path())
            .unwrap()
            .data()
            .events
            .len(),
        2
    );
}

#[test]
fn torn_tail_is_discarded_corruption_fails_closed_and_lock_is_exclusive() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = tempfile::tempdir().unwrap();
    let mut profile = FileRecoveryProfile::create(root.path(), pair(1, 1), data()).unwrap();
    assert!(FileRecoveryProfile::open(root.path()).is_err());
    profile.append_event(json!({"sequence":2})).unwrap();
    drop(profile);
    let path = root.path().join("profile.journal");
    let mut journal = OpenOptions::new().append(true).open(&path).unwrap();
    journal.write_all(b"{\"incomplete\":").unwrap();
    journal.sync_all().unwrap();
    drop(journal);
    let profile = FileRecoveryProfile::open(root.path()).unwrap();
    assert_eq!(profile.boundary().accepted_events, 2);
    drop(profile);
    let mut journal = OpenOptions::new().append(true).open(path).unwrap();
    journal.write_all(b"{broken}\n").unwrap();
    drop(journal);
    assert!(FileRecoveryProfile::open(root.path()).is_err());
    assert!(FileRecoveryProfile::create(root.path(), pair(1, 1), data()).is_err());
}

#[test]
fn migration_cannot_rewrite_events() {
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = tempfile::tempdir().unwrap();
    let mut profile = FileRecoveryProfile::create(root.path(), pair(1, 1), data()).unwrap();
    profile.prepare(pair(1, 1)).unwrap();
    assert!(profile
        .migrate(pair(2, 2), |data| {
            data.events.clear();
            Ok(())
        })
        .is_err());
    assert_eq!(profile.rollback().unwrap().accepted_events, 1);
}
