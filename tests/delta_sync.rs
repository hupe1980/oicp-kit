//! Pulls of EVSE data that go wrong in every way they can, and what is left of the copy.

use core::time::Duration;

use oicp_kit::client::{EmpClient, SyncError};
use oicp_kit::cpo::PushEvseDataRequest;
use oicp_kit::emp::{Page, PullEvseDataRecord};
use oicp_kit::sync::{
    Applied, Change, EvsePull, EvseRepository as _, FullPullReason, InMemoryEvseRepository, Planner,
    PullError, PullKind, PushPlanner, SyncReport,
};
use oicp_kit::testkit::{MockHubject, MockHubjectServer, samples};
use oicp_kit::transport::PageQuery;
use oicp_kit::types::{Code, DateTime, GeoCoordinatesFormat, Validate as _};
use serde_json::value::RawValue;

const SIZE: u32 = 2;

fn planner() -> Planner {
    Planner::new("DE-DCB".parse().unwrap(), GeoCoordinatesFormat::Google)
}

fn broker(fleet: impl IntoIterator<Item = u32>) -> MockHubject {
    let hubject = MockHubject::new();
    for n in fleet {
        push(&hubject, n);
    }
    hubject
}

fn push(hubject: &MockHubject, n: u32) {
    hubject.push_evse_data(&samples::evse_data_record(&format!("DE*ABC*E{n}")).into()).unwrap();
}

fn withdraw(hubject: &MockHubject, n: u32) {
    let mut request: PushEvseDataRequest = samples::evse_data_record(&format!("DE*ABC*E{n}")).into();
    request.action_type = oicp_kit::types::ActionType::Delete;
    hubject.push_evse_data(&request).unwrap();
}

fn page(hubject: &MockHubject, pull: &EvsePull) -> Page<PullEvseDataRecord> {
    hubject.pull_evse_data(pull.request(), PageQuery::at(pull.next_page().unwrap(), SIZE))
}

fn raw(page: Page<PullEvseDataRecord>) -> Page<Box<RawValue>> {
    page.filter_map(|record| serde_json::value::to_raw_value(&record).ok())
}

async fn run(hubject: &MockHubject, mut pull: EvsePull, copy: &mut InMemoryEvseRepository) -> SyncReport {
    while pull.next_page().is_some() {
        pull.apply_records(copy, page(hubject, &pull)).await.unwrap();
    }
    pull.finish(copy).await.unwrap()
}

async fn sync(hubject: &MockHubject, copy: &mut InMemoryEvseRepository) -> SyncReport {
    let pull = planner().begin(copy).await.unwrap();
    run(hubject, pull, copy).await
}

fn ids(copy: &InMemoryEvseRepository) -> Vec<&str> {
    copy.iter().map(|record| record.evse_id.as_str()).collect()
}

#[tokio::test]
async fn a_first_pull_is_full_and_a_second_brings_only_changes() {
    let hubject = broker(0..5);
    let mut copy = InMemoryEvseRepository::new();
    let first = sync(&hubject, &mut copy).await;
    assert_eq!(first.kind, PullKind::Full(FullPullReason::NoBaseline));
    assert_eq!(first.applied, Applied { inserted: 5, updated: 0, deleted: 0 });

    push(&hubject, 9);
    withdraw(&hubject, 0);
    let second = sync(&hubject, &mut copy).await;
    assert!(matches!(second.kind, PullKind::Delta { .. }));
    assert_eq!((second.applied.inserted, second.applied.deleted), (1, 1));
    assert_eq!(ids(&copy), ["DE*ABC*E1", "DE*ABC*E2", "DE*ABC*E3", "DE*ABC*E4", "DE*ABC*E9"]);
    assert!(copy.iter().all(|record| record.delta_type.is_none()), "deltaType is not stored");
}

