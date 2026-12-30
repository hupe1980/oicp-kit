//! Deciding what kind of pull to make.

use core::fmt;
use core::time::Duration;

use super::pull::EvsePull;
use super::repository::{EvseRepository, SyncState};
use crate::emp::PullEvseDataRequest;
use crate::types::{DateTime, GeoCoordinatesFormat, ProviderId};

/// What kind of pull was made.
#[derive(Clone, Debug, PartialEq)]
pub enum PullKind {
    /// Everything, for this reason.
    Full(FullPullReason),
    /// The changes since this instant.
    Delta {
        /// The `LastCall` that was sent.
        since: DateTime,
    },
}

impl fmt::Display for PullKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Full(reason) => write!(f, "full pull: {reason}"),
            Self::Delta { since } => write!(f, "delta since {since}"),
        }
    }
}

/// Why everything was pulled rather than a delta.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FullPullReason {
    /// No pull has completed yet.
    NoBaseline,
    /// The copy is empty, so there is nothing for a delta to build on.
    EmptyRepository,
    /// The watermark is older than [`Planner::max_delta_age`].
    WatermarkTooOld,
    /// The watermark is in the future: a clock went backwards, and a delta would return nothing.
    WatermarkInFuture,
    /// The last full pull is older than [`Planner::baseline_interval`].
    BaselineDue,
    /// It was asked for.
    Requested,
}

impl fmt::Display for FullPullReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NoBaseline => "nothing has been pulled yet",
            Self::EmptyRepository => "the local copy is empty",
            Self::WatermarkTooOld => "the watermark is older than the maximum delta age",
            Self::WatermarkInFuture => "the watermark is in the future",
            Self::BaselineDue => "the last full pull is too long ago",
            Self::Requested => "a new baseline was requested",
        })
    }
}

/// Decides whether the next pull of EVSE data is a full one or a delta.
///
/// ```
/// # use oicp_kit::sync::Planner;
/// # use oicp_kit::types::GeoCoordinatesFormat;
/// # use core::time::Duration;
/// let planner = Planner {
///     baseline_interval: Duration::from_secs(24 * 60 * 60),
///     ..Planner::new("DE-DCB".parse()?, GeoCoordinatesFormat::Google)
/// };
/// # Ok::<(), oicp_kit::types::IdError>(())
/// ```
#[derive(Clone, Debug)]
pub struct Planner {
    /// The EMP doing the pulling.
    pub provider_id: ProviderId,
    /// Which notation coordinates come back in. Changing it takes a new baseline to reach every
    /// record.
    pub geo_format: GeoCoordinatesFormat,
    /// How old a watermark may be before a delta is no longer trusted. The default is 24 hours;
    /// OICP documents no retention for changes.
    pub max_delta_age: Duration,
    /// How long to live on deltas before pulling everything again. The default is seven days.
    ///
    /// A full pull is what heals whatever deltas cannot: a record that did not decode, or one that
    /// moved between two pages while they were fetched.
    pub baseline_interval: Duration,
    /// How far to hold the watermark back. The default is five minutes.
    ///
    /// `LastCall` is read by Hubject's clock and written by yours. If yours runs fast, changes in
    /// between would never be sent; held back, they arrive twice, which is harmless.
    pub clock_skew_guard: Duration,
}

impl Planner {
    /// A planner with the default intervals.
    #[must_use]
    pub const fn new(provider_id: ProviderId, geo_format: GeoCoordinatesFormat) -> Self {
        Self {
            provider_id,
            geo_format,
            max_delta_age: Duration::from_secs(24 * 60 * 60),
            baseline_interval: Duration::from_secs(7 * 24 * 60 * 60),
            clock_skew_guard: Duration::from_secs(5 * 60),
        }
    }

    /// Starts the pull that is due. Changes nothing in `repository`.
    ///
    /// # Errors
    ///
    /// Whatever the repository returns.
    pub async fn begin<R: EvseRepository>(&self, repository: &R) -> Result<EvsePull, R::Error> {
        self.begin_at(repository, DateTime::now()).await
    }

    /// [`begin`](Self::begin) at a given instant, for tests.
    ///
    /// # Errors
    ///
    /// Whatever the repository returns.
    pub async fn begin_at<R: EvseRepository>(
        &self,
        repository: &R,
        now: DateTime,
    ) -> Result<EvsePull, R::Error> {
        let state = repository.state().await?;
        let empty = state.is_some() && repository.is_empty().await?;
        Ok(match self.delta_base(state, empty, &now) {
            Ok(state) => EvsePull::new(
                PullKind::Delta { since: state.watermark.clone() },
                PullEvseDataRequest::delta(self.provider_id.clone(), self.geo_format, state.watermark),
                SyncState { watermark: self.held_back(&now), baseline: state.baseline },
            ),
            Err(reason) => self.full(reason, now),
        })
    }

    /// Starts a full pull, whatever is due.
    #[must_use]
    pub fn begin_baseline(&self) -> EvsePull {
        self.full(FullPullReason::Requested, DateTime::now())
    }

