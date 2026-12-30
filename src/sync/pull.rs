//! `EvsePull` — one pull in progress.

use std::collections::BTreeSet;

use serde::Deserialize;
use serde_json::value::RawValue;

use super::planner::PullKind;
use super::repository::{Applied, Change, EvseRepository, SyncState};
use crate::cpo::DeltaType;
use crate::emp::{Page, PullEvseDataRecord, PullEvseDataRequest};
use crate::types::{EvseId, StatusCode};

/// Why a pull could not be applied or finished. The copy stays usable, and the next pull repairs it.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PullError<E: core::error::Error + 'static> {
    /// The repository failed.
    #[error("the repository failed: {0}")]
    Repository(#[source] E),
    /// The page is an error answer in the shape of a page.
    #[error("page {page} reports a failure: {status}")]
    PageFailed {
        /// Which page.
        page: u32,
        /// What it reports.
        status: StatusCode,
    },
    /// The page is empty although the pages before it announced more. Ending the pull here would
    /// commit a fragment.
    #[error("page {page} of {total} is empty")]
    EmptyPage {
        /// Which page.
        page: u32,
        /// How many pages were announced.
        total: u32,
    },
    /// Every page has been applied already.
    #[error("the pull has no further page")]
    NoFurtherPage,
    /// There are pages left, so the copy is not complete.
    #[error("the pull is unfinished: page {next} has not been applied")]
    Unfinished {
        /// The page that is missing.
        next: u32,
    },
}

/// A record that did not decode. The copy keeps the version it had.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkippedRecord {
    /// Which charging point, when at least the id could be read.
    pub evse_id: Option<EvseId>,
    /// Which page it was on.
    pub page: u32,
    /// What is wrong with it.
    pub message: String,
}

/// What a completed pull did.
#[derive(Clone, Debug, PartialEq)]
#[must_use = "it names the records that were skipped"]
pub struct SyncReport {
    /// What kind of pull it was.
    pub kind: PullKind,
    /// What changed in the copy, page by page.
    pub applied: Applied,
    /// Records removed because a full pull no longer contained them.
    pub removed: u64,
    /// Records a full pull did not contain, kept because the pull could not prove them gone: the
    /// data changed while its pages were fetched, or a record could not be identified.
    pub retained: u64,
    /// Records that did not decode.
    pub skipped: Vec<SkippedRecord>,
    /// Pages whose paging fields contradicted each other.
    pub inconsistencies: Vec<String>,
}

/// One pull of EVSE data in progress: fetch [`next_page`](Self::next_page) until there is none,
/// [`apply`](Self::apply) each, then [`finish`](Self::finish).
///
/// [`EmpClient::sync_evse_data`](crate::client::EmpClient::sync_evse_data) does all of that. Use
/// this directly to report progress or to bring your own transport.
///
/// Nothing is removed by a full pull, and the state does not move, before `finish`. Dropping a pull
/// halfway is safe.
#[derive(Clone, Debug)]
pub struct EvsePull {
    request: PullEvseDataRequest,
    next: Option<u32>,
    next_state: SyncState,
    /// Every charging point a full pull has named so far.
    seen: BTreeSet<EvseId>,
    /// `totalElements` of the first page, until a page disagrees.
    total: Option<u64>,
    provable: bool,
    report: SyncReport,
}

impl EvsePull {
    pub(super) const fn new(kind: PullKind, request: PullEvseDataRequest, next_state: SyncState) -> Self {
        Self {
            request,
            next: Some(0),
            next_state,
            seen: BTreeSet::new(),
            total: None,
            provable: true,
            report: SyncReport {
                kind,
                applied: Applied { inserted: 0, updated: 0, deleted: 0 },
                removed: 0,
                retained: 0,
                skipped: vec![],
                inconsistencies: vec![],
            },
        }
    }

    /// What kind of pull this is.
    #[must_use]
    pub const fn kind(&self) -> &PullKind {
        &self.report.kind
    }

    /// The request to send for every page.
    #[must_use]
    pub const fn request(&self) -> &PullEvseDataRequest {
        &self.request
    }

    /// The number of the page to fetch next, or `None` when every page has been applied.
    #[must_use]
    pub const fn next_page(&self) -> Option<u32> {
        self.next
    }

    /// The state [`finish`](Self::finish) will store.
    #[must_use]
    pub const fn next_state(&self) -> &SyncState {
        &self.next_state
    }