#[tokio::test]
async fn a_full_load_reaches_the_emp_as_withdrawals() {
    let hubject = broker(0..3);
    let mut copy = InMemoryEvseRepository::new();
    let _ = sync(&hubject, &mut copy).await;

    let only = vec![samples::evse_data_record("DE*ABC*E1")];
    let name = oicp_kit::types::Text::new("ABC").unwrap();
    hubject.push_evse_data(&PushPlanner::full_load("DE*ABC".parse().unwrap(), name, only)).unwrap();
    let _ = sync(&hubject, &mut copy).await;
    assert_eq!(ids(&copy), ["DE*ABC*E1"]);
}

/// The defect this design replaces: a full pull that emptied the copy first and then failed left a
/// fragment, and the next delta built on it.
#[tokio::test]
async fn a_full_pull_broken_at_any_page_loses_nothing_and_the_next_pull_converges() {
    let hubject = broker(0..5);
    let mut synced = InMemoryEvseRepository::new();
    let _ = sync(&hubject, &mut synced).await;
    let state = synced.state().await.unwrap();

    for broken_after in 0..=3 {
        let mut copy = synced.clone();
        let mut pull = planner().begin_baseline();
        for _ in 0..broken_after {
            pull.apply_records(&mut copy, page(&hubject, &pull)).await.unwrap();
        }
        if pull.next_page().is_some() {
            let refused = pull.finish(&mut copy).await.unwrap_err();
            assert!(matches!(refused, PullError::Unfinished { next } if next == broken_after));
        }
        assert_eq!(copy.len(), 5, "broken after {broken_after} pages");
        assert_eq!(copy.state().await.unwrap(), state, "the state did not move");

        let _ = sync(&hubject, &mut copy).await;
        assert_eq!(ids(&copy), ids(&synced));
    }
}

#[tokio::test]
async fn a_completed_full_pull_removes_what_is_gone() {
    let hubject = broker(0..4);
    let mut copy = InMemoryEvseRepository::new();
    copy.apply(vec![Change::Upsert(Box::new(samples::pull_evse_data_record("DE*ABC*E99")))]).await.unwrap();
    let report = sync(&hubject, &mut copy).await;
    assert_eq!((report.removed, report.retained), (1, 0));
    assert_eq!(copy.len(), 4);
}

/// Withdrawing a record from an earlier page shifts the rest, so a live one is never delivered.
#[tokio::test]
async fn data_that_moves_under_a_full_pull_removes_nothing() {
    let hubject = broker(0..6);
    let mut copy = InMemoryEvseRepository::new();
    let _ = sync(&hubject, &mut copy).await;

    let mut pull = planner().begin_baseline();
    pull.apply_records(&mut copy, page(&hubject, &pull)).await.unwrap();
    withdraw(&hubject, 0);
    let report = run(&hubject, pull, &mut copy).await;
    assert_eq!((report.removed, report.retained), (0, 1));
    assert!(copy.get(&"DE*ABC*E2".parse().unwrap()).is_some(), "the record that was stepped over");

    let _ = sync(&hubject, &mut copy).await;
    assert_eq!(copy.len(), 5, "the withdrawal itself arrives with the next delta");
}

