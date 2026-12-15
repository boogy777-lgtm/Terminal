DIST-01|Production update catalog is GitHub Releases of boogy777-lgtm/Terminal; default channel stable; draft releases and CI artifacts are not update candidates.
DIST-02|Each production release has a unique version/tag and exact source commit; never overwrite a fixed v1.0.0 on every push.
DIST-03|Publish a complete verified manifest and matching artifacts; manifest contains schema/product/version/build/channel, OS/arch/min OS, artifact size/hash and protocol/storage/checkpoint compatibility.
DIST-04|Verify manifest authenticity using the pinned trust scheme and verify artifact bytes before installation; reject unexpected repository/redirect, bad signature, unsupported platform and downgrade.
DIST-05|Prepare draft assets before publication; choose immutable releases where available; repository settings and signing infrastructure are not provisioned by this documentation change.
DIST-06|Android uses a stable application ID, compatible signing lineage and increasing versionCode; handle system installer confirmation/cancellation and platform limits on downgrade.
DIST-07|Production signing material stays outside Git in the approved secret store; never generate a new disposable signing key for each production CI run.
DIST-08|The public v1.0.0 bootstrap and the 1.7.0–1.8.1 debug builds have different verified signing certificates for the same package (VALIDATION-163). Do not offer an in-place replacement across these lineages. Follow apps/android/README.md#переход-с-ранних-сборок; never uninstall or clear data automatically.
DIST-09|Desktop/headless updates quiesce the single owner, preserve a recovery boundary, validate migration and startup before admitting new LIVE input.
DIST-10|Rollback requires compatible executable/state schemas; do not reopen migrated storage using an incompatible old program or silently drop post-update events.
DIST-11|Client updates do not migrate a remote owner's database; check API compatibility separately and show disconnected/stale status when needed.
DIST-12|android.yml builds a debug artifact. terminal-update and adapters/updates/github verify policy, signed manifests, staging and file-backed recovery on fixtures; the public Releases endpoint was read in VALIDATION-160. Production trust provisioning, release workflow, application wiring, OS installers and real signing remain open.
DIST-13|After any update-related pause use the same REC recovery contract as ordinary restart; check for updates asynchronously from data recovery.
DIST-14|Detailed normative requirements and primary references are UPD-01..UPD-10 in docs/Trading_Terminal_Specification.md.