    /// Applies the page that was fetched, with its records still undecoded.
    ///
    /// # Errors
    ///
    /// [`PullError`]. The same page may be applied again after an error.
    pub async fn apply<R: EvseRepository>(
        &mut self,
        repository: &mut R,
        page: Page<Box<RawValue>>,
    ) -> Result<(), PullError<R::Error>> {
        let number = self.next.unwrap_or_default();
        let mut skipped = vec![];
        let page = page.filter_map(|raw| match serde_json::from_str(raw.get()) {
            Ok(record) => Some(record),
            Err(error) => {
                skipped.push(SkippedRecord {
                    evse_id: evse_id_of(&raw),
                    page: number,
                    message: error.to_string(),
                });
                None
            }
        });
        self.apply_decoded(repository, page, skipped).await
    }

    /// Applies the page that was fetched, when its records are decoded already.
    ///
    /// # Errors
    ///
    /// [`PullError`]. The same page may be applied again after an error.
    pub async fn apply_records<R: EvseRepository>(
        &mut self,
        repository: &mut R,
        page: Page<PullEvseDataRecord>,
    ) -> Result<(), PullError<R::Error>> {
        self.apply_decoded(repository, page, vec![]).await
    }

    async fn apply_decoded<R: EvseRepository>(
        &mut self,
        repository: &mut R,
        page: Page<PullEvseDataRecord>,
        skipped: Vec<SkippedRecord>,
    ) -> Result<(), PullError<R::Error>> {
        let number = self.next.ok_or(PullError::NoFurtherPage)?;
        if let Some(status) = page.failure() {
            return Err(PullError::PageFailed { page: number, status: status.clone() });
        }
        let records = page.content.len() + skipped.len();
        if records == 0 && page.total_elements > 0 && number < page.total_pages {
            return Err(PullError::EmptyPage { page: number, total: page.total_pages });
        }
        let step = page.after(number, records);
        let total = page.total_elements;
        let full = matches!(self.report.kind, PullKind::Full(_));
        let mut named: Vec<EvseId> = skipped.iter().filter_map(|s| s.evse_id.clone()).collect();
        let changes: Vec<Change> = page.content.into_iter().map(change).collect();
        if full {
            named.extend(changes.iter().map(|change| match change {
                Change::Upsert(record) => record.evse_id.clone(),
                Change::Delete(id) => id.clone(),
            }));
        }
        if !changes.is_empty() {
            self.report.applied += repository.apply(changes).await.map_err(PullError::Repository)?;
        }

        // Only now: a page that failed to apply must be able to come again.
        if full {
            self.seen.extend(named);
            self.provable &=
                skipped.iter().all(|s| s.evse_id.is_some()) && *self.total.get_or_insert(total) == total;
        }
        self.report.skipped.extend(skipped);
        self.report.inconsistencies.extend(step.complaint);
        self.next = step.next;
        Ok(())
    }

    /// Completes the pull: removes what a full pull proved gone, then moves the state.
    ///
    /// # Errors
    ///
    /// [`PullError::Unfinished`] when a page is missing, or whatever the repository returns. The
    /// state has not moved then.
    pub async fn finish<R: EvseRepository>(
        mut self,
        repository: &mut R,
    ) -> Result<SyncReport, PullError<R::Error>> {
        if let Some(next) = self.next {
            return Err(PullError::Unfinished { next });
        }
        if matches!(self.report.kind, PullKind::Full(_)) {
            let held = repository.evse_ids().await.map_err(PullError::Repository)?;
            let unseen: Vec<Change> =
                held.into_iter().filter(|id| !self.seen.contains(id)).map(Change::Delete).collect();
            // Paging by offset over data that changes underneath can step over a live record. And
            // an answer without a single charging point says more about the query than about them.
            let seen = self.seen.len() as u64;
            if self.provable && seen > 0 && self.total == Some(seen) {
                if !unseen.is_empty() {
                    self.report.removed =
                        repository.apply(unseen).await.map_err(PullError::Repository)?.deleted;
                }
            } else {
                self.report.retained = unseen.len() as u64;
                let total = self.total.unwrap_or_default();
                if seen != total {
                    self.report.inconsistencies.push(format!("the pages named {seen} of {total} records"));
                }
            }
        }
        repository.set_state(self.next_state).await.map_err(PullError::Repository)?;
        Ok(self.report)
    }
}

/// `deltaType` says what happened since the last call, not what the charging point is, so it
/// decides the change and is not stored.
fn change(mut record: PullEvseDataRecord) -> Change {
    match record.delta_type.take() {
        Some(DeltaType::Delete) => Change::Delete(record.evse_id),
        _ => Change::Upsert(Box::new(record)),
    }
}

fn evse_id_of(raw: &RawValue) -> Option<EvseId> {
    #[derive(Deserialize)]
    struct Named {
        #[serde(rename = "EvseID")]
        evse_id: String,
    }
    serde_json::from_str::<Named>(raw.get()).ok()?.evse_id.parse().ok()
}
