//! Where an EMP's copy of the EVSE world lives.

use core::convert::Infallible;
use core::future::Future;
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::emp::PullEvseDataRecord;
use crate::types::{DateTime, EvseId};

/// What a copy has to remember between two pulls.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SyncState {
    /// Where the next delta starts.
    pub watermark: DateTime,
    /// When the last completed full pull started.
    pub baseline: DateTime,
}

/// One change to the copy.
#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    /// Store this record, replacing any with the same `EvseID`.
    Upsert(Box<PullEvseDataRecord>),
    /// Remove the record with this id, if there is one.
    Delete(EvseId),
}

/// What a repository did with a batch of changes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Applied {
    /// Records that were not there before.
    pub inserted: u64,
    /// Records that replaced an existing one.
    pub updated: u64,
    /// Records that were removed.
    pub deleted: u64,
}

impl core::ops::AddAssign for Applied {
    fn add_assign(&mut self, other: Self) {
        self.inserted += other.inserted;
        self.updated += other.updated;
        self.deleted += other.deleted;
    }
}

/// Somewhere to keep an EMP's copy of the charging points it can route to.
///
/// Implement it over your database. [`apply`](Self::apply) gets one page at a time, so one page is
/// one transaction. No transaction has to span a pull: until
/// [`set_state`](Self::set_state) is called, repeating the pull repairs whatever was left behind.
///
/// Compare ids as [`EvseId`] does — [`EvseId::canonical`] is the key to store.
pub trait EvseRepository: Send + Sync {
    /// What can go wrong in the store.
    type Error: core::error::Error + Send + Sync + 'static;

    /// The state the last completed pull left, or `None` before the first.
    fn state(&self) -> impl Future<Output = Result<Option<SyncState>, Self::Error>> + Send;

    /// Remembers the state. Called once, after every page of a pull was applied.
    fn set_state(&mut self, state: SyncState) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Whether the copy holds no record at all.
    fn is_empty(&self) -> impl Future<Output = Result<bool, Self::Error>> + Send;

    /// The id of every record held. Only called at the end of a full pull.
    fn evse_ids(&self) -> impl Future<Output = Result<Vec<EvseId>, Self::Error>> + Send;

    /// Applies `changes` in order. Applying the same batch twice must leave the same copy.
    fn apply(&mut self, changes: Vec<Change>) -> impl Future<Output = Result<Applied, Self::Error>> + Send;
}

/// An [`EvseRepository`] in memory, for tests and for fleets that fit.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct InMemoryEvseRepository {
    pub(super) records: BTreeMap<EvseId, PullEvseDataRecord>,
    pub(super) state: Option<SyncState>,
}

impl InMemoryEvseRepository {
    /// An empty repository.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The record for `evse_id`, however the id is spelled.
    #[must_use]
    pub fn get(&self, evse_id: &EvseId) -> Option<&PullEvseDataRecord> {
        self.records.get(evse_id)
    }

    /// Every record, in `EvseID` order.
    pub fn iter(&self) -> impl Iterator<Item = &PullEvseDataRecord> {
        self.records.values()
    }

    /// How many records are held.
    #[must_use]
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// Whether no record is held.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub(super) fn change(&mut self, changes: Vec<Change>) -> Applied {
        let mut applied = Applied::default();
        for change in changes {
            match change {
                Change::Upsert(record) => {
                    // Removed first: `insert` alone would keep the old spelling of an equal key.
                    let known = self.records.remove(&record.evse_id).is_some();
                    self.records.insert(record.evse_id.clone(), *record);
                    if known { applied.updated += 1 } else { applied.inserted += 1 }
                }
                Change::Delete(id) => applied.deleted += u64::from(self.records.remove(&id).is_some()),
            }
        }
        applied
    }
}

impl EvseRepository for InMemoryEvseRepository {
    type Error = Infallible;

    async fn state(&self) -> Result<Option<SyncState>, Infallible> {
        Ok(self.state.clone())
    }

    async fn set_state(&mut self, state: SyncState) -> Result<(), Infallible> {
        self.state = Some(state);
        Ok(())
    }

    async fn is_empty(&self) -> Result<bool, Infallible> {
        Ok(self.records.is_empty())
    }

    async fn evse_ids(&self) -> Result<Vec<EvseId>, Infallible> {
        Ok(self.records.keys().cloned().collect())
    }

    async fn apply(&mut self, changes: Vec<Change>) -> Result<Applied, Infallible> {
        Ok(self.change(changes))
    }
}
