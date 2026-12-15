use std::num::NonZeroU64;

use crate::{
    AndroidPackage, Artifact, Cancellation, Deployment, Installed, Migration, StagedUpdate,
    StateVersions, UpdateError, UpdatePolicy,
};

#[derive(Debug, Clone)]
pub struct AndroidInspection {
    pub package: AndroidPackage,
    /// Obtained from the OS's verified APK and installed signing lineage, not APK self-claims.
    pub compatible_signing_lineage: bool,
    /// Based on the actual package/splits, the device SDK and supported ABIs.
    pub device_compatible: bool,
    pub debuggable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OwnerPair {
    pub build_sequence: NonZeroU64,
    pub state: StateVersions,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OwnerBoundary {
    pub pair: OwnerPair,
    /// A durable monotonic watermark which includes every admitted LIVE event.
    pub accepted_events: u64,
}

pub struct RecoveryPoint<T> {
    pub snapshot: T,
    pub boundary: OwnerBoundary,
}

#[derive(Debug, Clone, Copy)]
pub struct RollbackStatus {
    pub platform_allows_restore: bool,
    pub accepted_events: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallerDecision {
    Applied,
    Refused,
    Cancelled,
}

pub enum Startup<'a> {
    RemoteClient {
        build_sequence: NonZeroU64,
    },
    Owner {
        target: OwnerBoundary,
        migration: Option<&'a Migration>,
    },
}

pub trait PlatformInstaller<A> {
    type Snapshot;

    fn inspect_android(&mut self, artifact: &A) -> Result<AndroidInspection, UpdateError>;

    /// Quiesce the current owner, hold the exclusive recovery boundary (no new LIVE input),
    /// and verify a durable backup of the compatible executable/state pair. An error must
    /// leave the old installation intact or in recovery, never a new/empty active state.
    fn prepare_owner(
        &mut self,
        expected: OwnerPair,
    ) -> Result<RecoveryPoint<Self::Snapshot>, UpdateError>;

    /// Explicit Refused/Cancelled guarantees the installed executable and state were not changed.
    /// An error is treated as an ambiguous mutation. Do not overwrite in-use binaries.
    fn apply(
        &mut self,
        artifact: &A,
        spec: &Artifact,
        cancel: &dyn Cancellation,
    ) -> Result<InstallerDecision, UpdateError>;

    /// For an owner, apply the named migration and health-check the expected pair without
    /// admitting LIVE events. A remote client has no server state/migration input.
    fn startup_check(&mut self, startup: Startup<'_>) -> Result<(), UpdateError>;

    /// Obtain the input watermark without opening state with an incompatible executable.
    fn rollback_status(&mut self, point: &Self::Snapshot) -> Result<RollbackStatus, UpdateError>;

    /// Recheck the lease, snapshot, platform support and event watermark atomically with
    /// restoring the old executable AND state. Never overwrite post-boundary events.
    fn restore_owner(
        &mut self,
        point: &RecoveryPoint<Self::Snapshot>,
    ) -> Result<OwnerBoundary, UpdateError>;

    /// Verify the installed pair/watermark and hand control to ordinary REC recovery, not
    /// directly to LIVE. Until success, keep the owner blocked; the backup must not disappear
    /// if its handle is dropped during recovery.
    fn handoff_to_recovery(&mut self, expected: OwnerBoundary) -> Result<(), UpdateError>;
}

#[derive(Debug)]
pub enum InstallOutcome {
    Installed,
    Refused,
    Cancelled,
    RolledBack {
        cause: UpdateError,
    },
    RecoveryRequired {
        cause: UpdateError,
        rollback_error: Option<UpdateError>,
    },
}

/// Reevaluate eligibility against the current context, then install only the verified staged
/// package. The caller must supply a fresh OS/runtime snapshot and current revocation policy.
pub fn install<A>(
    policy: &UpdatePolicy,
    staged: &StagedUpdate<A>,
    installed: &Installed,
    installer: &mut impl PlatformInstaller<A>,
    cancel: &dyn Cancellation,
) -> Result<InstallOutcome, UpdateError> {
    let update = &staged.update;
    if policy.compatible_artifact(update.manifest(), installed)? != update.artifact_index {
        return Err(UpdateError::Ineligible(
            "staged artifact for current installation",
        ));
    }
    if cancel.is_cancelled() {
        return Ok(InstallOutcome::Cancelled);
    }
    let spec = update.artifact();
    if let Some(expected) = &spec.android {
        let inspected = installer.inspect_android(&staged.artifact)?;
        if inspected.package != *expected
            || !inspected.compatible_signing_lineage
            || !inspected.device_compatible
            || inspected.debuggable
        {
            return Err(UpdateError::Ineligible(
                "actual Android package identity and signing lineage",
            ));
        }
    }
    if cancel.is_cancelled() {
        return Ok(InstallOutcome::Cancelled);
    }
    let build_sequence = update.manifest().build_sequence;
    let point = match installed.deployment {
        Deployment::RemoteClient => None,
        Deployment::Owner { state } => {
            let expected = OwnerPair {
                build_sequence: installed.build_sequence,
                state,
            };
            let point = match installer.prepare_owner(expected) {
                Ok(point) => point,
                Err(cause) => return Ok(recovery_required(cause)),
            };
            if point.boundary.pair != expected {
                return Ok(recovery_required(UpdateError::Platform(
                    "backup pair mismatch".into(),
                )));
            }
            Some(point)
        }
    };
    let apply = if cancel.is_cancelled() {
        Ok(InstallerDecision::Cancelled)
    } else {
        installer.apply(&staged.artifact, spec, cancel)
    };
    let startup = match apply {
        Ok(InstallerDecision::Applied) => Ok(()),
        Ok(decision @ (InstallerDecision::Cancelled | InstallerDecision::Refused)) => {
            if let Some(point) = &point {
                if let Err(cause) = installer.handoff_to_recovery(point.boundary) {
                    return Ok(recovery_required(cause));
                }
            }
            return Ok(if decision == InstallerDecision::Cancelled {
                InstallOutcome::Cancelled
            } else {
                InstallOutcome::Refused
            });
        }
        Err(cause) => Err(cause),
    };
    let Some(point) = point else {
        return Ok(
            match startup
                .and_then(|()| installer.startup_check(Startup::RemoteClient { build_sequence }))
            {
                Ok(()) => InstallOutcome::Installed,
                Err(cause) => recovery_required(cause),
            },
        );
    };
    let target = OwnerBoundary {
        pair: OwnerPair {
            build_sequence,
            state: spec
                .migration
                .as_ref()
                .map_or(point.boundary.pair.state, |m| m.target),
        },
        accepted_events: point.boundary.accepted_events,
    };
    let startup = startup.and_then(|()| {
        installer.startup_check(Startup::Owner {
            target,
            migration: spec.migration.as_ref(),
        })
    });
    Ok(match startup {
        Ok(()) => match installer.handoff_to_recovery(target) {
            Ok(()) => InstallOutcome::Installed,
            Err(cause) => recovery_required(cause),
        },
        Err(cause) => rollback_owner(installer, &point, cause),
    })
}

fn recovery_required(cause: UpdateError) -> InstallOutcome {
    InstallOutcome::RecoveryRequired {
        cause,
        rollback_error: None,
    }
}

fn rollback_owner<A, I: PlatformInstaller<A>>(
    installer: &mut I,
    point: &RecoveryPoint<I::Snapshot>,
    cause: UpdateError,
) -> InstallOutcome {
    let restored = installer
        .rollback_status(&point.snapshot)
        .and_then(|status| {
            if !status.platform_allows_restore
                || status.accepted_events != point.boundary.accepted_events
            {
                return Err(UpdateError::Platform(
                    "unsafe rollback; retain recovery data".into(),
                ));
            }
            let restored = installer.restore_owner(point)?;
            if restored != point.boundary {
                return Err(UpdateError::Platform(
                    "restored pair or event watermark mismatch".into(),
                ));
            }
            installer.handoff_to_recovery(restored)
        });
    match restored {
        Ok(()) => InstallOutcome::RolledBack { cause },
        Err(error) => InstallOutcome::RecoveryRequired {
            cause,
            rollback_error: Some(error),
        },
    }
}
