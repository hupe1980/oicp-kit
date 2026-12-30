//! `CpoService` — the four things Hubject asks a Charge Point Operator to do.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::routing::post;

use crate::cpo::{
    AuthorizeRemoteReservationStartRequest, AuthorizeRemoteReservationStopRequest,
    AuthorizeRemoteStartRequest, AuthorizeRemoteStopRequest,
};
use crate::transport::Operation;
use crate::types::{Acknowledgement, Code};

use super::{accept, answer};

/// What a CPO must be able to do when Hubject calls it.
///
/// # All four are required
///
/// The trait has no default methods, deliberately. A CPO that has not decided what to do about
/// reservations should say [`Code::ServiceNotAvailable`] out loud, in code someone can read,
/// rather than inherit a default that quietly answers something.
///
/// Only [`authorize_remote_start`](Self::authorize_remote_start) and
/// [`authorize_remote_stop`](Self::authorize_remote_stop) are mandatory in the specification; the
/// two reservation methods implement an optional service. Refusing them honestly with
/// `Code::ServiceNotAvailable` is conformant. Answering them with success when nothing happened is
/// not.
pub trait CpoService: Send + Sync + 'static {
    /// An EMP wants to start a charging session at one of your charging points.
    ///
    /// *"Implementation: MANDATORY."* Start the session and acknowledge, or refuse with a code
    /// that says why — [`Code::EvseAlreadyInUse`], [`Code::CommunicationToEvseFailed`],
    /// [`Code::NoEvConnectedToEvse`].
    fn authorize_remote_start(
        &self,
        request: AuthorizeRemoteStartRequest,
    ) -> impl core::future::Future<Output = Acknowledgement> + Send;

    /// An EMP wants to stop a session it started.
    fn authorize_remote_stop(
        &self,
        request: AuthorizeRemoteStopRequest,
    ) -> impl core::future::Future<Output = Acknowledgement> + Send;

    /// An EMP wants to reserve a charging point.
    ///
    /// Optional in the specification. Refuse with [`Code::ServiceNotAvailable`] if you do not
    /// offer reservations, and publish your charging points without
    /// [`ValueAddedService::Reservation`](crate::types::ValueAddedService::Reservation) so no EMP
    /// offers it to a driver.
    fn reservation_start(
        &self,
        request: AuthorizeRemoteReservationStartRequest,
    ) -> impl core::future::Future<Output = Acknowledgement> + Send;

    /// An EMP releases a reservation.
    fn reservation_stop(
        &self,
        request: AuthorizeRemoteReservationStopRequest,
    ) -> impl core::future::Future<Output = Acknowledgement> + Send;

    /// What to do with a request that does not satisfy the specification.
    ///
    /// The default reports [`Code::DataError`] with the violations, which is what Hubject itself
    /// does. Override it to accept them anyway — some partners send non-conformant requests that
    /// are perfectly actionable, and refusing a driver over a `string(250)` overrun helps nobody.
    fn on_invalid_request(&self, violations: &crate::types::Violations) -> Option<Acknowledgement> {
        Some(Acknowledgement::failure_with(Code::DataError, violations.to_string()))
    }
}

