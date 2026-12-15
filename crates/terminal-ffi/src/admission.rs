//! Process-wide admission. Charges are conservative reservations, not measured heap.
//! Three of four network units are charged to optional classes, reserving one for
//! Selected. Background/Positions each charge 68 MiB, so they cannot jointly
//! occupy both CPUs; either still fits with Restore/Selected and Save.
//! Study charges 48 MiB, allowing two Studies. Results retained after completion
//! and allocations outside these operations are not covered by this budget.
use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex, OnceLock};
use terminal_runtime::loads::{
    Completion, Handle, Limits, Priority, Request, Resource, ResourceId, ResourceKey, ResourceKind,
    Resources, Scheduler, WorkToken,
};

const MIB: u64 = 1024 * 1024;
const MAX_RECORDS: usize = 128;

#[derive(Clone, Copy, Debug, uniffi::Enum)]
pub enum LoadClassV1 {
    Restore,
    Save,
    Selected,
    Study,
    Background,
    Positions,
    Archive,
    Weights,
}

impl LoadClassV1 {
    fn request(self) -> (Resources, Priority) {
        use LoadClassV1::*;
        let (network, cpu, disk, memory, priority) = match self {
            Restore => (0, 1, 1, 32, Priority::Recovery),
            Save => (0, 0, 1, 4, Priority::Background),
            Selected => (1, 1, 0, 32, Priority::Recovery),
            Study => (1, 1, 0, 48, Priority::Active),
            Background => (3, 1, 0, 68, Priority::Background),
            Positions => (3, 1, 0, 68, Priority::Active),
            Archive => (3, 0, 0, 4, Priority::Background),
            Weights => (3, 0, 0, 4, Priority::Research),
        };
        (
            Resources {
                network,
                cpu,
                disk,
                memory: memory * MIB,
            },
            priority,
        )
    }
}

#[derive(Debug, uniffi::Error)]
pub enum LoadErrorV1 {
    Rejected { reason: String },
}

impl fmt::Display for LoadErrorV1 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for LoadErrorV1 {}

#[derive(Debug, uniffi::Record)]
pub struct LoadUsageV1 {
    pub memory_bytes: u64,
    pub peak_bytes: u64,
    pub network: u32,
    pub cpu: u32,
    pub disk: u32,
    pub queued: u32,
    pub active: u32,
}

struct Entry {
    handle: Handle,
    token: Option<WorkToken>,
    worker: bool,
    claimed: bool,
    retired: bool,
}

struct State {
    scheduler: Scheduler,
    entries: BTreeMap<ResourceId, Entry>,
    version: u64,
    peak: u64,
}

impl State {
    fn new() -> Self {
        Self {
            scheduler: Scheduler::new(Limits {
                resources: Resources {
                    network: 4,
                    cpu: 2,
                    disk: 1,
                    memory: 128 * MIB,
                },
                queued: MAX_RECORDS,
                records: MAX_RECORDS,
                subscribers: MAX_RECORDS,
            }),
            entries: BTreeMap::new(),
            version: 0,
            peak: 0,
        }
    }

    fn dispatch(&mut self) {
        while let Some(work) = self.scheduler.dispatch() {
            self.entries
                .get_mut(&work.token.resource)
                .expect("registered request")
                .token = Some(work.token);
            self.peak = self.peak.max(self.scheduler.used().memory);
        }
    }

    fn retire(&mut self, id: ResourceId, success: bool) -> bool {
        let Some(entry) = self.entries.get_mut(&id) else {
            return false;
        };
        if entry.retired {
            return false;
        }
        entry.retired = true;
        // A running native worker, unlike a pending host operation, owns physical
        // completion. Retiring it invalidates publication but keeps its charge.
        if entry.worker || !success {
            let _ = self.scheduler.cancel(entry.handle);
        }
        let publish = if !entry.worker {
            entry.token.take().is_some_and(|token| {
                self.scheduler
                    .complete(token, if success { Ok(()) } else { Err(1) })
                    == Ok(Completion::Publish)
                    && success
            })
        } else {
            false
        };
        let _ = self.scheduler.release(entry.handle);
        if !entry.worker {
            self.entries.remove(&id);
        }
        self.scheduler.collect(MAX_RECORDS);
        publish
    }

