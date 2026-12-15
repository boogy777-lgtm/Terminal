use std::io::Read;
use std::num::NonZeroU64;

use crate::{
    check_cancelled, Abi, Artifact, ArtifactVerifier, BuildKind, Cancellation, Channel, Manifest,
    Os, OsVersion, Role, StateVersions, UpdateError, Version, MANIFEST_NAME, MAX_MANIFEST_BYTES,
    SIGNATURE_BYTES, SIGNATURE_NAME,
};

#[derive(Debug, Clone)]
pub struct CatalogAsset {
    pub id: NonZeroU64,
    pub name: String,
    pub size: u64,
}

#[derive(Debug, Clone)]
pub struct CatalogRelease {
    pub tag: String,
    pub draft: bool,
    pub prerelease: bool,
    pub assets: Vec<CatalogAsset>,
}

pub trait UpdateCatalog {
    fn releases(&mut self, cancel: &dyn Cancellation) -> Result<Vec<CatalogRelease>, UpdateError>;
}

pub trait ArtifactDownloader {
    /// Open a stream for an ID in the adapter's configured repository, not a URL supplied by a release.
    fn open(
        &self,
        asset_id: NonZeroU64,
        cancel: &dyn Cancellation,
    ) -> Result<Box<dyn Read>, UpdateError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Deployment {
    Owner { state: StateVersions },
    RemoteClient,
}

impl Deployment {
    fn role(self) -> Role {
        match self {
            Self::Owner { .. } => Role::Owner,
            Self::RemoteClient => Role::Client,
        }
    }
}

#[derive(Debug, Clone)]
pub struct InstalledAndroid {
    pub application_id: String,
    pub version_code: NonZeroU64,
}

#[derive(Debug, Clone)]
pub struct Installed {
    pub version: Version,
    pub build_sequence: NonZeroU64,
    pub os: Os,
    pub abi: Abi,
    pub os_version: OsVersion,
    /// The local API contract for owners, negotiated remote owner API for clients.
    pub api: u32,
    pub ffi: u32,
    pub deployment: Deployment,
    pub android: Option<InstalledAndroid>,
}

#[derive(Debug, Clone)]
pub struct UpdatePolicy {
    /// `Prerelease` additionally admits prereleases; both modes always exclude debug builds.
    pub channel: Channel,
    pub revoked_versions: Vec<Version>,
    pub max_artifact_bytes: NonZeroU64,
}

impl Default for UpdatePolicy {
    fn default() -> Self {
        Self {
            channel: Channel::Stable,
            revoked_versions: Vec::new(),
            max_artifact_bytes: NonZeroU64::new(1_073_741_824).unwrap(),
        }
    }
}

/// A selection produced by signature, release contract and compatibility checks.
#[derive(Debug)]
pub struct EligibleUpdate {
    pub(crate) manifest: Manifest,
    pub(crate) artifact_index: usize,
}

impl EligibleUpdate {
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    pub fn artifact(&self) -> &Artifact {
        &self.manifest.artifacts[self.artifact_index]
    }
}

#[derive(Debug)]
pub struct ReleaseRejection {
    pub tag: String,
    pub error: UpdateError,
}

#[derive(Debug, Default)]
pub struct Discovery {
    pub update: Option<EligibleUpdate>,
    pub rejected: Vec<ReleaseRejection>,
}

impl UpdatePolicy {
    pub fn discover(
        &self,
        catalog: &mut impl UpdateCatalog,
        downloader: &impl ArtifactDownloader,
        verifier: &impl ArtifactVerifier,
        installed: &Installed,
        cancel: &dyn Cancellation,
    ) -> Result<Discovery, UpdateError> {
        check_cancelled(cancel)?;
        let mut discovery = Discovery::default();
        let mut eligible = Vec::new();
        for release in catalog.releases(cancel)? {
            match self.check_release(&release, downloader, verifier, installed, cancel) {
                Ok(update) => eligible.push(update),
                Err(
                    error @ (UpdateError::Cancelled
                    | UpdateError::RateLimited { .. }
                    | UpdateError::Io(_)
                    | UpdateError::Transport(_)
                    | UpdateError::UnexpectedLocation),
                ) => return Err(error),
                Err(error) => discovery.rejected.push(ReleaseRejection {
                    tag: release.tag,
                    error,
                }),
            }
        }
        check_cancelled(cancel)?;
        eligible.sort_unstable_by(|a, b| a.manifest.version.cmp(&b.manifest.version));
        if eligible.windows(2).any(|pair| {
            pair[0].manifest.version == pair[1].manifest.version
                || pair[0].manifest.build_sequence >= pair[1].manifest.build_sequence
        }) {
            return Err(UpdateError::ConflictingReleases);
        }
        discovery.update = eligible.pop();
        Ok(discovery)
    }