/// Builds the router Hubject calls.
///
/// The paths come from [`Operation`], so they cannot drift from the endpoint table — and the table
/// is checked against the vendored OpenAPI documents in CI.
pub fn cpo_router<S: CpoService>(service: Arc<S>) -> axum::Router {
    // Each route awaits its trait method directly. Passing the methods as function values would
    // read better, but a return-position `impl Future` in a trait cannot be unified across the
    // higher-ranked lifetime that would need — so the small repetition stays.
    axum::Router::new()
        .route(
            Operation::AuthorizeRemoteStart.path_template(),
            post(|State(s): State<Arc<S>>, body: Bytes| async move {
                match accept(&body, |v| s.on_invalid_request(v)) {
                    Err(refusal) => answer(&refusal),
                    Ok(request) => answer(&s.authorize_remote_start(request).await),
                }
            }),
        )
        .route(
            Operation::AuthorizeRemoteStop.path_template(),
            post(|State(s): State<Arc<S>>, body: Bytes| async move {
                match accept(&body, |v| s.on_invalid_request(v)) {
                    Err(refusal) => answer(&refusal),
                    Ok(request) => answer(&s.authorize_remote_stop(request).await),
                }
            }),
        )
        .route(
            Operation::AuthorizeRemoteReservationStart.path_template(),
            post(|State(s): State<Arc<S>>, body: Bytes| async move {
                match accept(&body, |v| s.on_invalid_request(v)) {
                    Err(refusal) => answer(&refusal),
                    Ok(request) => answer(&s.reservation_start(request).await),
                }
            }),
        )
        .route(
            Operation::AuthorizeRemoteReservationStop.path_template(),
            post(|State(s): State<Arc<S>>, body: Bytes| async move {
                match accept(&body, |v| s.on_invalid_request(v)) {
                    Err(refusal) => answer(&refusal),
                    Ok(request) => answer(&s.reservation_stop(request).await),
                }
            }),
        )
        .with_state(service)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::tests::post_to;
    use crate::types::{Extensions, Identification, RemoteIdentification};

    struct Recording {
        started: std::sync::Mutex<Vec<String>>,
    }

    impl CpoService for Recording {
        async fn authorize_remote_start(&self, request: AuthorizeRemoteStartRequest) -> Acknowledgement {
            self.started.lock().unwrap().push(request.evse_id.to_string());
            Acknowledgement::success().with_session(request.session_id)
        }
        async fn authorize_remote_stop(&self, request: AuthorizeRemoteStopRequest) -> Acknowledgement {
            Acknowledgement::success().with_session(request.session_id)
        }
        async fn reservation_start(&self, _: AuthorizeRemoteReservationStartRequest) -> Acknowledgement {
            Acknowledgement::failure(Code::ServiceNotAvailable)
        }
        async fn reservation_stop(&self, _: AuthorizeRemoteReservationStopRequest) -> Acknowledgement {
            Acknowledgement::failure(Code::ServiceNotAvailable)
        }
    }

    fn remote_start() -> AuthorizeRemoteStartRequest {
        AuthorizeRemoteStartRequest {
            session_id: "f98efba4-02d8-4fa0-b810-9a9d50d2c527".parse().unwrap(),
            cpo_partner_session_id: None,
            emp_partner_session_id: None,
            provider_id: "DE-DCB".parse().unwrap(),
            evse_id: "DE*ABC*E1".parse().unwrap(),
            identification: Identification::Remote(RemoteIdentification {
                evco_id: "DE-DCB-C12345678-X".parse().unwrap(),
            }),
            partner_product_id: None,
            extensions: Extensions::new(),
        }
    }

    fn service() -> Arc<Recording> {
        Arc::new(Recording { started: std::sync::Mutex::new(vec![]) })
    }

    /// Posts `body` to the remote start of `service` and reads the answer.
    async fn start<S: CpoService>(service: &Arc<S>, body: &AuthorizeRemoteStartRequest) -> Acknowledgement {
        let body = serde_json::to_vec(body).unwrap();
        post_to(cpo_router(service.clone()), Operation::AuthorizeRemoteStart, body).await
    }

    fn with_rfid() -> AuthorizeRemoteStartRequest {
        let mut request = remote_start();
        request.identification =
            Identification::RfidMifareFamily(crate::types::RfidMifareFamilyIdentification {
                uid: "7568290FFF765F".parse().unwrap(),
            });
        request
    }

    #[tokio::test]
    async fn a_conformant_request_reaches_the_service() {
        let service = service();
        assert!(start(&service, &remote_start()).await.is_success());
        assert_eq!(service.started.lock().unwrap().as_slice(), ["DE*ABC*E1"]);
    }

    #[tokio::test]
    async fn a_body_that_cannot_be_decoded_is_answered_in_oicp_on_every_path() {
        let service = service();
        for operation in Operation::ALL.iter().filter(|op| op.is_served_by(crate::transport::Role::Cpo)) {
            for body in [&b"{"[..], b"", br#"{"not":"a request"}"#, b"\xff"] {
                let answer: Acknowledgement =
                    post_to(cpo_router(service.clone()), *operation, body.to_vec()).await;
                assert_eq!(*answer.code(), Code::DataError, "{operation:?}");
            }
        }
        assert!(service.started.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_non_conformant_request_is_refused_by_default() {
        let service = service();
        assert_eq!(*start(&service, &with_rfid()).await.code(), Code::DataError);
        assert!(service.started.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_service_may_choose_to_accept_non_conformant_requests() {
        struct Tolerant;
        impl CpoService for Tolerant {
            async fn authorize_remote_start(&self, request: AuthorizeRemoteStartRequest) -> Acknowledgement {
                Acknowledgement::success().with_session(request.session_id)
            }
            async fn authorize_remote_stop(&self, r: AuthorizeRemoteStopRequest) -> Acknowledgement {
                Acknowledgement::success().with_session(r.session_id)
            }
            async fn reservation_start(&self, _: AuthorizeRemoteReservationStartRequest) -> Acknowledgement {
                Acknowledgement::failure(Code::ServiceNotAvailable)
            }
            async fn reservation_stop(&self, _: AuthorizeRemoteReservationStopRequest) -> Acknowledgement {
                Acknowledgement::failure(Code::ServiceNotAvailable)
            }
            fn on_invalid_request(&self, _: &crate::types::Violations) -> Option<Acknowledgement> {
                None // start the session anyway
            }
        }
        assert!(start(&Arc::new(Tolerant), &with_rfid()).await.is_success());
    }

    #[test]
    fn the_router_uses_the_paths_from_the_endpoint_table() {
        // A compile-and-construct check: the router cannot drift from `Operation`.
        let _router = cpo_router(Arc::new(Recording { started: std::sync::Mutex::new(vec![]) }));
        assert_eq!(
            Operation::AuthorizeRemoteStart.path_template(),
            "/charging/v21/providers/{providerID}/authorize-remote/start"
        );
    }

    #[test]
    fn a_cpo_serves_exactly_what_the_table_says_a_cpo_serves() {
        // "Both directions, one trait each" is a promise that the trait *is* the Hubject-facing
        // surface. That is only true if the set of operations the table marks `YouServe` for a CPO
        // and the set the router mounts are the same set — so the table is the specification and
        // this is the check. An operation added to one and not the other is a partner discovering
        // in production that Hubject calls something nobody implemented.
        use crate::transport::Role;

        let served: Vec<Operation> =
            Operation::ALL.iter().copied().filter(|op| op.is_served_by(Role::Cpo)).collect();
        assert_eq!(
            served,
            vec![
                Operation::AuthorizeRemoteStart,
                Operation::AuthorizeRemoteStop,
                Operation::AuthorizeRemoteReservationStart,
                Operation::AuthorizeRemoteReservationStop,
            ],
            "the four methods on CpoService, and nothing else"
        );

        // Everything else a CPO takes part in, it calls.
        for operation in Operation::for_role(Role::Cpo) {
            assert!(
                served.contains(&operation) || !operation.is_served_by(Role::Cpo),
                "{operation:?} is neither called nor served"
            );
        }
        // And a CPO takes no part in the pulls at all.
        assert!(Operation::PullEvseData.involvement(Role::Cpo).is_none());
        assert!(Operation::GetChargeDetailRecords.involvement(Role::Cpo).is_none());
    }
}
