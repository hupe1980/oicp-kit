+++
title = "EVSE delta sync with LastCall"
weight = 40
description = "Keep a complete local copy of Hubject's EVSE data with LastCall deltas: when to pull everything, how deletes arrive, and what survives a failed pull."
+++

An EMP needs a local copy of every charging point it can route a driver to. Pulling all of them
takes minutes, so OICP offers a delta: send `LastCall`, and Hubject returns the records that changed
since, each tagged `insert`, `update` or `delete`.

## One call

```rust
use oicp_kit::sync::{FileEvseRepository, Planner};
use oicp_kit::types::GeoCoordinatesFormat;

let planner = Planner::new(client.provider_id().clone(), GeoCoordinatesFormat::Google);
let mut repository = FileEvseRepository::open("evse.json")?;

let report = client.sync_evse_data(&planner, &mut repository).await?;
println!("{}: {} new, {} skipped", report.kind, report.applied.inserted, report.skipped.len());
```

Run it on a schedule. It decides between a full pull and a delta, fetches every page, applies it and
stores the new watermark. If it fails, the copy keeps every record it had, and the next call repeats
the pull.

## When everything is pulled

| `FullPullReason` | Why |
|---|---|
| `NoBaseline` | no pull has completed yet |
| `EmptyRepository` | there is nothing for a delta to build on |
| `WatermarkTooOld` | older than `max_delta_age` (24 hours); OICP documents no retention for changes |
| `WatermarkInFuture` | a clock went backwards, and a delta would return nothing |
| `BaselineDue` | the last full pull is older than `baseline_interval` (7 days) |
| `Requested` | `Planner::begin_baseline` was called |

The regular baseline heals what a delta cannot: a record that did not decode, or one that moved
between two pages while they were fetched. The intervals are public fields of `Planner`.

## The rules it keeps

**A delta has no filters.** Hubject refuses `LastCall` together with `SearchCenter`, `CountryCodes`,
`OperatorIds`, `AuthenticationModes`, `Accessibility`, `CalibrationLawDataAvailability`,
`RenewableEnergy`, `IsHubjectCompatible` or `IsOpen24Hours`.
`PullEvseDataRequest::validate` reports the combination before it is sent.

**A delete is a tombstone.** It carries an `EvseID` and little else. Stored as an update, it would
leave a half-empty record that looks like a charging point.

**The watermark moves last.** It is taken before the first page is requested and stored after the
last one is applied.

**The watermark is held back.** `LastCall` is read by Hubject's clock and written by yours.
`clock_skew_guard` (five minutes) lets changes arrive twice, which is harmless, rather than never.

**A full pull removes only what it proved gone.** Nothing is deleted until every page has arrived.
If the totals changed on the way, a record could not be identified, or the answer was empty, the
records it did not contain are kept and counted in `SyncReport::retained`.

## What the report says

| Field | Meaning |
|---|---|
| `kind` | full pull with its reason, or delta with its `LastCall` |
| `applied` | records inserted, updated and deleted, page by page |
| `removed`, `retained` | records a full pull no longer contained: deleted, or kept for lack of proof |
| `skipped` | records that did not decode, with their `EvseID` when it could be read; the previous version stays |
| `inconsistencies` | pages whose paging fields contradict each other |

## Your own storage

`EvseRepository` is an async trait with five methods, so it fits a database directly:

| Method | Does |
|---|---|
| `state` / `set_state` | loads and stores the watermark and the time of the last full pull |
| `is_empty` | whether there is any record |
| `evse_ids` | the ids held, compared after a full pull |
| `apply` | applies one page of upserts and deletes, in order |

No transaction has to span a pull, because applying a page twice leaves the same copy.
`InMemoryEvseRepository` suits tests; `FileEvseRepository` writes a JSON snapshot that is replaced
only by a complete one.

## Driving the pages yourself

`EvsePull` is the same engine without the HTTP client, for progress output or your own transport:

```rust
let mut pull = planner.begin(&repository).await?;
while let Some(number) = pull.next_page() {
    let query = PageQuery::at(number, PageQuery::MAX_SIZE);
    let page = client.pull_evse_data_page_raw(pull.request(), query).await?;
    pull.apply(&mut repository, page).await?;
}
let report = pull.finish(&mut repository).await?;
```

`finish` refuses while a page is missing.

## The CPO side: minimal pushes

A CPO keeps Hubject's copy of *its* fleet in step with `ActionType`, where `fullLoad` **replaces
everything**: a filter that is wrong for one night takes the charging points it missed off the
roaming network. `PushPlanner` computes the difference instead:

```rust
let plan = PushPlanner::plan(&previous_snapshot, &current_fleet);
assert_eq!(plan.inserts.len(), 1);
assert_eq!(plan.deletes.len(), 1);
assert_eq!(plan.unchanged, 200);      // not sent at all

client.push_evse_data_plan(plan, "ABC Technologies").await?;
```

Inserts and updates go first and deletions last, so a charging point that moves between stations
exists throughout. `deltaType` and `lastUpdate` are ignored in the comparison, because Hubject
writes them. `PushPlanner::full_load` is there for a deliberate replacement.
