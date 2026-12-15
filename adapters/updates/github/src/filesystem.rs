use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};

use tempfile::TempDir;
use terminal_update::{
    check_cancelled, Cancellation, StagingStore, StagingTransaction, UpdateError, VerifiedPayload,
};

pub struct FilesystemStage {
    root: PathBuf,
}

impl FilesystemStage {
    /// The caller provides an existing app-private directory, separate from the active install,
    /// with ACLs excluding other users. Do not initialize with a shared downloads or temp folder.
    pub fn new(app_private_root: &Path) -> io::Result<Self> {
        let root = app_private_root.canonicalize()?;
        if !root.is_dir() {
            return Err(io::Error::new(io::ErrorKind::NotADirectory, "staging root"));
        }
        Ok(Self { root })
    }
}

pub struct PendingFile {
    file: File,
    directory: TempDir,
}

#[derive(Debug)]
pub struct VerifiedFile {
    directory: TempDir,
}

impl VerifiedFile {
    /// Valid only while this handle is owned. An OS installer which reads asynchronously must
    /// retain the staged update until it has consumed the file.
    pub fn path(&self) -> PathBuf {
        self.directory.path().join("package")
    }
}

impl StagingStore for FilesystemStage {
    type Transaction = PendingFile;

    fn begin(&self, size: NonZeroU64) -> Result<PendingFile, UpdateError> {
        if fs4::available_space(&self.root)? < size.get() {
            return Err(io::Error::other("insufficient free space for staged package").into());
        }
        let mut builder = tempfile::Builder::new();
        builder.prefix(".terminal-update-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let directory = builder.tempdir_in(&self.root)?;
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(directory.path().join("partial"))?;
        Ok(PendingFile { file, directory })
    }
}

impl Write for PendingFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.file.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl StagingTransaction for PendingFile {
    type Artifact = VerifiedFile;

    fn commit(
        self,
        _: VerifiedPayload,
        cancel: &dyn Cancellation,
    ) -> Result<VerifiedFile, UpdateError> {
        let PendingFile { file, directory } = self;
        // Preserve drop order on failure: close the file before removing its directory.
        let synced = file.sync_all();
        drop(file);
        synced?;
        check_cancelled(cancel)?;
        // Same private directory/filesystem: the ready path never names incomplete bytes.
        fs::rename(
            directory.path().join("partial"),
            directory.path().join("package"),
        )?;
        Ok(VerifiedFile { directory })
    }
}