    fn worker_done(&mut self, id: ResourceId) {
        if let Some(entry) = self.entries.get_mut(&id) {
            entry.worker = false;
            if entry.retired {
                if let Some(token) = entry.token.take() {
                    let _ = self.scheduler.complete(token, Err(1));
                }
                self.entries.remove(&id);
                self.scheduler.collect(MAX_RECORDS);
            }
        }
    }
}

pub(crate) struct Admission(Mutex<State>);

impl Admission {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self(Mutex::new(State::new())))
    }

    pub(crate) fn request(
        self: &Arc<Self>,
        class: LoadClassV1,
        key: String,
    ) -> Result<Arc<LoadTicketV1>, LoadErrorV1> {
        let mut state = self.0.lock().unwrap();
        let version = state
            .version
            .checked_add(1)
            .ok_or_else(|| LoadErrorV1::Rejected {
                reason: "operation IDs exhausted".into(),
            })?;
        let (resources, priority) = class.request();
        let handle = state
            .scheduler
            .request(Request {
                resource: Resource {
                    kind: ResourceKind("ffi-load-v1".into()),
                    key: ResourceKey(key),
                    version,
                },
                resources,
                dependencies: Vec::new(),
                priority,
                deadline: None,
            })
            .map_err(|error| LoadErrorV1::Rejected {
                reason: format!("{error:?}"),
            })?;
        state.version = version;
        state.entries.insert(
            handle.resource,
            Entry {
                handle,
                token: None,
                worker: false,
                claimed: false,
                retired: false,
            },
        );
        Ok(Arc::new(LoadTicketV1 {
            admission: self.clone(),
            id: handle.resource,
        }))
    }

    #[cfg(test)]
    pub(crate) fn memory_used(&self) -> u64 {
        self.0.lock().unwrap().scheduler.used().memory
    }
}

fn global() -> &'static Arc<Admission> {
    static INSTANCE: OnceLock<Arc<Admission>> = OnceLock::new();
    INSTANCE.get_or_init(Admission::new)
}

#[uniffi::export]
pub fn request_load_v1(class: LoadClassV1, key: String) -> Result<Arc<LoadTicketV1>, LoadErrorV1> {
    global().request(class, key)
}

#[uniffi::export]
pub fn load_usage_v1() -> LoadUsageV1 {
    let state = global().0.lock().unwrap();
    let used = state.scheduler.used();
    LoadUsageV1 {
        memory_bytes: used.memory,
        peak_bytes: state.peak,
        network: used.network as u32,
        cpu: used.cpu as u32,
        disk: used.disk as u32,
        queued: state
            .entries
            .values()
            .filter(|e| !e.retired && e.token.is_none())
            .count() as u32,
        active: state.entries.values().filter(|e| e.token.is_some()).count() as u32,
    }
}

#[derive(uniffi::Object)]
pub struct LoadTicketV1 {
    admission: Arc<Admission>,
    id: ResourceId,
}

#[uniffi::export]
impl LoadTicketV1 {
    /// Nonblocking: dispatch all currently fitting requests and retain their tokens.
    pub fn admitted(&self) -> bool {
        let mut state = self.admission.0.lock().unwrap();
        state.dispatch();
        state
            .entries
            .get(&self.id)
            .is_some_and(|e| !e.retired && e.token.is_some())
    }

    /// Exactly one caller may retire a ticket; a worker still running cannot publish.
    pub fn finish(&self, success: bool) -> bool {
        self.admission.0.lock().unwrap().retire(self.id, success)
    }
}

impl LoadTicketV1 {
    pub(crate) fn claim(self: &Arc<Self>) -> Option<WorkerLease> {
        let mut state = self.admission.0.lock().unwrap();
        let entry = state.entries.get_mut(&self.id)?;
        if entry.retired || entry.claimed || entry.token.is_none() {
            return None;
        }
        entry.worker = true;
        entry.claimed = true;
        Some(WorkerLease(self.clone()))
    }
}

