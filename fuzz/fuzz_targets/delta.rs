//! Any page of records leaves the copy consistent, however odd: a delete for a record that was never
//! inserted, an unknown `deltaType`, the same record twice.

#![no_main]

use futures_util::FutureExt as _;
use libfuzzer_sys::fuzz_target;
use oicp_kit::emp::PullEvseDataRecord;
use oicp_kit::sync::{InMemoryEvseRepository, Planner};
use oicp_kit::testkit::page_of;
use oicp_kit::types::GeoCoordinatesFormat;

fn apply(copy: &mut InMemoryEvseRepository, records: Vec<PullEvseDataRecord>) {
    let planner = Planner::new("DE-DCB".parse().unwrap(), GeoCoordinatesFormat::Google);
    let mut pull = planner.begin_baseline();
    pull.apply_records(copy, page_of(records)).now_or_never().expect("in memory").expect("in memory");
}

fuzz_target!(|data: &[u8]| {
    let Ok(records) = serde_json::from_slice::<Vec<PullEvseDataRecord>>(data) else { return };
    if records.len() > 500 {
        return;
    }

    let mut once = InMemoryEvseRepository::new();
    apply(&mut once, records.clone());
    assert!(once.len() <= records.len());
    assert!(once.iter().all(|record| record.delta_type.is_none()), "deltaType must not be stored");

    let mut twice = once.clone();
    apply(&mut twice, records);
    assert_eq!(once, twice, "applying a page twice changed the copy");
});
