//! Deterministic, create-only object store shared by the archive integration tests.

use std::collections::HashMap;
use std::io::{Read, Write};
use terminal_application::archive::{
    ArchiveId, ArchiveStore, Budget, Error, ExportPermission, ExportPolicy, HistoryRow,
    HistorySnapshot, ObjectKey, Put, Result, SeriesIdentity,
};

pub(super) struct TestStore<'a> {
    id: ArchiveId,
    pub(super) objects: &'a mut HashMap<ObjectKey, Vec<u8>>,
    pub(super) gets: Vec<ObjectKey>,
    pub(super) sizes: Vec<ObjectKey>,
}

impl<'a> TestStore<'a> {
    pub(super) fn connect(id: &ArchiveId, objects: &'a mut HashMap<ObjectKey, Vec<u8>>) -> Self {
        Self {
            id: id.clone(),
            objects,
            gets: Vec::new(),
            sizes: Vec::new(),
        }
    }

    fn body(&self, key: ObjectKey) -> Result<&[u8]> {
        self.objects
            .get(&key)
            .map(Vec::as_slice)
            .ok_or(Error::Missing)
    }
}

impl ArchiveStore for TestStore<'_> {
    fn identity(&self) -> &ArchiveId {
        &self.id
    }

    fn put(
        &mut self,
        key: ObjectKey,
        size: u64,
        input: &mut dyn Read,
        budget: Budget<'_>,
    ) -> Result<Put> {
        budget.check()?;
        if self.objects.contains_key(&key) {
            return Ok(Put::AlreadyExists);
        }
        let mut bytes = Vec::new();
        input
            .take(size.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|_| Error::LocalIo)?;
        if bytes.len() as u64 != size {
            return Err(Error::Integrity);
        }
        self.objects.insert(key, bytes);
        Ok(Put::Created)
    }

    fn get(
        &mut self,
        key: ObjectKey,
        limit: u64,
        out: &mut dyn Write,
        budget: Budget<'_>,
    ) -> Result<u64> {
        budget.check()?;
        self.gets.push(key);
        let bytes = self.body(key)?;
        let size = bytes.len() as u64;
        if size > limit {
            return Err(Error::Limit);
        }
        out.write_all(bytes).map_err(|_| Error::LocalIo)?;
        Ok(size)
    }

    fn size(&mut self, key: ObjectKey, budget: Budget<'_>) -> Result<u64> {
        budget.check()?;
        self.sizes.push(key);
        Ok(self.body(key)?.len() as u64)
    }

    fn manifests(&mut self, offset: u32, limit: u32, budget: Budget<'_>) -> Result<Vec<ObjectKey>> {
        budget.check()?;
        let mut manifests: Vec<_> = self
            .objects
            .keys()
            .filter_map(|&key| match key {
                ObjectKey::Manifest { generation, hash } => Some((generation, hash, key)),
                _ => None,
            })
            .collect();
        manifests
            .sort_unstable_by_key(|&(generation, hash, _)| (std::cmp::Reverse(generation), hash));
        Ok(manifests
            .into_iter()
            .skip(offset as usize)
            .take(limit as usize)
            .map(|(_, _, key)| key)
            .collect())
    }
}

pub(super) struct ExportAllowed;

impl ExportPolicy for ExportAllowed {
    fn cloud_export(&self, _: &SeriesIdentity) -> ExportPermission {
        ExportPermission::Granted
    }
}

pub(super) struct Snapshot<I>(pub(super) I);

impl<I: Iterator<Item = HistoryRow>> HistorySnapshot for Snapshot<I> {
    fn next_row(&mut self) -> Result<Option<HistoryRow>> {
        Ok(self.0.next())
    }
}
