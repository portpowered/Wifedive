//! The store in memory: the update objects a session wrote, in order, bounded by bytes. Nothing
//! survives the call. The tests' store, and a call's when the instance has no data directory.

use std::sync::Arc;

use portos_skydive_core::ids::Revision;
use portos_skydive_core::wire::archive::archive_pages;

use super::{PageSource, STORE_BYTES, Store, StoreError};

/// The store is full: the update would take it past its byte cap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreFull;

/// The updates a session has written, bounded by bytes.
#[derive(Debug, Default)]
pub struct MemStore {
    bodies: Vec<Arc<[u8]>>,
    revisions: Vec<Revision>,
    bytes: usize,
}

impl MemStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Writes one update object as `revision`.
    ///
    /// # Errors
    /// [`StoreFull`] when the update would take the store past [`STORE_BYTES`]; nothing is written.
    pub fn put(&mut self, revision: Revision, body: Arc<[u8]>) -> Result<(), StoreFull> {
        let bytes = self.bytes.checked_add(body.len()).filter(|b| *b <= STORE_BYTES).ok_or(StoreFull)?;
        self.bytes = bytes;
        self.bodies.push(body);
        self.revisions.push(revision);
        Ok(())
    }

    /// The updates written so far, in order (cheap to clone).
    #[must_use]
    pub fn bodies(&self) -> &[Arc<[u8]>] {
        &self.bodies
    }

    /// The revisions written, in order.
    #[must_use]
    pub fn revisions(&self) -> &[Revision] {
        &self.revisions
    }

    /// Bytes held.
    #[must_use]
    pub const fn bytes(&self) -> usize {
        self.bytes
    }
}

impl Store for MemStore {
    fn apply(&mut self, revision: Revision, body: Arc<[u8]>) -> Result<(), StoreError> {
        self.put(revision, body).map_err(|StoreFull| StoreError::Full)
    }

    /// Memory is as durable as it gets: every apply is already committed.
    fn commit(&mut self) -> Result<(), StoreError> {
        Ok(())
    }

    fn pages(&self, origin: Revision) -> Option<Vec<Vec<u8>>> {
        self.page_source(origin).map(|build| build())
    }

    /// The bodies up to `origin`, shared (a copy of their pointers): the encoder builds the pages.
    fn page_source(&self, origin: Revision) -> Option<PageSource> {
        let count = if let Some(i) = self.revisions.iter().position(|r| *r == origin) {
            i.saturating_add(1)
        } else if origin.0 == portos_skydive_transport::profile::FIRST_RUN_REVISION {
            0
        } else {
            return None;
        };
        let bodies: Vec<Arc<[u8]>> = self.bodies.iter().take(count).cloned().collect();
        Some(Box::new(move || archive_pages(bodies.iter().map(AsRef::as_ref))))
    }
}
