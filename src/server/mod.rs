//! The half of OICP that Hubject calls: an `axum` router driven by one trait per role.
//!
//! # The half everyone forgets
//!
//! OICP looks like a client protocol until you read the CPO document carefully. Four of its
//! operations are marked *"To `RECEIVE`"*, and one of them —
//! [`AuthorizeRemoteStart`](crate::cpo::AuthorizeRemoteStartRequest) — is
//! *"Implementation: `MANDATORY`"*. A CPO that has not implemented it cannot be started from a
//! driver's phone app, which is most of what an EMP's customers do.
//!
//! There is no discovery: the endpoints are URLs you give Hubject in their portal, and the first
//! time anyone finds out you got them wrong is when a driver's session does not start.
//!
//! So this module inverts the usual shape. You implement [`CpoService`] — a trait with four
//! methods, all of them mandatory — and [`cpo_router`] gives you an `axum` router with every path
//! wired to it, at the paths [`Operation`](crate::transport::Operation) says. If it compiles, your
//! Hubject-facing surface is complete.
//!
//! ```no_run
//! use oicp_kit::cpo::*;
//! use oicp_kit::server::{CpoService, cpo_router};
//! use oicp_kit::types::{Acknowledgement, Code};
//!
//! struct MyCpo;
//!
//! impl CpoService for MyCpo {
//!     async fn authorize_remote_start(&self, request: AuthorizeRemoteStartRequest) -> Acknowledgement {
//!         // …tell the charging point to start…
//!         Acknowledgement::success().with_session(request.session_id)
//!     }
//!     async fn authorize_remote_stop(&self, request: AuthorizeRemoteStopRequest) -> Acknowledgement {
//!         Acknowledgement::success().with_session(request.session_id)
//!     }
//!     async fn reservation_start(&self, _: AuthorizeRemoteReservationStartRequest) -> Acknowledgement {
//!         // Reservations are optional in the spec — say so honestly rather than lying with a 200.
//!         Acknowledgement::failure(Code::ServiceNotAvailable)
//!     }
//!     async fn reservation_stop(&self, _: AuthorizeRemoteReservationStopRequest) -> Acknowledgement {
//!         Acknowledgement::failure(Code::ServiceNotAvailable)
//!     }
//! }
//!
//! # async fn serve() -> Result<(), Box<dyn std::error::Error>> {
//! let app = cpo_router(std::sync::Arc::new(MyCpo));
//! let listener = tokio::net::TcpListener::bind("0.0.0.0:8443").await?;
//! axum::serve(listener, app).await?;
//! # Ok(())
//! # }
//! ```
//!
//! # Answering honestly
//!
//! Every handler returns an [`Acknowledgement`], and the router
//! sends it with `HTTP 200` whether it says success or failure — because that is what OICP does.
//! A refusal is `Result: false` and a [`Code`] saying why. Returning
//! `Acknowledgement::success()` from an operation you have not implemented is the one thing that
//! is worse than not implementing it: the EMP believes the session started.

mod cpo;
mod emp;

use axum::Json;
use axum::body::Bytes;
use axum::response::{IntoResponse as _, Response};

use crate::types::{Acknowledgement, Code, Validate, Violations};

pub use cpo::{CpoService, cpo_router};
pub use emp::{EmpService, emp_router};

/// Decodes and validates a request body, or says what to refuse it with.
///
/// Takes the bytes rather than axum's `Json`, whose rejections are plain-text `4xx` answers that
/// Hubject cannot read. `on_invalid` is the service's say about a request that decodes but is not
/// conformant.
fn accept<T: serde::de::DeserializeOwned + Validate>(
    body: &Bytes,
    on_invalid: impl FnOnce(&Violations) -> Option<Acknowledgement>,
) -> Result<T, Acknowledgement> {
    let request: T = serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(body))
        .map_err(|error| {
            // The message can quote the body, which names drivers: it goes to the caller, not the log.
            tracing::warn!(target: "oicp_kit::server", at = %error.path(), "a request could not be decoded");
            Acknowledgement::failure_with(Code::DataError, format!("{} at {}", error.inner(), error.path()))
        })?;
    if let Err(violations) = request.validate() {
        tracing::warn!(target: "oicp_kit::server", count = violations.len(), "a request is not conformant");
        if let Some(refusal) = on_invalid(&violations) {
            return Err(refusal);
        }
    }
    Ok(request)
}

/// An OICP answer: `HTTP 200` whatever it says. A `4xx` would read as a failed delivery.
fn answer<T: serde::Serialize>(value: &T) -> Response {
    Json(value).into_response()
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt as _;

    use crate::transport::Operation;

    /// Posts `body` to `operation` without a content type, as some partners do, and decodes the
    /// answer, which must be a `200`.
    pub(super) async fn post_to<T: serde::de::DeserializeOwned>(
        router: axum::Router,
        operation: Operation,
        body: Vec<u8>,
    ) -> T {
        let path =
            operation.path_template().replace("{providerID}", "DE-DCB").replace("{operatorID}", "DE*ABC");
        let request = Request::post(path).body(Body::from(body)).unwrap();
        let response = router.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{operation:?}");
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }
}