    fn full(&self, reason: FullPullReason, now: DateTime) -> EvsePull {
        EvsePull::new(
            PullKind::Full(reason),
            PullEvseDataRequest::full(self.provider_id.clone(), self.geo_format),
            SyncState { watermark: self.held_back(&now), baseline: now },
        )
    }

    fn held_back(&self, now: &DateTime) -> DateTime {
        match (now.as_offset(), time::Duration::try_from(self.clock_skew_guard)) {
            (Some(instant), Ok(guard)) => DateTime::from_offset(instant - guard),
            _ => now.clone(),
        }
    }

    /// The state a delta can build on, or why there is none.
    fn delta_base(
        &self,
        state: Option<SyncState>,
        empty: bool,
        now: &DateTime,
    ) -> Result<SyncState, FullPullReason> {
        let state = state.ok_or(FullPullReason::NoBaseline)?;
        if empty {
            return Err(FullPullReason::EmptyRepository);
        }
        let (Some(now), Some(watermark), Some(baseline)) =
            (now.as_offset(), state.watermark.as_offset(), state.baseline.as_offset())
        else {
            return Err(FullPullReason::NoBaseline);
        };
        if watermark > now {
            Err(FullPullReason::WatermarkInFuture)
        } else if (now - watermark).unsigned_abs() > self.max_delta_age {
            Err(FullPullReason::WatermarkTooOld)
        } else if (now - baseline).unsigned_abs() > self.baseline_interval {
            Err(FullPullReason::BaselineDue)
        } else {
            Ok(state)
        }
    }
}

// Fixtures come from `testkit::samples`, so these tests compile when that feature is on.
#[cfg(all(test, feature = "testkit"))]
mod tests {
    use super::*;
    use crate::sync::{Change, InMemoryEvseRepository};
    use crate::testkit::samples;
    use crate::types::Validate as _;

    fn planner() -> Planner {
        Planner::new("DE-DCB".parse().unwrap(), GeoCoordinatesFormat::Google)
    }

    async fn copy(watermark: &str, baseline: &str) -> InMemoryEvseRepository {
        let mut copy = InMemoryEvseRepository::new();
        copy.apply(vec![Change::Upsert(Box::new(samples::pull_evse_data_record("DE*ABC*E1")))])
            .await
            .unwrap();
        let state = SyncState { watermark: watermark.parse().unwrap(), baseline: baseline.parse().unwrap() };
        copy.set_state(state).await.unwrap();
        copy
    }

    async fn kind(planner: &Planner, copy: &InMemoryEvseRepository, now: &str) -> PullKind {
        planner.begin_at(copy, now.parse().unwrap()).await.unwrap().kind().clone()
    }

    #[tokio::test]
    async fn each_reason_for_a_full_pull_is_recognised() {
        use FullPullReason::{BaselineDue, EmptyRepository, NoBaseline, WatermarkInFuture, WatermarkTooOld};
        let planner = planner();
        let recent = "2026-08-31T11:00:00Z";
        let now = "2026-08-31T12:00:00Z";

        assert_eq!(kind(&planner, &InMemoryEvseRepository::new(), now).await, PullKind::Full(NoBaseline));

        let mut emptied = copy(recent, recent).await;
        emptied.apply(vec![Change::Delete("DE*ABC*E1".parse().unwrap())]).await.unwrap();
        assert_eq!(kind(&planner, &emptied, now).await, PullKind::Full(EmptyRepository));

        for (watermark, baseline, reason) in [
            ("2026-08-30T11:59:59Z", recent, WatermarkTooOld),
            ("2026-08-31T12:00:01Z", recent, WatermarkInFuture),
            (recent, "2026-08-24T11:59:59Z", BaselineDue),
        ] {
            assert_eq!(kind(&planner, &copy(watermark, baseline).await, now).await, PullKind::Full(reason));
        }
        assert_eq!(*planner.begin_baseline().kind(), PullKind::Full(FullPullReason::Requested));
    }

    #[tokio::test]
    async fn exactly_at_a_limit_is_still_a_delta() {
        let copy = copy("2026-08-30T12:00:00Z", "2026-08-24T12:00:00Z").await;
        let kind = kind(&planner(), &copy, "2026-08-31T12:00:00Z").await;
        assert_eq!(kind, PullKind::Delta { since: "2026-08-30T12:00:00Z".parse().unwrap() });
    }

    #[tokio::test]
    async fn a_delta_request_is_conformant_and_the_watermark_is_held_back() {
        let copy = copy("2026-08-31T11:00:00Z", "2026-08-30T00:00:00Z").await;
        let pull = planner().begin_at(&copy, "2026-08-31T12:00:00Z".parse().unwrap()).await.unwrap();
        pull.request().validate().unwrap();
        assert!(pull.request().is_delta());
        assert_eq!(pull.next_state().watermark.as_str(), "2026-08-31T11:55:00Z");
        assert_eq!(pull.next_state().baseline.as_str(), "2026-08-30T00:00:00Z", "a delta is no baseline");
    }
}
