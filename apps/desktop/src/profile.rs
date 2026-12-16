//! One writer for the presentation profile. A drag can replace a pending range,
//! never queue unbounded work. No market history or account data goes to disk.
use crate::model::Workspace;
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex},
    thread::{self, JoinHandle},
};

const LIMIT: u64 = 64 * 1024;
const FILE: &str = "workspace.json";

pub fn default_dir() -> io::Result<PathBuf> {
    let root = std::env::var_os("LOCALAPPDATA")
        .filter(|root| !root.is_empty())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "LOCALAPPDATA is not set"))?;
    Ok(PathBuf::from(root).join("Terminal").join("Demo"))
}

pub(crate) fn read(dir: &Path) -> io::Result<Workspace> {
    load(&dir.join(FILE))
}

fn acquire(dir: &Path) -> io::Result<File> {
    fs::create_dir_all(dir)?;
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("workspace.lock"))?;
    lock.try_lock()?;
    Ok(lock)
}

pub(crate) fn install(dir: &Path, ws: &Workspace) -> io::Result<()> {
    let _lock = acquire(dir)?;
    let path = dir.join(FILE);
    // Do not overwrite an existing profile version this executable cannot read.
    load(&path)?;
    replace(&path, ws)
}

fn load(path: &Path) -> io::Result<Workspace> {
    let file = match File::open(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Workspace::default()),
        other => other?,
    };
    let mut bytes = vec![];
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 <= LIMIT
        && let Ok(ws) = serde_json::from_slice::<Workspace>(&bytes)
        && ws.valid()
    {
        return Ok(ws);
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "Unknown or invalid desktop profile",
    ))
}

fn replace(path: &Path, ws: &Workspace) -> io::Result<()> {
    if !ws.valid() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid workspace",
        ));
    }
    let pending = path.with_extension("pending");
    let mut file = File::create(&pending)?;
    file.write_all(&serde_json::to_vec_pretty(ws)?)?;
    file.sync_all()?;
    drop(file);
    fs::rename(pending, path)
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Status {
    #[default]
    Ready,
    Saving,
    Failed,
}

#[derive(Default)]
struct Pending {
    latest: Option<Workspace>,
    status: Status,
    closing: bool,
}

#[derive(Clone, Default)]
pub struct Writer(Arc<(Mutex<Pending>, Condvar)>);

impl Writer {
    pub fn submit(&self, workspace: &Workspace) -> bool {
        if !workspace.valid() {
            return false;
        }
        let (state, wake) = &*self.0;
        let mut state = state.lock().unwrap();
        if state.closing {
            return false;
        }
        state.latest = Some(workspace.clone());
        state.status = Status::Saving;
        wake.notify_one();
        true
    }

    pub fn status(&self) -> Status {
        self.0.0.lock().unwrap().status
    }

    fn run(&self, path: PathBuf, _lock: File) {
        let (state, wake) = &*self.0;
        let mut pending = state.lock().unwrap();
        loop {
            if let Some(ws) = pending.latest.take() {
                drop(pending);
                let result = replace(&path, &ws);
                pending = state.lock().unwrap();
                if pending.latest.is_none() {
                    pending.status = if result.is_ok() {
                        Status::Ready
                    } else {
                        Status::Failed
                    };
                }
            } else if pending.closing {
                return;
            } else {
                pending = wake.wait(pending).unwrap();
            }
        }
    }
}

/// Keep outside the GUI event loop: dropping the last view need not block on disk.
pub struct Profile {
    writer: Writer,
    thread: Option<JoinHandle<()>>,
}

impl Profile {
    pub fn open(dir: &Path) -> io::Result<(Workspace, Self)> {
        let lock = acquire(dir)?;
        let path = dir.join(FILE);
        let ws = load(&path)?;
        let writer = Writer::default();
        let worker = writer.clone();
        let thread = thread::Builder::new()
            .name("workspace".into())
            .spawn(move || worker.run(path, lock))?;
        Ok((
            ws,
            Self {
                writer,
                thread: Some(thread),
            },
        ))
    }

    pub fn writer(&self) -> Writer {
        self.writer.clone()
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        let (state, wake) = &*self.writer.0;
        state.lock().unwrap().closing = true;
        wake.notify_one();
        if self.thread.take().unwrap().join().is_err() || self.writer.status() == Status::Failed {
            eprintln!("Desktop workspace write failed");
        }
    }
}