#[tokio::test]
async fn an_undecodable_record_keeps_its_previous_version() {
    let hubject = broker(0..2);
    let mut copy = InMemoryEvseRepository::new();
    let _ = sync(&hubject, &mut copy).await;

    let corrupted = |json: &str| {
        let mut page = raw(hubject.pull_evse_data(planner().begin_baseline().request(), PageQuery::new()));
        page.content[1] = RawValue::from_string(json.to_owned()).unwrap();
        page
    };
    for (json, named) in [(r#"{"EvseID":"DE*ABC*E1"}"#, true), (r#"{"EvseID":7}"#, false)] {
        copy.apply(vec![Change::Upsert(Box::new(samples::pull_evse_data_record("DE*ABC*E99")))])
            .await
            .unwrap();
        let mut pull = planner().begin_baseline();
        pull.apply(&mut copy, corrupted(json)).await.unwrap();
        let report = pull.finish(&mut copy).await.unwrap();

        assert_eq!(report.skipped.len(), 1);
        assert_eq!(report.skipped[0].evse_id.is_some(), named);
        assert!(copy.get(&"DE*ABC*E1".parse().unwrap()).is_some(), "the previous version stays");
        // Without its id, the bad record could be any of those that were not delivered.
        assert_eq!((report.removed, report.retained), if named { (1, 0) } else { (0, 2) });
    }
}

#[tokio::test]
async fn a_failure_in_the_shape_of_a_page_is_not_an_empty_world() {
    let hubject = broker(0..2);
    let mut copy = InMemoryEvseRepository::new();
    let _ = sync(&hubject, &mut copy).await;

    let mut failed = page(&broker([]), &planner().begin_baseline());
    failed.status_code = Some(Code::HubjectSystemError.into());
    let mut pull = planner().begin_baseline();
    let error = pull.apply_records(&mut copy, failed).await.unwrap_err();
    assert!(matches!(error, PullError::PageFailed { page: 0, .. }), "{error}");

    // Even a successful answer without a single record proves nothing gone.
    let mut pull = planner().begin_baseline();
    pull.apply_records(&mut copy, page(&broker([]), &pull)).await.unwrap();
    assert_eq!(pull.finish(&mut copy).await.unwrap().retained, 2);
    assert_eq!(copy.len(), 2);
}

#[tokio::test]
async fn an_empty_page_in_the_middle_does_not_end_the_pull() {
    let hubject = broker(0..4);
    let mut pull = planner().begin_baseline();
    let mut hollow = page(&hubject, &pull);
    hollow.content.clear();
    let error = pull.apply_records(&mut InMemoryEvseRepository::new(), hollow).await.unwrap_err();
    assert!(matches!(error, PullError::EmptyPage { page: 0, total: 2 }), "{error}");
}

#[tokio::test]
async fn an_old_baseline_is_renewed_and_a_delta_does_not_renew_it() {
    let hubject = broker(0..2);
    let mut copy = InMemoryEvseRepository::new();
    let _ = sync(&hubject, &mut copy).await;
    let baseline = copy.state().await.unwrap().unwrap().baseline;
    let _ = sync(&hubject, &mut copy).await;
    assert_eq!(copy.state().await.unwrap().unwrap().baseline, baseline);

    let later = DateTime::from_offset(baseline.as_offset().unwrap() + Duration::from_secs(3600));
    let hourly = Planner { baseline_interval: Duration::from_secs(1800), ..planner() };
    let pull = hourly.begin_at(&copy, later).await.unwrap();
    assert_eq!(*pull.kind(), PullKind::Full(FullPullReason::BaselineDue));
}

#[tokio::test]
async fn one_call_synchronises_over_http() {
    let server = MockHubjectServer::start(broker(0..3)).await.unwrap();
    let client = EmpClient::builder()
        .environment(server.environment())
        .provider_id("DE-DCB".parse().unwrap())
        .build()
        .unwrap();
    let mut copy = InMemoryEvseRepository::new();
    let first = client.sync_evse_data(&planner(), &mut copy).await.unwrap();
    assert_eq!(first.applied.inserted, 3);

    withdraw(server.hubject(), 1);
    let second = client.sync_evse_data(&planner(), &mut copy).await.unwrap();
    assert!(matches!(second.kind, PullKind::Delta { .. }));
    assert_eq!(ids(&copy), ["DE*ABC*E0", "DE*ABC*E2"]);

    server.stop().await;
    let before = copy.clone();
    let error = client.sync_evse_data(&planner(), &mut copy).await.unwrap_err();
    assert!(matches!(error, SyncError::Fetch { page: 0, .. }), "{error}");
    assert_eq!(copy, before);
}

#[test]
fn a_delta_with_any_filter_is_refused_before_it_is_sent() {
    let since: DateTime = "2026-12-30T00:00:00Z".parse().unwrap();
    let mut request = oicp_kit::emp::PullEvseDataRequest::delta(
        "DE-DCB".parse().unwrap(),
        GeoCoordinatesFormat::Google,
        since,
    );
    request.validate().unwrap();
    request.is_hubject_compatible = Some(true);
    assert_eq!(request.conflicting_filters(), ["IsHubjectCompatible"]);
    assert!(request.validate().is_err());
}
