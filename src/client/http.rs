//! The HTTP plumbing: one POST, with retries, and the error mapping that makes 200 mean success.

use core::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;

use super::identity::{ClientIdentity, IdentityWarning};
use super::retry::RetryPolicy;
use crate::transport::{HubjectEnv, OicpError, Operation, PathId, Result};
use crate::types::Validate;

/// How a client talks to Hubject.
#[derive(Clone, Debug)]
pub struct ClientConfig {
    /// Which brokering system.
    pub environment: HubjectEnv,
    /// How long to wait for one request.
    pub timeout: Duration,
    /// When to try again.
    pub retry: RetryPolicy,
    /// Check every outgoing request against the spec before sending it.
    ///
    /// On by default. A non-conformant request is refused locally — with a JSON Pointer to the
    /// offending field — rather than by Hubject with `022 Data error` and no detail.
    pub validate_requests: bool,
    /// The certificate authorities to accept a server from, as PEM. `None` uses the platform's.
    ///
    /// Hubject's servers present certificates from **Hubject's own CA**, which no platform ships:
    /// put the CA certificate you were given at onboarding here. When set, nothing else is trusted.
    pub trusted_ca_pem: Option<Vec<u8>>,
    /// The largest answer to accept, in bytes. The default is 64 MiB; a full page of 2000 charging
    /// points is a few.
    pub max_response_bytes: usize,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            environment: HubjectEnv::Qa,
            timeout: Duration::from_secs(30),
            retry: RetryPolicy::default(),
            validate_requests: true,
            trusted_ca_pem: None,
            max_response_bytes: 64 * 1024 * 1024,
        }
    }
}

/// The shared HTTP machinery behind [`CpoClient`](super::CpoClient) and
/// [`EmpClient`](super::EmpClient).
///
/// Public so a partner can add an operation this crate has not modelled, or drive one against a
/// [`MockHubject`](crate::testkit::MockHubject) over HTTP.
#[derive(Clone)]
pub struct Transport {
    http: reqwest::Client,
    config: ClientConfig,
}

impl core::fmt::Debug for Transport {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Transport").field("config", &self.config).finish_non_exhaustive()
    }
}

impl Transport {
    /// Builds a transport with mutual TLS.
    ///
    /// # Errors
    ///
    /// Returns [`OicpError::Transport`] when the identity cannot be turned into a TLS client
    /// certificate, or the HTTP client cannot be built.
    pub fn new(config: ClientConfig, identity: Option<&ClientIdentity>) -> Result<Self> {
        let mut builder = reqwest::Client::builder()
            .timeout(config.timeout)
            // OICP never redirects, and following one would send the body somewhere else.
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("oicp-kit/", env!("CARGO_PKG_VERSION")));

        if let Some(pem) = &config.trusted_ca_pem {
            let authorities = reqwest::Certificate::from_pem_bundle(pem)
                .map_err(|e| OicpError::transport_from("the trusted CA PEM could not be parsed", e))?;
            if authorities.is_empty() {
                return Err(OicpError::transport("the trusted CA PEM holds no certificate"));
            }
            builder = builder.tls_certs_only(authorities);
        }
        if let Some(identity) = identity {
            let pem = reqwest::Identity::from_pem(identity.pem()).map_err(|e| {
                OicpError::transport_from(
                    "the client certificate and key could not be used for TLS; OICP requires both \
                     in one PEM",
                    e,
                )
            })?;
            builder = builder.identity(pem);
        }

