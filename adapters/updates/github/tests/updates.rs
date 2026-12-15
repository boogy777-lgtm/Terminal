use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Cursor, Read};
use std::num::NonZeroU64;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};
use terminal_update::*;
use terminal_update_github::{
    FileRecoveryProfile, FilesystemStage, ProfileData, ProfilePhase, VerifiedFile,
};

const PAYLOAD: &[u8] = b"fixture package bytes, not an executable";
const ORIGINAL: StateVersions = StateVersions {
    storage: 1,
    checkpoint: 1,
};
const MIGRATED: StateVersions = StateVersions {
    storage: 2,
    checkpoint: 3,
};

fn nz(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).unwrap()
}

fn test_key() -> SigningKey {
    let mut seed = [0; 32];
    getrandom::fill(&mut seed).unwrap();
    SigningKey::from_bytes(&seed)
}

#[derive(Default)]
struct Assets {
    metadata: BTreeMap<NonZeroU64, Vec<u8>>,
    payload: Payload,
}

#[derive(Default)]
enum Payload {
    #[default]
    Valid,
    Faulting,
    Short,
    Extra,
    Altered,
    Cancelling(Arc<AtomicBool>),
}

struct Interrupted {
    first: bool,
}

impl Read for Interrupted {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.first {
            self.first = false;
            buf[..4].copy_from_slice(&PAYLOAD[..4]);
            Ok(4)
        } else {
            Err(io::Error::new(
                io::ErrorKind::ConnectionReset,
                "fixture interrupted",
            ))
        }
    }
}

struct CancelOnRead(Arc<AtomicBool>);

impl Read for CancelOnRead {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.store(true, Ordering::Release);
        (&PAYLOAD[..6]).read(buf)
    }
}

impl ArtifactDownloader for Assets {
    fn open(
        &self,
        id: NonZeroU64,
        cancel: &dyn Cancellation,
    ) -> Result<Box<dyn Read>, UpdateError> {
        check_cancelled(cancel)?;
        if id == nz(3) {
            return Ok(match &self.payload {
                Payload::Valid => Box::new(Cursor::new(PAYLOAD)),
                Payload::Faulting => Box::new(Interrupted { first: true }),
                Payload::Short => Box::new(Cursor::new(&PAYLOAD[..4])),
                Payload::Extra => Box::new(Cursor::new([PAYLOAD, b"!"].concat())),
                Payload::Altered => Box::new(Cursor::new(vec![b'!'; PAYLOAD.len()])),
                Payload::Cancelling(cancel) => Box::new(CancelOnRead(cancel.clone())),
            });
        }
        Ok(Box::new(Cursor::new(
            self.metadata
                .get(&id)
                .ok_or(UpdateError::MissingContract)?
                .clone(),
        )))
    }
}

fn manifest() -> Manifest {
    Manifest {
        schema_version: 1,
        product_id: "terminal".into(),
        version: Version::parse("2.0.0").unwrap(),
        build_sequence: nz(20),
        source_commit: "a1".repeat(20),
        channel: Channel::Stable,
        build_kind: BuildKind::Production,
        compatibility: Compatibility {
            api: VersionRange { min: 5, max: 5 },
            ffi: VersionRange { min: 4, max: 4 },
            storage: VersionRange { min: 1, max: 2 },
            checkpoint: VersionRange { min: 1, max: 3 },
        },
        release_notes: "fixture".into(),
        artifacts: vec![Artifact {
            id: nz(3),
            name: "Terminal-2.0.0.zip".into(),
            size: nz(PAYLOAD.len() as u64),
            sha256: hex::encode(Sha256::digest(PAYLOAD)),
            os: Os::Windows,
            abi: Abi::X86_64,
            role: Role::Owner,
            min_os: [10, 0, 0],
            android: None,
            migration: Some(Migration {
                id: "change-layout".into(),
                target: MIGRATED,
            }),
        }],
    }
}