impl Drop for LoadTicketV1 {
    fn drop(&mut self) {
        self.admission.0.lock().unwrap().retire(self.id, false);
    }
}

pub(crate) struct WorkerLease(Arc<LoadTicketV1>);
impl WorkerLease {
    pub(crate) fn is_live(&self) -> bool {
        self.0
            .admission
            .0
            .lock()
            .unwrap()
            .entries
            .get(&self.0.id)
            .is_some_and(|entry| !entry.retired)
    }
}
impl Drop for WorkerLease {
    fn drop(&mut self) {
        self.0.admission.0.lock().unwrap().worker_done(self.0.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ticket(a: &Arc<Admission>, class: LoadClassV1, key: &str) -> Arc<LoadTicketV1> {
        a.request(class, key.into()).unwrap()
    }

    #[test]
    fn optional_lane_cannot_block_mandatory_and_two_studies_fit() {
        for class in [
            LoadClassV1::Background,
            LoadClassV1::Positions,
            LoadClassV1::Archive,
            LoadClassV1::Weights,
        ] {
            let a = Admission::new();
            let optional = ticket(&a, class, "optional");
            assert!(optional.admitted());
            let selected = ticket(&a, LoadClassV1::Selected, "selected");
            let restore = ticket(&a, LoadClassV1::Restore, "restore");
            // Background and Positions each use one CPU: mandatory operations
            // can run separately, without waiting for the optional holder.
            assert!(selected.admitted());
            assert!(selected.finish(true));
            assert!(restore.admitted());
            assert!(restore.finish(true));
            assert!(optional.finish(true));
            assert_eq!(a.memory_used(), 0);
        }
        let a = Admission::new();
        let one = ticket(&a, LoadClassV1::Study, "same");
        let two = ticket(&a, LoadClassV1::Study, "same");
        assert!(one.admitted() && two.admitted());
        assert_eq!(a.memory_used(), 96 * MIB);
        assert!(one.finish(true) && two.finish(true));
    }

    #[test]
    fn queued_retirement_duplicate_claim_and_host_only_completion() {
        let a = Admission::new();
        let background = ticket(&a, LoadClassV1::Background, "a");
        assert!(background.admitted());
        let positions = ticket(&a, LoadClassV1::Positions, "b");
        assert!(!positions.admitted());
        assert!(!positions.finish(true));
        assert!(background.finish(true));
        assert!(!background.finish(true));
        assert_eq!(a.memory_used(), 0);
        let host_only = ticket(&a, LoadClassV1::Selected, "empty-or-network-error");
        assert!(host_only.admitted());
        assert!(!host_only.finish(false));
        assert_eq!(a.memory_used(), 0);
        let work = ticket(&a, LoadClassV1::Study, "worker");
        assert!(work.admitted());
        let lease = work.claim().unwrap();
        assert!(work.claim().is_none());
        drop(lease);
        assert!(work.claim().is_none());
        assert!(work.finish(true));
    }

    #[test]
    fn records_and_identifier_lengths_are_bounded() {
        let a = Admission::new();
        assert!(a.request(LoadClassV1::Save, "x".repeat(257)).is_err());
        let all: Vec<_> = (0..MAX_RECORDS)
            .map(|_| ticket(&a, LoadClassV1::Save, "same"))
            .collect();
        assert!(a.request(LoadClassV1::Save, "extra".into()).is_err());
        drop(all);
        assert!(a.request(LoadClassV1::Save, "reclaimed".into()).is_ok());
    }

    #[test]
    fn dropping_host_handle_does_not_release_a_live_worker() {
        let a = Admission::new();
        let work = ticket(&a, LoadClassV1::Study, "owned");
        assert!(work.admitted());
        let lease = work.claim().unwrap();
        drop(work);
        assert_eq!(a.memory_used(), 48 * MIB);
        drop(lease);
        assert_eq!(a.memory_used(), 0);
    }
}
