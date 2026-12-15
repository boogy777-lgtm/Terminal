use std::collections::HashSet;
use std::num::NonZeroU64;

use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};

use crate::{UpdateError, Version};

pub const MANIFEST_NAME: &str = "terminal-update.json";
pub const SIGNATURE_NAME: &str = "terminal-update.json.sig";
pub const MAX_MANIFEST_BYTES: u64 = 65_536;
pub const SIGNATURE_BYTES: u64 = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Channel {
    Stable,
    Prerelease,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BuildKind {
    Production,
    Debug,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Os {
    Windows,
    Linux,
    Macos,
    Android,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Abi {
    X86_64,
    Aarch64,
    Armv7,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Owner,
    Client,
}

/// Numeric OS release; on Android, `[sdk_int, 0, 0]`.
pub type OsVersion = [u32; 3];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StateVersions {
    pub storage: u32,
    pub checkpoint: u32,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VersionRange {
    pub min: u32,
    pub max: u32,
}

impl VersionRange {
    pub(crate) fn contains(self, version: u32) -> bool {
        (self.min..=self.max).contains(&version)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Compatibility {
    pub api: VersionRange,
    pub ffi: VersionRange,
    pub storage: VersionRange,
    pub checkpoint: VersionRange,
}

impl Compatibility {
    pub(crate) fn accepts_state(&self, state: StateVersions) -> bool {
        self.storage.contains(state.storage) && self.checkpoint.contains(state.checkpoint)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Migration {
    pub id: String,
    pub target: StateVersions,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AndroidPackage {
    pub application_id: String,
    pub version_code: NonZeroU64,
    /// SHA-256 of the current APK signing certificate, as reported by trusted OS inspection.
    pub signer_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Artifact {
    pub id: NonZeroU64,
    pub name: String,
    pub size: NonZeroU64,
    pub sha256: String,
    pub os: Os,
    pub abi: Abi,
    pub role: Role,
    pub min_os: OsVersion,
    pub android: Option<AndroidPackage>,
    pub migration: Option<Migration>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub schema_version: u32,
    pub product_id: String,
    pub version: Version,
    pub build_sequence: NonZeroU64,
    pub source_commit: String,
    pub channel: Channel,
    pub build_kind: BuildKind,
    pub compatibility: Compatibility,
    pub release_notes: String,
    pub artifacts: Vec<Artifact>,
}

/// Cannot be constructed from parsed JSON or a checksum alone.
#[derive(Debug)]
pub struct VerifiedManifest(pub(crate) Manifest);

pub trait ArtifactVerifier {
    fn verify_manifest(
        &self,
        document: &[u8],
        signature: &[u8],
    ) -> Result<VerifiedManifest, UpdateError>;
}

/// Configure only from a separately trusted distribution root, not the catalog or release assets.
pub struct PinnedEd25519Key(VerifyingKey);

impl PinnedEd25519Key {
    pub fn new(key: &[u8; 32]) -> Result<Self, UpdateError> {
        let key = VerifyingKey::from_bytes(key).map_err(|_| UpdateError::InvalidTrustKey)?;
        if key.is_weak() {
            return Err(UpdateError::InvalidTrustKey);
        }
        Ok(Self(key))
    }
}

impl ArtifactVerifier for PinnedEd25519Key {
    fn verify_manifest(
        &self,
        document: &[u8],
        signature: &[u8],
    ) -> Result<VerifiedManifest, UpdateError> {
        if document.is_empty() || document.len() as u64 > MAX_MANIFEST_BYTES {
            return Err(UpdateError::InvalidManifest("document length"));
        }
        let signature =
            Signature::from_slice(signature).map_err(|_| UpdateError::InvalidSignature)?;
        self.0
            .verify_strict(document, &signature)
            .map_err(|_| UpdateError::InvalidSignature)?;
        let manifest: Manifest =
            serde_json::from_slice(document).map_err(UpdateError::ManifestJson)?;
        manifest.validate()?;
        Ok(VerifiedManifest(manifest))
    }
}

fn lower_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn portable_name(value: &str) -> bool {
    value.len() <= 128
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
}

fn valid_app_id(value: &str) -> bool {
    value.len() <= 255
        && value.contains('.')
        && value.split('.').all(|segment| {
            segment
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphabetic)
                && segment
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'_')
        })
}

impl Manifest {
    fn validate(&self) -> Result<(), UpdateError> {
        use UpdateError::InvalidManifest as Invalid;
        if self.schema_version != 1 || self.product_id != "terminal" {
            return Err(Invalid("schema version or product"));
        }
        if !self.version.build.is_empty()
            || (self.channel == Channel::Stable) != self.version.pre.is_empty()
            || !lower_hex(&self.source_commit, 40)
        {
            return Err(Invalid("version/channel/commit"));
        }
        if self.release_notes.len() > 8_192 || !(1..=32).contains(&self.artifacts.len()) {
            return Err(Invalid("release notes or artifact count"));
        }
        let c = &self.compatibility;
        if [c.api, c.ffi, c.storage, c.checkpoint]
            .iter()
            .any(|range| range.min == 0 || range.min > range.max)
        {
            return Err(Invalid("compatibility ranges"));
        }
        let (mut ids, mut names, mut targets) = (HashSet::new(), HashSet::new(), HashSet::new());
        for artifact in &self.artifacts {
            if !ids.insert(artifact.id)
                || !names.insert(artifact.name.to_ascii_lowercase())
                || !targets.insert((artifact.os, artifact.abi, artifact.role))
                || !portable_name(&artifact.name)
                || artifact.name.eq_ignore_ascii_case(MANIFEST_NAME)
                || artifact.name.eq_ignore_ascii_case(SIGNATURE_NAME)
                || !lower_hex(&artifact.sha256, 64)
                || artifact.min_os == [0, 0, 0]
            {
                return Err(Invalid("artifact identity, target, OS floor or hash"));
            }
            if artifact.os != Os::Android && artifact.abi == Abi::Armv7 {
                return Err(Invalid("artifact ABI"));
            }
            match (artifact.os, &artifact.android) {
                (Os::Android, Some(android))
                    if artifact.min_os[0] > 0
                        && artifact.min_os[1..] == [0, 0]
                        && valid_app_id(&android.application_id)
                        && lower_hex(&android.signer_sha256, 64) => {}
                (Os::Android, _) | (_, Some(_)) => return Err(Invalid("Android package")),
                (_, None) => {}
            }
            if let Some(migration) = &artifact.migration {
                if artifact.role != Role::Owner
                    || !portable_name(&migration.id)
                    || !c.accepts_state(migration.target)
                {
                    return Err(Invalid("migration identity or schema"));
                }
            }
        }
        Ok(())
    }
}
