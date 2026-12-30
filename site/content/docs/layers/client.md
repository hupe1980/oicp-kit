+++
title = "OICP client with mutual TLS"
weight = 20
description = "Connect to Hubject from Rust: client certificate, Hubject's own CA, streaming pulls of EVSE data, and retries that never start a session twice."
+++

## Mutual TLS

OICP has no tokens. Hubject identifies you by your client certificate, and its servers present
certificates from **Hubject's own certificate authority**, which no operating system trusts. You
need both files from your onboarding:

```rust
let client = CpoClient::builder()
    .environment(HubjectEnv::Qa)
    .operator_id("DE*ABC".parse()?)
    .identity(ClientIdentity::from_pem_file("hubject-client.pem")?)   // certificate and key
    .trusted_ca_pem(std::fs::read("hubject-ca.pem")?)
    .build()?;

if let Some(warning) = client.identity_warning() {
    eprintln!("{warning}");
}
```

With `trusted_ca_pem`, only that authority is accepted. Without it, the platform's authorities are,
which suits a proxy with a public certificate. A server that is not trusted is
`OicpError::Connect`, with the reason and the setting that fixes it.

The builder compares your identifier with the names in the certificate, as Hubject does on every
request. A mismatch is a warning, because a hub operator legitimately acts for sub-partners that its
certificate does not name.

The default environment is `Qa`.

## Limits

| `ClientConfig` | Default | |
|---|---|---|
| `timeout` | 30 s | for one request |
| `max_response_bytes` | 64 MiB | a larger answer is refused, not buffered |
| `retry` | see below | |
| `validate_requests` | `true` | a non-conformant request is refused before it is sent |

Redirects are never followed: OICP has none, and following one would send the body elsewhere.

## Pulling EVSE data

To keep a local copy, call `sync_evse_data`; see [EVSE delta sync](@/docs/layers/sync.md). To
process a filtered pull record by record, crawl it. The crawl holds one page at a time:

```rust
use futures_util::StreamExt;

let request = PullEvseDataRequest::full(client.provider_id().clone(), GeoCoordinatesFormat::Google);
let mut stream = Box::pin(client.crawl_evse_data(request, PageQuery::new()));

while let Some(item) = stream.next().await {
    match item {
        Ok(record) => store(record).await?,
        Err(CrawlError::Record { page, index, message }) => {
            tracing::warn!(page, index, %message, "skipping one bad record");
        }
        Err(CrawlError::PageInconsistent { page, message }) => {
            tracing::warn!(page, %message, "the page contradicts itself");
        }
        Err(error @ CrawlError::Page { .. }) => return Err(error.into()),
    }
}
```

A bad record costs that record. A failed page ends the crawl, because going on would skip data
without a word.

A page says twice whether there is more, in `last` and in `totalPages`. When they disagree,
`totalPages` decides, an empty page always ends the crawl, and the disagreement is yielded as
`PageInconsistent`.

## Retries

```rust
let policy = RetryPolicy::default();
let lost = OicpError::transport("connection reset");

assert!(policy.delay(Operation::PushEvseData, &lost, 0).is_some());
assert!(policy.delay(Operation::AuthorizeRemoteStart, &lost, 0).is_none());
```

| What happened | Tried again |
|---|---|
| no connection was made (`OicpError::Connect`) | yes, for every operation: nothing was sent |
| the server's certificate is not trusted | no |
| the answer was lost, or a `5xx` | yes, except for the operations below |
| `429` or `503` with `Retry-After` | after that time, up to a minute; a longer wait is yours to schedule |
| `Result: false` with `001`, `002`, `009`, `021`, `310` or `320` | yes, except for the operations below |
| any other refusal | no, the answer would be the same |

When the answer to a remote start is lost, the session may already be running, and a retry could
start a second one. So `AuthorizeRemoteStart`, `AuthorizeRemoteStop`,
`AuthorizeRemoteReservationStart` and `AuthorizeRemoteReservationStop` are not repeated.

The wait doubles, is capped and is jittered.

## Pushing a fleet safely

```rust
let plan = PushPlanner::plan(&previous_snapshot, &current_fleet);
client.push_evse_data_plan(plan, "ABC Technologies").await?;
```

See [the CPO side of delta sync](@/docs/layers/sync.md). `push_evse_data_full_load` replaces everything Hubject
holds for the operator, and logs a warning when pointed at production.