        let http = builder
            .build()
            .map_err(|e| OicpError::transport_from("the HTTP client could not be built", e))?;
        Ok(Self { http, config })
    }

    /// The configuration.
    #[must_use]
    pub const fn config(&self) -> &ClientConfig {
        &self.config
    }

    /// Whether this transport points at the production brokering system.
    #[must_use]
    pub const fn is_production(&self) -> bool {
        self.config.environment.is_production()
    }

    /// POSTs `body` to `operation` and decodes the answer as `T`.
    ///
    /// # Errors
    ///
    /// See [`OicpError`]. In particular, a `200` carrying `Result: false` is
    /// [`OicpError::Rejected`], not a success.
    pub async fn post<B, T>(&self, operation: Operation, id: &PathId, body: &B) -> Result<T>
    where
        B: Serialize + Validate,
        T: DeserializeOwned,
    {
        if self.config.validate_requests {
            body.validate()?;
        }
        let url = operation.url(self.config.environment.base_url(), id)?;
        self.post_raw(operation, &url, body).await
    }

    /// POSTs `body` to `operation` at `url` — for a paginated call, whose URL carries a query.
    ///
    /// # Errors
    ///
    /// See [`OicpError`].
    pub async fn post_raw<B, T>(&self, operation: Operation, url: &str, body: &B) -> Result<T>
    where
        B: Serialize,
        T: DeserializeOwned,
    {
        let mut attempt = 0;
        loop {
            let error = match self.attempt(url, body).await {
                Ok(value) => return Ok(value),
                Err(error) => error,
            };
            let Some(wait) = self.config.retry.delay(operation, &error, attempt) else {
                return Err(error);
            };
            tracing::debug!(
                target: "oicp_kit::client",
                ?operation, attempt, ?wait, %error,
                "retrying after a retryable failure"
            );
            tokio::time::sleep(wait).await;
            attempt += 1;
        }
    }

    async fn attempt<B, T>(&self, url: &str, body: &B) -> Result<T>
    where
        B: Serialize,
        T: DeserializeOwned,
    {
        let response = self.http.post(url).json(body).send().await.map_err(|e| send_error(url, e))?;
        let status = response.status();
        let retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok()?.trim().parse().ok())
            .map(Duration::from_secs);
        let bytes = self.read_body(url, response).await?;

        if !status.is_success() {
            return Err(OicpError::Http {
                status: status.as_u16(),
                url: url.to_owned(),
                body: String::from_utf8_lossy(&bytes).into_owned(),
                retry_after,
            });
        }
        refusal(&bytes)?;
        decode(&bytes)
    }

    /// Reads an answer, giving up as soon as it exceeds the configured limit.
    async fn read_body(&self, url: &str, mut response: reqwest::Response) -> Result<Vec<u8>> {
        let limit = self.config.max_response_bytes;
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| OicpError::transport_from(format!("the body of {url} could not be read"), e))?
        {
            if bytes.len() + chunk.len() > limit {
                return Err(OicpError::Decode {
                    message: format!("the answer of {url} is larger than {limit} bytes"),
                    pointer: None,
                });
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }
}

/// Tells a call that was never sent from one whose answer was lost, and names the cause.
fn send_error(url: &str, error: reqwest::Error) -> OicpError {
    if !error.is_connect() {
        return OicpError::transport_from(format!("POST {url} failed"), error);
    }
    let mut cause: &dyn std::error::Error = &error;
    while let Some(source) = cause.source() {
        cause = source;
    }
    let mut message = format!("{url}: {cause}");
    // The TLS stack reports a refused server certificate only as text at this distance.
    let untrusted = message.contains("invalid peer certificate");
    if untrusted {
        message.push_str(
            "; Hubject's servers use Hubject's own certificate authority, so pass its certificate \
             as `trusted_ca_pem`",
        );
    }
    OicpError::Connect { message, retryable: !untrusted, source: Some(Box::new(error)) }
}

/// Hubject answers a refused operation with 200 and `Result: false`; this turns it into an error.
///
/// A page of EVSE data never mentions `Result`, and searching it for the word is far cheaper than
/// parsing it to find that out.
fn refusal(bytes: &[u8]) -> Result<()> {
    #[derive(serde::Deserialize)]
    struct Verdict {
        #[serde(rename = "Result")]
        result: Option<bool>,
    }
    if !core::str::from_utf8(bytes).is_ok_and(|text| text.contains(r#""Result""#)) {
        return Ok(());
    }
    match serde_json::from_slice::<Verdict>(bytes) {
        Ok(Verdict { result: Some(false) }) => Err(OicpError::rejected(decode(bytes)?)),
        _ => Ok(()),
    }
}

/// Decodes `bytes` as `T`, reporting where in the JSON it went wrong.
fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    let deserializer = &mut serde_json::Deserializer::from_slice(bytes);
    serde_path_to_error::deserialize(deserializer).map_err(|e| OicpError::Decode {
        pointer: Some(e.path().to_string()),
        message: e.into_inner().to_string(),
    })
}

/// Checks a party identifier against a client certificate, for the client builders.
pub(crate) fn warn_on_identity_mismatch(
    identity: Option<&ClientIdentity>,
    id: &str,
) -> Option<IdentityWarning> {
    let warning = identity?.check_against(id);
    if let Some(warning) = &warning {
        tracing::warn!(target: "oicp_kit::client", "{warning}");
    }
    warning
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_decode_failure_says_where_in_the_json_it_happened() {
        #[derive(Debug, serde::Deserialize)]
        #[allow(dead_code)]
        struct Outer {
            inner: Inner,
        }
        #[derive(Debug, serde::Deserialize)]
        #[allow(dead_code)]
        struct Inner {
            value: u32,
        }
        let Err(err) = decode::<Outer>(br#"{"inner":{"value":"not a number"}}"#) else {
            panic!("a string is not a u32")
        };
        let OicpError::Decode { pointer, .. } = &err else { panic!("expected a decode error: {err}") };
        assert_eq!(pointer.as_deref(), Some("inner.value"));
    }

    #[test]
    fn the_default_configuration_points_at_qa_not_production() {
        let config = ClientConfig::default();
        assert!(!config.environment.is_production(), "a default that pushes to production is a trap");
        assert!(config.validate_requests);
    }
}
