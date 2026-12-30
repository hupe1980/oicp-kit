# oicp-kit

[![CI](https://github.com/hupe1980/oicp-kit/actions/workflows/ci.yml/badge.svg)](https://github.com/hupe1980/oicp-kit/actions/workflows/ci.yml)
[![crates.io](https://img.shields.io/crates/v/oicp-kit.svg)](https://crates.io/crates/oicp-kit)
[![docs.rs](https://docs.rs/oicp-kit/badge.svg)](https://docs.rs/oicp-kit)
[![license](https://img.shields.io/crates/l/oicp-kit.svg)](#license)

**OICP 2.3 for Rust.** `oicp-kit` connects a Charge Point Operator (CPO) or an e-Mobility Provider
(EMP) to the **Hubject** roaming network over the Open InterCharge Protocol: the typed wire model
for both roles, an mTLS client, an `axum` server for Hubject's callbacks, an EVSE delta-sync
engine, CDR pre-flight, and **MockHubject** — the broker in a process, so you can integrate before
you onboard.

```console
cargo add oicp-kit
```

[Documentation](https://hupe1980.github.io/oicp-kit) · [API reference](https://docs.rs/oicp-kit) ·
[Changelog](CHANGELOG.md)

## Why oicp-kit

- **Money and energy are exact.** Every OICP number is a decimal, never `f64`: `ConsumedEnergy`
  equals `MeterValueEnd − MeterValueStart` to the last digit. CI fails on a float in `src/`.
- **Identifiers survive the wire.** Hubject matches the id in your URL against your TLS
  certificate *as text*; ids compare semantically but are written back byte for byte.
- **One bad record costs one record.** Decoding is permissive, `validate()` reports every
  violation with an RFC 6901 pointer, builders are strict.
- **Nothing a peer sent is dropped.** Unknown fields and enum values round-trip verbatim.
- **Both directions.** One client and one server trait per role; implement the trait and your
  Hubject-facing surface is complete.

## Identifiers

ISO 15118 and DIN SPEC 91286 spellings, parsed into parts, compared the way the roaming network
compares them, and refused with the rule and position that broke:

```rust
use oicp_kit::types::{EvcoId, EvseId};

let a: EvseId = "DE*AB7*E840*6487".parse()?;
let b: EvseId = "DEAB7E8406487".parse()?;
assert_eq!(a, b);                              // the same charging spot…
assert_eq!(a.to_string(), "DE*AB7*E840*6487"); // …written back exactly as it arrived
assert_eq!(a.operator_id(), b.operator_id());  // Hubject's routing rule

let refused = EvseId::new("N*LTNM*E1").unwrap_err();
assert_eq!((refused.position(), refused.reason()), (1, "unexpected separator"));
assert!(EvseId::new("DEAB7E***").unwrap_err().is_empty_instance()); // names no outlet

let contract: EvcoId = "DE-8AA-CA2B3C4D5-X".parse()?;  // valid OICP…
assert!(contract.verify_check_character().is_err());  // …but a typo: expected 'L'
# Ok::<(), oicp_kit::types::IdError>(())
```

Verdicts match [ocpi-kit](https://github.com/hupe1980/ocpi-kit) and [emob](https://github.com/hupe1980/emob) wherever the grammars
coincide, so an id is accepted or refused the same way on every wire.

## Validation

A `PullEvseData` page carries thousands of records from dozens of operators. A malformed field
arrives, and `validate()` reports it:

```rust
# use oicp_kit::testkit::samples;
# let mut value = serde_json::to_value(samples::pull_evse_data_record("DE*ABC*E1")).unwrap();
# value["HotlinePhoneNumber"] = serde_json::json!("call us");
# let json = serde_json::to_string(&value).unwrap();
use oicp_kit::emp::PullEvseDataRecord;
use oicp_kit::types::Validate;

let record: PullEvseDataRecord = serde_json::from_str(&json)?;   // permissive
for violation in record.validate().unwrap_err().iter() {
    println!("{} [{}]: {}", violation.pointer, violation.code, violation.message);
    // /HotlinePhoneNumber [pattern_mismatch]: "call us" is not a '+' followed by 5 to 15 digits
}
# Ok::<(), Box<dyn std::error::Error>>(())
```

Builders return `Result<T, Violations>`, so what this crate emits is conformant by construction.
A crawl decodes each record on its own and keeps going past a bad one:

```rust
# use oicp_kit::client::CrawlError;
# use oicp_kit::emp::PullEvseDataRecord;
# fn store(_: PullEvseDataRecord) {}
# fn handle(item: Result<PullEvseDataRecord, CrawlError>) {
match item {                                  // for each item the crawl yields
    Ok(record) => store(record),
    Err(error) => eprintln!("{error}"),       // record 812 on page 39; the crawl goes on
}
# }
```

## Status

- **Proven:** the endpoints and errata are checked against Hubject's published documents on every
  push. Delta sync, retries, mutual TLS and the callbacks are tested against `MockHubject` and local
  servers, including pulls that break at every page.
- **Not proven:** the crate has not run against Hubject's QA or production system, which needs a
  contract, and has had no external security audit. Only Hubject certifies a partner.
- **Not covered:** verifying the signatures of signed metering values, and terminating TLS for the
  callbacks.
- **Stability:** 0.x; a minor version may break the API. The minimum supported Rust is 1.88.

[How each claim is checked](https://hupe1980.github.io/oicp-kit/docs/reference/verification/).

## Features

| Module | Feature | What it gives you |
|---|---|---|
| `types` | *(always)* | identifiers (ISO + DIN), `Number`, `Extensions`, validation, errata registry |
| `cpo` | `cpo` | CPO wire model: pushes, authorization, CDRs, notifications, pricing |
| `emp` | `emp` | EMP wire model: pulls, pagination, CDR retrieval, authentication data |
| `transport` | `transport` | endpoint table (service × version → path), page envelope, errors |
| `client` | `client` | async `reqwest` client with mutual TLS, EVSE data sync, streaming crawls, safe retries |
| `server` | `server` | `axum` router per role, driven by one trait |
| `sync` | `sync` | `LastCall` delta engine and minimal-push planner |
| `eichrecht` | `eichrecht` | calibration-law (Eichrecht) data and CDR pre-flight |
| `testkit` | `testkit` | samples, `MockHubject`, onboarding scenarios |
| `schema` | `schema` | `JsonSchema` for every wire type |
| `oicp` CLI | `cli` | `validate`, `id`, `cdr`, `open`, `endpoints`, `scenarios`, `errata`, `defects`, `schema`, `serve-mock`, `pull` |

Default: `cpo`, `emp`, `transport`. `full` is everything except the CLI.

## MockHubject

Test the sequences Hubject enforces — before the contract, the certificates and the paid
integration test:

```rust
use oicp_kit::testkit::{MockHubject, MockEmp, samples};
use oicp_kit::types::Code;

let mut hubject = MockHubject::new();
hubject.register_emp(MockEmp::permissive("DE-DCB".parse()?));
hubject.push_evse_data(&samples::evse_data_record("DE*ABC*E1").into())?;

// A driver swipes a card; the broker routes it to the EMP that owns the contract.
let response = hubject.authorize_start(&samples::authorize_start_request("DE*ABC*E1"));
let session = response.session_id.clone().unwrap();

// A CDR for that session settles; one for a session the broker never opened is refused.
assert!(hubject.submit_cdr(&samples::charge_detail_record("DE*ABC*E1", session)).is_ok());
let invented = samples::charge_detail_record("DE*ABC*E1", samples::session_id());
assert_eq!(*hubject.submit_cdr(&invented).unwrap_err().code(), Code::SessionIsInvalid);
# Ok::<(), Box<dyn std::error::Error>>(())
```

It also enforces one CDR per session and stop-with-the-starting-medium.
`testkit::scenarios::run_all()` runs Hubject's onboarding sequences against it.

## Connecting to Hubject

Hubject's servers use Hubject's own certificate authority, so the client takes two files from your
onboarding: your certificate with its key, and Hubject's CA.

```rust,no_run
use oicp_kit::client::{ClientIdentity, EmpClient};
use oicp_kit::sync::{FileEvseRepository, Planner};
use oicp_kit::transport::HubjectEnv;
use oicp_kit::types::GeoCoordinatesFormat;

# async fn run() -> Result<(), Box<dyn std::error::Error>> {
let client = EmpClient::builder()
    .environment(HubjectEnv::Qa)
    .provider_id("DE-DCB".parse()?)
    .identity(ClientIdentity::from_pem_file("client.pem")?)
    .trusted_ca_pem(std::fs::read("hubject-ca.pem")?)
    .build()?;

// Everything the first time, `LastCall` deltas after that.
let planner = Planner::new(client.provider_id().clone(), GeoCoordinatesFormat::Google);
let mut copy = FileEvseRepository::open("evse.json")?;
let report = client.sync_evse_data(&planner, &mut copy).await?;
println!("{}: {} new, {} skipped", report.kind, report.applied.inserted, report.skipped.len());
# Ok(())
# }
```

A pull that fails loses nothing, and the next one repairs it. Implement `EvseRepository` to keep the
copy in your database.

For CPOs, `sync::PushPlanner` computes the minimal `insert`/`update`/`delete` set; a full load,
which replaces everything Hubject holds for the operator, is a separately named method.

## CDR pre-flight

Catch what Hubject would reject after the session is over, including rules the CDR alone cannot
show:

```rust
# use oicp_kit::testkit::samples;
# use oicp_kit::types::CalibrationLawDataAvailability;
# let mut evse = samples::evse_data_record("DE*ABC*E1");
# evse.calibration_law_data_availability = CalibrationLawDataAvailability::External;
# let cdr = samples::charge_detail_record("DE*ABC*E1", samples::session_id());
use oicp_kit::eichrecht::CdrCheck;

let findings = CdrCheck::new()
    .against_evse(&evse)                 // calibration-law and plausibility rules
    .with_known_products(["AC 1", "DC"]) // the tariff the EMP is billed under
    .run(&cdr);
for finding in &findings {
    println!("{finding}"); // [error] /SignedMeteringValues: … mandatory on every CDR from it
}
```

## Where the specification disagrees with itself

OICP 2.3 is four documents that do not always agree. `types::ERRATA` records each conflict and the
spelling this crate writes (it reads both); `types::SPEC_DEFECTS` records where the specification
is narrower than real hardware. CI re-checks every erratum against Hubject's documents.

```console
$ oicp errata
$ oicp defects
```

## Command line

```console
$ cargo install oicp-kit --features cli

$ oicp id 'DE*AB7*E840*6487'
EvseID     DE*AB7*E840*6487
  standard ISO
  country  DE
  operator DE*AB7
  key      DEAB7E8406487

$ oicp id 'N*LTNM*E1'
not an OICP identifier; closest is EvseID:
  N*LTNM*E1
   ^ unexpected separator

$ oicp validate cdr session.json
$ oicp cdr session.json --evse charging-point.json --products 'AC 1,DC'
$ oicp endpoints --role cpo --environment prod --id 'DE*ABC'
$ oicp serve-mock                    # MockHubject on a socket; prints the matching `pull`
$ oicp pull --provider DE-DCB --url http://127.0.0.1:8080/api/oicp --snapshot ./snapshot.json
```

## Which OICP version?

**OICP 2.3**, the current and final version: 2.1 was retired in 2023, 2.2 is superseded, and
Hubject is moving intercharge to OCPI. Hubject maintains 2.3 in place, which is what `Extensions`
and the open enums absorb. A "2.3 implementation" spans several service versions (`evsepush/v23`,
`charging/v21`, `cdrmgmt/v22`, …); `transport::Operation` maps them, and CI diffs the map against
Hubject's OpenAPI documents.

## Related crates

- [ocpp-kit](https://github.com/hupe1980/ocpp-kit) — OCPP, charging station ↔ CSMS.
- [ocpi-kit](https://github.com/hupe1980/ocpi-kit) — OCPI, peer-to-peer roaming.

## Contributing

```console
cargo test --all-features
cargo run -p xtask -- fetch-specs   # Hubject's documents at their pinned commits
cargo run -p xtask -- all           # no-floats, endpoints, errata, spec-sync
cargo run -p xtask -- features      # every feature builds on its own, warnings denied
```

Without `fetch-specs`, the checks that read Hubject's documents skip rather than fail.
`spec-sync --upstream` asks Hubject's remotes whether the documents moved since the pins; CI runs it
weekly. `seed-fuzz` writes the fuzz corpus, then `cargo +nightly fuzz run wire`.

Please report vulnerabilities privately, as described in the
[security policy](https://github.com/hupe1980/oicp-kit/blob/main/SECURITY.md).

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

OICP is a protocol of [Hubject GmbH](https://www.hubject.com/); this project is not affiliated with
Hubject. The specifications are CC BY-SA 4.0 and are not redistributed here.
