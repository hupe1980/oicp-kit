# Security policy

`oicp-kit` holds the client certificate that is a partner's whole identity at Hubject, reads data
from dozens of other operators, and decides whether a remote start is sent twice.

## Reporting a vulnerability

Please report privately: **Security → Report a vulnerability** at
<https://github.com/hupe1980/oicp-kit/security/advisories/new>. Do not open a public issue.

Include the version, the features, and the smallest input or sequence that shows the problem. You
will get an acknowledgement within a week. A confirmed issue is fixed in a new release, with a GitHub
security advisory and an entry in `CHANGELOG.md`.

## Supported versions

The latest released minor version.

## Threat model

| Asset | Threat | What the crate does |
|---|---|---|
| Client key | disclosure through logs or errors | `Debug` never prints it, and errors never contain it |
| Connection to Hubject | an impostor in the middle | TLS verification cannot be switched off; with `trusted_ca_pem`, only that authority is accepted |
| Request bodies (contract ids, RFID UIDs, CDRs) | sent elsewhere by a redirect | redirects are not followed |
| Charging sessions | a repeated remote start opens a second one | not repeated once the request may have arrived |
| The EMP's copy of EVSE data | lost or truncated by a failed or hostile answer | nothing is removed before a full pull has proved it gone |
| Availability | an oversized or malformed message | answers are bounded; decoding does not panic, and is fuzzed |
| Dependencies | a known vulnerability | `cargo deny` in CI and before each release |

## Yours to do

- Terminate TLS in front of the `axum` routers and verify Hubject's client certificate there. The
  routers do neither.
- Check that the identifier in the path of a callback belongs to the peer you authenticated.
- Treat preserved unknown fields as untrusted input.
- Verify signed metering values with transparency software.

The crate has had no external security audit.