fn installed() -> Installed {
    Installed {
        version: Version::parse("1.0.0").unwrap(),
        build_sequence: nz(10),
        os: Os::Windows,
        abi: Abi::X86_64,
        os_version: [10, 0, 12],
        api: 5,
        ffi: 4,
        deployment: Deployment::Owner { state: ORIGINAL },
        android: None,
    }
}

struct Fixture {
    release: CatalogRelease,
    assets: Assets,
    pinned: PinnedEd25519Key,
}

impl Fixture {
    fn new(manifest: &Manifest, key: &SigningKey) -> Self {
        Self::raw(manifest, key, serde_json::to_vec(manifest).unwrap())
    }

    fn raw(manifest: &Manifest, key: &SigningKey, bytes: Vec<u8>) -> Self {
        let artifact = &manifest.artifacts[0];
        let signature = key.sign(&bytes).to_bytes();
        let release = CatalogRelease {
            draft: false,
            prerelease: manifest.channel == Channel::Prerelease,
            tag: format!("v{}", manifest.version),
            assets: vec![
                CatalogAsset {
                    id: nz(1),
                    name: MANIFEST_NAME.into(),
                    size: bytes.len() as u64,
                },
                CatalogAsset {
                    id: nz(2),
                    name: SIGNATURE_NAME.into(),
                    size: SIGNATURE_BYTES,
                },
                CatalogAsset {
                    id: artifact.id,
                    name: artifact.name.clone(),
                    size: artifact.size.get(),
                },
            ],
        };
        let assets = Assets {
            metadata: BTreeMap::from([(nz(1), bytes), (nz(2), signature.to_vec())]),
            payload: Payload::Valid,
        };
        let pinned = PinnedEd25519Key::new(key.verifying_key().as_bytes()).unwrap();
        Self {
            release,
            assets,
            pinned,
        }
    }

    fn select(
        &self,
        policy: &UpdatePolicy,
        installed: &Installed,
    ) -> Result<EligibleUpdate, UpdateError> {
        policy.check_release(&self.release, &self.assets, &self.pinned, installed, &())
    }
}

#[test]
fn manifest_authentication_precedes_install_eligibility() {
    let key = test_key();
    let manifest = manifest();
    let installed = installed();
    let policy = UpdatePolicy::default();
    let mut fixture = Fixture::new(&manifest, &key);
    assert_eq!(
        fixture
            .select(&policy, &installed)
            .unwrap()
            .manifest()
            .version,
        manifest.version
    );
    fixture.assets.metadata.get_mut(&nz(1)).unwrap()[3] ^= 1;
    assert!(matches!(
        fixture.select(&policy, &installed),
        Err(UpdateError::InvalidSignature)
    ));

    let mut fixture = Fixture::new(&manifest, &key);
    fixture.pinned = PinnedEd25519Key::new(test_key().verifying_key().as_bytes()).unwrap();
    assert!(matches!(
        fixture.select(&policy, &installed),
        Err(UpdateError::InvalidSignature)
    ));

    let mut fixture = Fixture::new(&manifest, &key);
    fixture
        .release
        .assets
        .retain(|asset| asset.name != SIGNATURE_NAME);
    assert!(matches!(
        fixture.select(&policy, &installed),
        Err(UpdateError::MissingContract)
    ));
    fixture
        .release
        .assets
        .retain(|asset| asset.name != MANIFEST_NAME);
    assert!(matches!(
        fixture.select(&policy, &installed),
        Err(UpdateError::MissingContract)
    ));

    let mut fixture = Fixture::new(&manifest, &key);
    fixture.release.assets[2].id = nz(400);
    assert!(matches!(
        fixture.select(&policy, &installed),
        Err(UpdateError::MissingContract)
    ));
}