    pub fn check_release(
        &self,
        release: &CatalogRelease,
        downloader: &impl ArtifactDownloader,
        verifier: &impl ArtifactVerifier,
        installed: &Installed,
        cancel: &dyn Cancellation,
    ) -> Result<EligibleUpdate, UpdateError> {
        check_cancelled(cancel)?;
        if release.draft || (release.prerelease && self.channel == Channel::Stable) {
            return Err(UpdateError::Ineligible(
                "published release and selected channel",
            ));
        }
        // An untrusted tag can rule out a release cheaply, but cannot admit it.
        let tagged_version = release
            .tag
            .strip_prefix('v')
            .and_then(|tag| Version::parse(tag).ok())
            .ok_or(UpdateError::Ineligible("updater version tag"))?;
        if !self.is_upgrade(&tagged_version, installed) {
            return Err(UpdateError::Ineligible(
                "upgrade-only version/build and revocation policy",
            ));
        }
        let document = unique_asset(release, MANIFEST_NAME)?;
        let signature = unique_asset(release, SIGNATURE_NAME)?;
        if document.id == signature.id
            || !(1..=MAX_MANIFEST_BYTES).contains(&document.size)
            || signature.size != SIGNATURE_BYTES
        {
            return Err(UpdateError::MissingContract);
        }
        let document_bytes = read_contract(downloader, document, cancel)?;
        let signature_bytes = read_contract(downloader, signature, cancel)?;
        let manifest = verifier
            .verify_manifest(&document_bytes, &signature_bytes)?
            .0;
        if release.tag != format!("v{}", manifest.version)
            || release.prerelease != (manifest.channel == Channel::Prerelease)
        {
            return Err(UpdateError::Ineligible("signed tag and channel binding"));
        }

        let artifact_index = self.compatible_artifact(&manifest, installed)?;
        let artifact = &manifest.artifacts[artifact_index];
        let asset = unique_asset(release, &artifact.name)?;
        if asset.id != artifact.id
            || asset.size != artifact.size.get()
            || asset.id == document.id
            || asset.id == signature.id
        {
            return Err(UpdateError::MissingContract);
        }
        check_cancelled(cancel)?;
        Ok(EligibleUpdate {
            manifest,
            artifact_index,
        })
    }

    pub(crate) fn compatible_artifact(
        &self,
        manifest: &Manifest,
        installed: &Installed,
    ) -> Result<usize, UpdateError> {
        use UpdateError::Ineligible;
        if manifest.channel == Channel::Prerelease && self.channel == Channel::Stable {
            return Err(Ineligible("selected channel"));
        }
        if matches!(manifest.build_kind, BuildKind::Debug) {
            return Err(Ineligible("production build"));
        }
        if !self.is_upgrade(&manifest.version, installed)
            || manifest.build_sequence <= installed.build_sequence
        {
            return Err(Ineligible(
                "upgrade-only version/build and revocation policy",
            ));
        }
        let capability = &manifest.compatibility;
        if !capability.api.contains(installed.api) {
            return Err(UpdateError::IncompatibleApi {
                current: installed.api,
                min: capability.api.min,
                max: capability.api.max,
            });
        }
        if !capability.ffi.contains(installed.ffi) {
            return Err(Ineligible("FFI version"));
        }
        if let Deployment::Owner { state } = installed.deployment {
            if !capability.accepts_state(state) {
                return Err(Ineligible("local storage/checkpoint schema"));
            }
        }
        let (index, artifact) = manifest
            .artifacts
            .iter()
            .enumerate()
            .find(|(_, artifact)| {
                artifact.os == installed.os
                    && artifact.abi == installed.abi
                    && artifact.role == installed.deployment.role()
            })
            .ok_or(Ineligible("OS, ABI and deployment role"))?;
        if installed.os_version < artifact.min_os
            || (installed.os == Os::Android && installed.os_version[1..] != [0, 0])
        {
            return Err(Ineligible("minimum OS version"));
        }
        if artifact.size > self.max_artifact_bytes {
            return Err(Ineligible("artifact size limit"));
        }
        if let (Deployment::Owner { state }, Some(migration)) =
            (installed.deployment, &artifact.migration)
        {
            if migration.target.storage < state.storage
                || migration.target.checkpoint < state.checkpoint
            {
                return Err(Ineligible("forward state migration"));
            }
        }
        match (&artifact.android, &installed.android) {
            (None, None) => {}
            (Some(candidate), Some(current))
                if candidate.application_id == current.application_id
                    && candidate.version_code > current.version_code => {}
            _ => {
                return Err(Ineligible(
                    "Android application ID and increasing versionCode",
                ))
            }
        }
        Ok(index)
    }

    fn is_upgrade(&self, candidate: &Version, installed: &Installed) -> bool {
        candidate.build.is_empty()
            && candidate.cmp_precedence(&installed.version).is_gt()
            && !self.revoked_versions.contains(candidate)
    }
}

fn unique_asset<'a>(
    release: &'a CatalogRelease,
    name: &str,
) -> Result<&'a CatalogAsset, UpdateError> {
    let mut matching = release
        .assets
        .iter()
        .filter(|asset| asset.name.eq_ignore_ascii_case(name));
    let asset = matching.next().ok_or(UpdateError::MissingContract)?;
    if asset.name != name
        || matching.next().is_some()
        || release
            .assets
            .iter()
            .filter(|entry| entry.id == asset.id)
            .count()
            != 1
    {
        return Err(UpdateError::MissingContract);
    }
    Ok(asset)
}

fn read_contract(
    downloader: &impl ArtifactDownloader,
    asset: &CatalogAsset,
    cancel: &dyn Cancellation,
) -> Result<Vec<u8>, UpdateError> {
    let mut body = downloader.open(asset.id, cancel)?;
    let mut buffer = [0; 8192];
    let mut bytes = Vec::with_capacity(asset.size as usize);
    loop {
        check_cancelled(cancel)?;
        let remaining_with_probe = asset.size as usize - bytes.len() + 1;
        let limit = buffer.len().min(remaining_with_probe);
        let n = body.read(&mut buffer[..limit])?;
        if n == 0 {
            if bytes.len() as u64 == asset.size {
                return Ok(bytes);
            }
            return Err(UpdateError::MissingContract);
        }
        if n == remaining_with_probe {
            return Err(UpdateError::MissingContract);
        }
        bytes.extend_from_slice(&buffer[..n]);
    }
}
