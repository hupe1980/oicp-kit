//! Keeping two copies of the EVSE world in step, from both sides.
//!
//! # The EMP's side
//!
//! An EMP keeps a copy of every charging point it can route a driver to. Pulling all of them is
//! hundreds of megabytes, so OICP offers deltas: `LastCall` asks for what changed since an instant.
//! [`Planner`] decides between the two, [`EvsePull`] applies the pages to an [`EvseRepository`],
//! and [`EmpClient::sync_evse_data`](crate::client::EmpClient::sync_evse_data) runs both.
//!
//! What it guarantees:
//!
//! - **An interrupted pull loses nothing.** Nothing is removed and the watermark does not move
//!   until every page was applied.
//! - **A full pull removes only what it proved gone**: its pages agreed on the total and accounted
//!   for all of it.
//! - **Any sequence of deltas ends where a full pull would.** `tests/properties.rs` checks it.
//! - **Clocks may disagree.** The watermark is held back by
//!   [`clock_skew_guard`](Planner::clock_skew_guard).
//!
//! # The CPO's side
//!
//! [`PushPlanner`] computes the `insert`, `update` and `delete` pushes that bring Hubject's copy of
//! a fleet up to date, so that `fullLoad`, which withdraws everything it does not contain, is never
//! needed for routine work.

mod file;
mod planner;
mod pull;
mod push;
mod repository;

pub use file::{FileEvseRepository, FileRepositoryError};
pub use planner::{FullPullReason, Planner, PullKind};
pub use pull::{EvsePull, PullError, SkippedRecord, SyncReport};
pub use push::{PushPlan, PushPlanner};
pub use repository::{Applied, Change, EvseRepository, InMemoryEvseRepository, SyncState};