#[test]
fn signed_unknown_duplicate_and_inconsistent_fields_are_rejected() {
    let key = test_key();
    let mut manifest = manifest();
    let json = serde_json::to_string(&manifest).unwrap();
    for fields in [r#""schema_version":1,"#, r#""unrecognized_field":{},"#] {
        let fixture = Fixture::raw(
            &manifest,
            &key,
            format!("{{{fields}{}", &json[1..]).into_bytes(),
        );
        assert!(matches!(
            fixture.select(&UpdatePolicy::default(), &installed()),
            Err(UpdateError::ManifestJson(_))
        ));
    }
    manifest.schema_version += 1;
    let fixture = Fixture::new(&manifest, &key);
    assert!(matches!(
        fixture.select(&UpdatePolicy::default(), &installed()),
        Err(UpdateError::InvalidManifest("schema version or product"))
    ));
    manifest.schema_version = 1;
    manifest.compatibility.storage.min = 3;
    let fixture = Fixture::new(&manifest, &key);
    assert!(matches!(
        fixture.select(&UpdatePolicy::default(), &installed()),
        Err(UpdateError::InvalidManifest("compatibility ranges"))
    ));
    manifest.compatibility.storage.min = 1;
    let mut duplicate_target = manifest.artifacts[0].clone();
    duplicate_target.id = nz(4);
    duplicate_target.name = "different-file.zip".into();
    manifest.artifacts.push(duplicate_target);
    assert!(matches!(
        Fixture::new(&manifest, &key).select(&UpdatePolicy::default(), &installed()),
        Err(UpdateError::InvalidManifest(_))
    ));
}

#[test]
fn signed_releases_still_require_platform_compatibility_channel_and_monotonic_version() {
    let key = test_key();
    let mut manifest = manifest();
    let policy = UpdatePolicy::default();
    let fixture = Fixture::new(&manifest, &key);
    let client = |modified: fn(&mut Installed)| {
        let mut current = installed();
        modified(&mut current);
        current
    };
    for (current, reason) in [
        (
            client(|i| i.abi = Abi::Aarch64),
            "OS, ABI and deployment role",
        ),
        (client(|i| i.os = Os::Linux), "OS, ABI and deployment role"),
        (client(|i| i.os_version = [9, 0, 9]), "minimum OS version"),
        (client(|i| i.ffi += 1), "FFI version"),
        (
            client(|i| {
                i.deployment = Deployment::Owner {
                    state: StateVersions {
                        storage: 3,
                        checkpoint: 1,
                    },
                }
            }),
            "local storage/checkpoint schema",
        ),
        (
            client(|i| i.version = Version::parse("3.0.0").unwrap()),
            "upgrade-only version/build and revocation policy",
        ),
        (
            client(|i| i.build_sequence = nz(21)),
            "upgrade-only version/build and revocation policy",
        ),
    ] {
        assert!(
            matches!(fixture.select(&policy, &current), Err(UpdateError::Ineligible(s)) if s == reason)
        );
    }
    assert!(fixture
        .select(
            &UpdatePolicy {
                revoked_versions: vec![manifest.version.clone()],
                ..policy.clone()
            },
            &installed()
        )
        .is_err());
    assert!(fixture
        .select(
            &UpdatePolicy {
                max_artifact_bytes: nz(1),
                ..policy.clone()
            },
            &installed()
        )
        .is_err());

    manifest.version = Version::parse("2.0.0-rc.1").unwrap();
    manifest.channel = Channel::Prerelease;
    let mut preview = Fixture::new(&manifest, &key);
    assert!(preview.select(&policy, &installed()).is_err());
    let opt_in = UpdatePolicy {
        channel: Channel::Prerelease,
        ..policy.clone()
    };
    assert!(preview.select(&opt_in, &installed()).is_ok());
    preview.release.prerelease = false;
    assert!(matches!(
        preview.select(&opt_in, &installed()),
        Err(UpdateError::Ineligible("signed tag and channel binding"))
    ));
    preview.release.prerelease = true;
    preview.release.draft = true;
    assert!(preview.select(&opt_in, &installed()).is_err());

    manifest.version = Version::parse("2.0.0").unwrap();
    manifest.channel = Channel::Stable;
    manifest.build_kind = BuildKind::Debug;
    let fixture = Fixture::new(&manifest, &key);
    assert!(matches!(
        fixture.select(&policy, &installed()),
        Err(UpdateError::Ineligible("production build"))
    ));
}

