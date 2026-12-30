# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project adheres to
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.3.0]

The client connects to Hubject, and a local copy of EVSE data survives every failed pull.

### Upgrade from 0.2

**Upgrade if you use `client`: 0.2.0 trusts no certificate authority, so no HTTPS call succeeds.**

| 0.2 | 0.3 |
|---|---|
| `Planner::new(PlannerConfig::new(id, geo))` | `Planner::new(id, geo)`; the intervals are public fields |
| `plan` / `begin`, crawl, `sync::apply`, `commit`, `save` | `EmpClient::sync_evse_data`, or `Planner::begin` → `EvsePull::apply` → `finish` |
| `ApplyOutcome` | `SyncReport` |
| `EvseRepository` (sync, one record at a time) | async, one batch per page: `state`, `set_state`, `is_empty`, `evse_ids`, `apply` |
| `RepositoryError` | your own error type; `FileRepositoryError` for the file |
| `Page::next_page`, `Page::is_error`, `Page::map` | `Page::after`, `Page::failure`, `Page::try_map` / `filter_map` |
| `RetryPolicy::should_retry` | `RetryPolicy::delay` |
| `OicpError::Http { status, url, body }` | has `retry_after`; match with `..` |
| `oicp pull --rebaseline --page-size` | `--full`; pages always have the maximum size |

A snapshot written by 0.2 is refused; delete it and pull again.

### Added

- `trusted_ca_pem` on both client builders and `oicp pull --ca`: Hubject's servers use Hubject's own
  certificate authority. When set, nothing else is trusted.
- `EmpClient::sync_evse_data` plans, crawls, applies and commits a pull in one call.
- `Planner::baseline_interval`: everything is pulled again every seven days.
- `SyncReport` names records that did not decode, records kept for lack of proof, and pages that
  contradict themselves.
- `OicpError::Connect`: no connection was made, so nothing was sent.
- `ClientConfig::max_response_bytes`, 64 MiB by default.
- `oicp pull --environment`.
- `SECURITY.md`, and a CycloneDX SBOM with each release.

### Changed (breaking)

- A full pull no longer empties the copy first. It removes records only when it has finished and
  accounted for every record.
- `Retry-After` is honoured up to a minute. A call that never reached the server is retried for every
  operation; a refused certificate is not retried.
- Redirects are not followed.
- `MockHubject` reports charging points dropped by a `fullLoad` as deleted, and answers a delta with
  filters with `400`.
- `CdrCheck::with_known_products([])` means that no product is published, rather than no check.

### Fixed

- The client can verify a server certificate. 0.2.0 failed every HTTPS call with `UnknownIssuer`.
- A full pull that failed halfway left a fragment that later deltas built on.
- An error answer in the shape of a page was read as an empty result.
- `LastCall` is refused locally with every filter that Hubject refuses it with, not only three.
- The server routers answer malformed bodies, and bodies without a content type, with an OICP message
  instead of a plain-text `4xx`.
- `FileEvseRepository` reports a file it cannot read instead of starting empty, and its snapshot
  reaches the disk before it replaces the previous one.

### Security

- `Cargo.lock` is updated past RUSTSEC-2026-0649, -0650 and -0659 (`serde_json`).
- The server routers no longer log the content of a request that does not decode.

## [0.2.0]

Identifiers now agree with ocpi-kit and emob at the roaming layer, and say why they refuse.

### Changed (breaking)

- `EvseId` (ISO and DIN) and `ChargingPoolId` refuse an instance part with no letter or digit
  (`DEAB7E***`, `+49*810****`, `IT*123*P**`). These matched OICP's regular expression but name no
  outlet; ocpi-kit and emob refuse them too. `Validate` reports them on decoded records.
- `IdError`'s message now reads `… is not a valid EvseID at position 1: unexpected separator`. For
  types with two grammars, the reason comes from the grammar the input was closer to.

### Added

- `IdError::position()`, `reason()` and `is_empty_instance()`. `reason()` never contains the
  rejected text, so a refusal can be logged without a contract id.
- `EvcoId::check_character()` and `verify_check_character()` with `CheckCharacterMismatch`:
  ISO 15118-1 / eMI3 and DIN SPEC 91286 check characters, as a query — never a parse rule.
- `oicp id` shows the check-character verdict, and for an unknown value the closest refusal with a
  caret under the offending character.
- `cargo run -p xtask -- fetch-specs` clones Hubject's documents at their pinned commits.

### Fixed

- Refusal messages escape control characters from the rejected text.

### Security

- `Cargo.lock` updated past RUSTSEC-2026-0285, -0346 and -0348 (`rustls`) and the other advisories
  `cargo deny` reports against 0.1.0's lockfile.

## [0.1.0]

First release: OICP 2.3 for both roles (CPO and EMP) and both directions.

### Added

- **Wire model** (`cpo`, `emp`): every OICP 2.3 operation, including the four Hubject sends into a
  CPO. Decoding is permissive; `Validate` reports each violation with an RFC 6901 pointer in OICP's
  field names, including cross-field rules (the CDR energy identity, opening times, `LastCall`
  versus filters, minimum versus maximum fee, coordinate notation grammars). Builders are strict.
- **Identifiers**: `EvseId`, `EvcoId`, `OperatorId`, `ProviderId`, `ChargingPoolId`, `SessionId`,
  `Uid` parse the ISO 15118 and DIN SPEC 91286 grammars, compare ignoring case, optional separators
  and the DIN `+`, and serialise byte for byte.
- **Exact numbers**: every `number` is a decimal (`types::Number`); no float in `src/`.
- **Forward compatibility**: unknown fields (`Extensions`) and enum values round-trip verbatim.
- **`transport`**: endpoint table per role, page envelope, `OicpError` separating transport, HTTP,
  `Result: false` and decode failures.
- **`client`**: mutual TLS, streaming crawls that skip a bad record rather than the page, and a
  retry policy that never repeats a remote start.
- **`server`**: `axum` routers over `CpoService` / `EmpService`.
- **`sync`**: `LastCall` delta engine with watermark, expiry and clock-skew guard; `PushPlanner`
  for minimal pushes.
- **`eichrecht`**: `CdrCheck` — calibration-law, signed-value, plausibility and tariff rules before
  submission.
- **`testkit`**: `MockHubject` (one CDR per session, stop with the starting medium), validated
  samples, `scenarios::run_all()`.
- **`schema`**: `JsonSchema` for every wire type.
- **`oicp` CLI**: `validate`, `id`, `cdr`, `open`, `endpoints`, `scenarios`, `errata`, `defects`, `schema`, `serve-mock`, `pull`.
- **Registries**: `types::ERRATA` (six conflicts between Hubject's documents; both spellings read,
  the leading one written) and `types::SPEC_DEFECTS` (four limits narrower than real hardware).

### Verification

- `xtask`: `no-floats`, `endpoints` (against Hubject's OpenAPI), `errata`, `spec-sync` (weekly
  against Hubject's remotes), `features`, `seed-fuzz`.
- The specification's own examples as fixtures; property tests (any delta sequence converges on a
  full pull); end-to-end runs through `MockHubject` over a socket; snapshots; fuzz targets;
  `cargo deny`; MSRV 1.88; README examples as doctests.

[Unreleased]: https://github.com/hupe1980/oicp-kit/compare/v0.3.0...HEAD
[0.3.0]: https://github.com/hupe1980/oicp-kit/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/hupe1980/oicp-kit/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/hupe1980/oicp-kit/releases/tag/v0.1.0