#[test]
fn filesystem_staging_never_publishes_interrupted_cancelled_or_bad_downloads() {
    let temp = tempfile::tempdir().unwrap();
    let active = temp.path().join("active");
    fs::write(&active, b"working installation").unwrap();
    let root = temp.path().join("private-stage");
    fs::create_dir(&root).unwrap();
    let store = FilesystemStage::new(&root).unwrap();
    let manifest = manifest();
    let mut fixture = Fixture::new(&manifest, &test_key());
    let policy = UpdatePolicy::default();

    for (payload, expected) in [
        (Payload::Faulting, "io"),
        (Payload::Short, "size"),
        (Payload::Extra, "size"),
        (Payload::Altered, "hash"),
    ] {
        fixture.assets.payload = payload;
        let selection = fixture.select(&policy, &installed()).unwrap();
        let outcome = stage(selection, &fixture.assets, &store, &()).unwrap_err();
        assert_eq!(
            match outcome {
                UpdateError::Io(e) if e.kind() == io::ErrorKind::ConnectionReset => "io",
                UpdateError::WrongLength => "size",
                UpdateError::WrongHash => "hash",
                other => panic!("unexpected failure: {other}"),
            },
            expected
        );
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }

    let cancel = Arc::new(AtomicBool::new(false));
    fixture.assets.payload = Payload::Cancelling(cancel.clone());
    let selection = fixture.select(&policy, &installed()).unwrap();
    assert!(matches!(
        stage(selection, &fixture.assets, &store, &*cancel),
        Err(UpdateError::Cancelled)
    ));
    assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    assert_eq!(fs::read(active).unwrap(), b"working installation");

    fixture.assets.payload = Payload::Valid;
    let selection = fixture.select(&policy, &installed()).unwrap();
    let ready = stage(selection, &fixture.assets, &store, &()).unwrap();
    let dir = fs::read_dir(&root).unwrap().next().unwrap().unwrap().path();
    assert!(!dir.join("partial").exists());
    assert_eq!(fs::read(dir.join("package")).unwrap(), PAYLOAD);
    drop(ready);
    assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Owner {
    pair: OwnerPair,
    events: Vec<&'static str>,
}

impl Owner {
    fn boundary(&self) -> OwnerBoundary {
        OwnerBoundary {
            pair: self.pair,
            accepted_events: self.events.len() as u64,
        }
    }
}

struct Installer {
    owner: Owner,
    client_build: NonZeroU64,
    decision: InstallerDecision,
    android: Option<AndroidInspection>,
    backup: Option<Owner>,
    fail_migration: bool,
    accept_during_migration: bool,
    platform_restores: bool,
    calls: Vec<&'static str>,
    live_blocked: bool,
}

impl Installer {
    fn new() -> Self {
        Self {
            owner: Owner {
                pair: OwnerPair {
                    build_sequence: nz(10),
                    state: ORIGINAL,
                },
                events: vec!["accepted-before-update"],
            },
            client_build: nz(10),
            decision: InstallerDecision::Applied,
            android: None,
            backup: None,
            fail_migration: false,
            accept_during_migration: false,
            platform_restores: true,
            calls: Vec::new(),
            live_blocked: false,
        }
    }
}

impl PlatformInstaller<VerifiedFile> for Installer {
    type Snapshot = ();

    fn inspect_android(
        &mut self,
        _artifact: &VerifiedFile,
    ) -> Result<AndroidInspection, UpdateError> {
        self.calls.push("inspect APK");
        Ok(self.android.clone().unwrap())
    }

    fn prepare_owner(&mut self, expected: OwnerPair) -> Result<RecoveryPoint<()>, UpdateError> {
        self.calls.push("quiesce/snapshot");
        assert_eq!(self.owner.pair, expected);
        self.backup = Some(self.owner.clone());
        self.live_blocked = true;
        Ok(RecoveryPoint {
            boundary: self.owner.boundary(),
            snapshot: (),
        })
    }

    fn apply(
        &mut self,
        artifact: &VerifiedFile,
        spec: &Artifact,
        _: &dyn Cancellation,
    ) -> Result<InstallerDecision, UpdateError> {
        self.calls.push("installer");
        assert_eq!(fs::read(artifact.path()).unwrap(), PAYLOAD);
        if self.decision == InstallerDecision::Applied {
            if spec.role == Role::Owner {
                assert!(self.live_blocked);
                self.owner.pair.build_sequence = nz(20);
            } else {
                self.client_build = nz(20);
            }
        }
        Ok(self.decision)
    }

    fn startup_check(&mut self, startup: Startup<'_>) -> Result<(), UpdateError> {
        match startup {
            Startup::RemoteClient { build_sequence } => {
                self.calls.push("client startup");
                assert_eq!(self.client_build, build_sequence);
                assert!(!self.live_blocked);
            }
            Startup::Owner { target, migration } => {
                self.calls.push("owner startup");
                assert!(self.live_blocked);
                let migration = migration.unwrap();
                assert_eq!(migration.id, "change-layout");
                self.owner.pair.state = migration.target;
                assert_eq!(self.owner.boundary(), target);
                if self.accept_during_migration {
                    self.owner.events.push("accepted-after-snapshot");
                }
                if self.fail_migration {
                    return Err(UpdateError::Platform(
                        "migration failure after writing".into(),
                    ));
                }
            }
        }
        Ok(())
    }

    fn rollback_status(&mut self, _: &()) -> Result<RollbackStatus, UpdateError> {
        self.calls.push("rollback status");
        assert!(self.live_blocked);
        Ok(RollbackStatus {
            platform_allows_restore: self.platform_restores,
            accepted_events: self.owner.boundary().accepted_events,
        })
    }

    fn restore_owner(&mut self, point: &RecoveryPoint<()>) -> Result<OwnerBoundary, UpdateError> {
        self.calls.push("restore pair");
        let prior = self.backup.as_ref().unwrap();
        assert!(self.live_blocked && self.platform_restores);
        assert_eq!(self.owner.events, prior.events);
        assert_eq!(prior.boundary(), point.boundary);
        self.owner = prior.clone();
        Ok(self.owner.boundary())
    }

    fn handoff_to_recovery(&mut self, expected: OwnerBoundary) -> Result<(), UpdateError> {
        self.calls.push("ordinary REC");
        assert!(self.live_blocked);
        assert_eq!(self.owner.boundary(), expected);
        if self.owner.pair.build_sequence == nz(10) {
            assert_eq!(
                self.owner.pair.state, ORIGINAL,
                "old binary must not open migrated data"
            );
        }
        // The next stage is REC, not LIVE.
        Ok(())
    }
}

#[test]
fn migration_failure_restores_compatible_executable_and_state_or_preserves_recovery() {
    let temp = tempfile::tempdir().unwrap();
    let store = FilesystemStage::new(temp.path()).unwrap();
    let policy = UpdatePolicy::default();
    let fixture = Fixture::new(&manifest(), &test_key());
    let installed = installed();
    let staged = stage(
        fixture.select(&policy, &installed).unwrap(),
        &fixture.assets,
        &store,
        &(),
    )
    .unwrap();
    for (supported, new_events) in [(true, false), (true, true), (false, false)] {
        let mut platform = Installer::new();
        let original = platform.owner.clone();
        platform.fail_migration = true;
        platform.platform_restores = supported;
        platform.accept_during_migration = new_events;
        let result = install(&policy, &staged, &installed, &mut platform, &()).unwrap();
        assert_eq!(platform.backup.as_ref().unwrap(), &original);
        if supported && !new_events {
            assert!(matches!(result, InstallOutcome::RolledBack { .. }));
            assert_eq!(platform.owner, original);
            assert_eq!(
                &platform.calls[3..],
                ["rollback status", "restore pair", "ordinary REC"]
            );
        } else {
            assert!(matches!(
                result,
                InstallOutcome::RecoveryRequired {
                    rollback_error: Some(_),
                    ..
                }
            ));
            assert!(platform.live_blocked);
            assert_eq!(
                platform.owner.pair,
                OwnerPair {
                    build_sequence: nz(20),
                    state: MIGRATED
                }
            );
            assert_eq!(
                platform.owner.events.contains(&"accepted-after-snapshot"),
                new_events
            );
            assert_eq!(&platform.calls[3..], ["rollback status"]);
        }
    }
}

// The executable is deliberately simulated. Profile migration and recovery are real
// file I/O; this fixture does not establish an OS installer integration.
struct FileProfileInstaller {
    profile: FileRecoveryProfile,
    executable: NonZeroU64,
}
impl PlatformInstaller<VerifiedFile> for FileProfileInstaller {
    type Snapshot = ();
    fn inspect_android(&mut self, _: &VerifiedFile) -> Result<AndroidInspection, UpdateError> {
        unreachable!()
    }
    fn prepare_owner(&mut self, expected: OwnerPair) -> Result<RecoveryPoint<()>, UpdateError> {
        Ok(RecoveryPoint {
            boundary: self.profile.prepare(expected)?,
            snapshot: (),
        })
    }
    fn apply(
        &mut self,
        _: &VerifiedFile,
        _: &Artifact,
        _: &dyn Cancellation,
    ) -> Result<InstallerDecision, UpdateError> {
        self.executable = nz(20);
        Ok(InstallerDecision::Applied)
    }
    fn startup_check(&mut self, startup: Startup<'_>) -> Result<(), UpdateError> {
        let Startup::Owner { target, .. } = startup else {
            unreachable!()
        };
        self.profile.migrate(target.pair, |data| {
            data.checkpoints = serde_json::json!({"migrated": true});
            Ok(())
        })?;
        Err(UpdateError::Platform("startup health check failed".into()))
    }
    fn rollback_status(&mut self, _: &()) -> Result<RollbackStatus, UpdateError> {
        Ok(RollbackStatus {
            platform_allows_restore: true,
            accepted_events: self.profile.boundary().accepted_events,
        })
    }
    fn restore_owner(&mut self, point: &RecoveryPoint<()>) -> Result<OwnerBoundary, UpdateError> {
        let boundary = self.profile.rollback()?;
        self.executable = point.boundary.pair.build_sequence;
        Ok(boundary)
    }
    fn handoff_to_recovery(&mut self, expected: OwnerBoundary) -> Result<(), UpdateError> {
        assert_eq!(self.profile.phase(), ProfilePhase::Recovery);
        assert_eq!(self.profile.boundary(), expected);
        assert_eq!(self.executable, expected.pair.build_sequence);
        Ok(())
    }
}

#[test]
fn installer_port_uses_file_backed_migration_and_rollback() {
    let staging_root = tempfile::tempdir().unwrap();
    let profile_root = tempfile::tempdir().unwrap();
    let policy = UpdatePolicy::default();
    let fixture = Fixture::new(&manifest(), &test_key());
    let installed = installed();
    let staged = stage(
        fixture.select(&policy, &installed).unwrap(),
        &fixture.assets,
        &FilesystemStage::new(staging_root.path()).unwrap(),
        &(),
    )
    .unwrap();
    let data = ProfileData {
        settings: serde_json::json!({"theme":"dark"}),
        watchlists: serde_json::json!(["SBER"]),
        templates: serde_json::json!(["layout"]),
        checkpoints: serde_json::json!({"cursor":42}),
        credential_references: serde_json::json!(["vault://account"]),
        events: vec![serde_json::json!({"sequence":1})],
    };
    let pair = OwnerPair {
        build_sequence: installed.build_sequence,
        state: ORIGINAL,
    };
    let mut platform = FileProfileInstaller {
        profile: FileRecoveryProfile::create(profile_root.path(), pair, data.clone()).unwrap(),
        executable: pair.build_sequence,
    };
    assert!(matches!(
        install(&policy, &staged, &installed, &mut platform, &()).unwrap(),
        InstallOutcome::RolledBack { .. }
    ));
    drop(platform);
    let reopened = FileRecoveryProfile::open(profile_root.path()).unwrap();
    assert_eq!(
        reopened.boundary(),
        OwnerBoundary {
            pair,
            accepted_events: 1
        }
    );
    assert_eq!(reopened.phase(), ProfilePhase::Recovery);
    assert_eq!(reopened.data(), &data);
}

#[test]
fn remote_client_checks_server_api_but_never_touches_remote_owner_state() {
    let temp = tempfile::tempdir().unwrap();
    let store = FilesystemStage::new(temp.path()).unwrap();
    let policy = UpdatePolicy::default();
    let mut manifest = manifest();
    manifest.artifacts[0].role = Role::Client;
    manifest.artifacts[0].migration = None;
    manifest.compatibility.storage = VersionRange { min: 12, max: 13 };
    let fixture = Fixture::new(&manifest, &test_key());
    let mut installed = Installed {
        deployment: Deployment::RemoteClient,
        ..installed()
    };
    installed.api = 99;
    assert!(matches!(
        fixture.select(&policy, &installed),
        Err(UpdateError::IncompatibleApi {
            current: 99,
            min: 5,
            max: 5
        })
    ));
    installed.api = 5;
    let staged = stage(
        fixture.select(&policy, &installed).unwrap(),
        &fixture.assets,
        &store,
        &(),
    )
    .unwrap();
    let mut platform = Installer::new();
    let owner = platform.owner.clone();
    assert!(matches!(
        install(&policy, &staged, &installed, &mut platform, &()).unwrap(),
        InstallOutcome::Installed
    ));
    assert_eq!(platform.calls, ["installer", "client startup"]);
    assert_eq!(platform.owner, owner);
    assert!(!platform.live_blocked);

    installed.api = 99;
    assert!(install(&policy, &staged, &installed, &mut platform, &()).is_err());
    assert_eq!(platform.calls, ["installer", "client startup"]);
}

#[test]
fn discovery_does_not_depend_on_catalog_order_and_rejects_conflicting_builds() {
    struct Catalog(Vec<CatalogRelease>);
    impl UpdateCatalog for Catalog {
        fn releases(&mut self, _: &dyn Cancellation) -> Result<Vec<CatalogRelease>, UpdateError> {
            Ok(self.0.clone())
        }
    }

    let key = test_key();
    let older = Fixture::new(&manifest(), &key);
    let mut newer_manifest = manifest();
    newer_manifest.version = Version::parse("3.0.0").unwrap();
    let older_build = newer_manifest.build_sequence;
    newer_manifest.build_sequence = nz(30);
    newer_manifest.artifacts[0].id = nz(13);

    for (build, should_conflict) in [(newer_manifest.build_sequence, false), (older_build, true)] {
        newer_manifest.build_sequence = build;
        let newer = Fixture::new(&newer_manifest, &key);
        let mut metadata = older.assets.metadata.clone();
        let mut newer_release = newer.release;
        for asset in &mut newer_release.assets[..2] {
            let id = asset.id;
            asset.id = nz(id.get() + 10);
            metadata.insert(asset.id, newer.assets.metadata[&id].clone());
        }
        let unsigned = CatalogRelease {
            tag: "v4.0.0".into(),
            draft: false,
            prerelease: false,
            assets: vec![],
        };
        let mut catalog = Catalog(vec![newer_release, unsigned, older.release.clone()]);
        let result = UpdatePolicy::default().discover(
            &mut catalog,
            &Assets {
                metadata,
                payload: Payload::Valid,
            },
            &older.pinned,
            &installed(),
            &(),
        );
        if should_conflict {
            assert!(matches!(result, Err(UpdateError::ConflictingReleases)));
        } else {
            let result = result.unwrap();
            assert_eq!(
                result.update.unwrap().manifest().version,
                newer_manifest.version
            );
            assert!(matches!(
                result.rejected.as_slice(),
                [ReleaseRejection {
                    error: UpdateError::MissingContract,
                    ..
                }]
            ));
        }
    }
}

#[test]
fn android_verifies_actual_signing_lineage_and_treats_refusal_as_no_change() {
    let temp = tempfile::tempdir().unwrap();
    let store = FilesystemStage::new(temp.path()).unwrap();
    let policy = UpdatePolicy::default();
    let mut manifest = manifest();
    let target = &mut manifest.artifacts[0];
    target.os = Os::Android;
    target.name = "Terminal.apk".into();
    target.min_os = [28, 0, 0];
    target.abi = Abi::Aarch64;
    target.role = Role::Client;
    target.migration = None;
    let package = AndroidPackage {
        application_id: "org.terminal.client".into(),
        version_code: nz(11),
        signer_sha256: "ab".repeat(32),
    };
    target.android = Some(package.clone());
    let fixture = Fixture::new(&manifest, &test_key());
    let mut installed = Installed {
        os: Os::Android,
        abi: Abi::Aarch64,
        os_version: [27, 0, 0],
        android: Some(InstalledAndroid {
            application_id: package.application_id.clone(),
            version_code: nz(10),
        }),
        deployment: Deployment::RemoteClient,
        ..installed()
    };
    assert!(matches!(
        fixture.select(&policy, &installed),
        Err(UpdateError::Ineligible("minimum OS version"))
    ));
    installed.os_version = [29, 0, 0];
    installed.android.as_mut().unwrap().version_code = nz(11);
    assert!(matches!(
        fixture.select(&policy, &installed),
        Err(UpdateError::Ineligible(
            "Android application ID and increasing versionCode"
        ))
    ));
    installed.android.as_mut().unwrap().version_code = nz(10);
    let staged = stage(
        fixture.select(&policy, &installed).unwrap(),
        &fixture.assets,
        &store,
        &(),
    )
    .unwrap();

    let valid = AndroidInspection {
        package,
        compatible_signing_lineage: true,
        device_compatible: true,
        debuggable: false,
    };
    for bad in [
        AndroidInspection {
            compatible_signing_lineage: false,
            ..valid.clone()
        },
        AndroidInspection {
            debuggable: true,
            ..valid.clone()
        },
        AndroidInspection {
            device_compatible: false,
            ..valid.clone()
        },
        AndroidInspection {
            package: AndroidPackage {
                signer_sha256: "00".repeat(32),
                ..valid.package.clone()
            },
            ..valid.clone()
        },
    ] {
        let mut platform = Installer::new();
        platform.android = Some(bad);
        assert!(matches!(
            install(&policy, &staged, &installed, &mut platform, &()),
            Err(UpdateError::Ineligible(
                "actual Android package identity and signing lineage"
            ))
        ));
        assert_eq!(platform.calls, ["inspect APK"]);
    }

    for decision in [
        InstallerDecision::Refused,
        InstallerDecision::Cancelled,
        InstallerDecision::Applied,
    ] {
        let mut platform = Installer::new();
        platform.android = Some(valid.clone());
        platform.decision = decision;
        let result = install(&policy, &staged, &installed, &mut platform, &()).unwrap();
        match decision {
            InstallerDecision::Refused => assert!(matches!(result, InstallOutcome::Refused)),
            InstallerDecision::Cancelled => assert!(matches!(result, InstallOutcome::Cancelled)),
            InstallerDecision::Applied => assert!(matches!(result, InstallOutcome::Installed)),
        }
        let applied = decision == InstallerDecision::Applied;
        assert_eq!(platform.client_build, nz(if applied { 20 } else { 10 }));
        assert_eq!(platform.calls.contains(&"client startup"), applied);
    }
}
