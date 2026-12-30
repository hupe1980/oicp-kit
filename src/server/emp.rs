//! `EmpService` — the four things Hubject asks an e-Mobility Provider to do.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::State;
use axum::routing::post;

use crate::cpo::{
    AuthorizationStartResponse, AuthorizationStopResponse, AuthorizeStartRequest, AuthorizeStopRequest,
    ChargeDetailRecord, ChargingNotification,
};
use crate::transport::Operation;
use crate::types::{Acknowledgement, Code};

use super::{accept, answer};

/// What an EMP must be able to do when Hubject calls it.
///
/// # This is where the money is decided
///
/// [`authorize_start`](Self::authorize_start) is the method that says whether a driver may charge,
/// and it is answered in the seconds a driver is standing at a charging point. Two rules:
///
/// * **Answer quickly.** Hubject reports a timeout to the CPO as
///   [`Code::PartnerDidNotRespond`], and the driver is refused.
/// * **Say why.** A refusal with `000 Success` is unreadable; a refusal with
///   [`Code::NoValidContract`] or [`Code::EvcoIdLocked`] tells the CPO's support desk what
///   happened. [`AuthorizationStartResponse::not_authorized`] fills both fields consistently.
pub trait EmpService: Send + Sync + 'static {
    /// A driver has presented a card or an app at a charging point. May they charge?
    ///
    /// Return [`AuthorizationStartResponse::authorized`] with a session id you can settle against
    /// later, or [`AuthorizationStartResponse::not_authorized`] with the reason.
    fn authorize_start(
        &self,
        request: AuthorizeStartRequest,
    ) -> impl core::future::Future<Output = AuthorizationStartResponse> + Send;

    /// A driver wants to stop a session. May they?
    fn authorize_stop(
        &self,
        request: AuthorizeStopRequest,
    ) -> impl core::future::Future<Output = AuthorizationStopResponse> + Send;

    /// A completed session, for billing.
    ///
    /// Acknowledge only once it is durably stored: an acknowledged CDR is not sent again.
    fn charge_detail_record(
        &self,
        cdr: ChargeDetailRecord,
    ) -> impl core::future::Future<Output = Acknowledgement> + Send;

    /// Something happened during a session in progress.
    ///
    /// Optional in the specification, and the one that makes a driver's app show live progress.
    fn charging_notification(
        &self,
        notification: ChargingNotification,
    ) -> impl core::future::Future<Output = Acknowledgement> + Send;

    /// What to do with a request that does not satisfy the specification.
    ///
    /// The default reports [`Code::DataError`]. Overriding it to return `None` accepts the request
    /// anyway — which for a CDR is often right: refusing to be billed because a CPO overran a text
    /// field is not a commercial position anyone wants to defend.
    fn on_invalid_request(&self, violations: &crate::types::Violations) -> Option<Acknowledgement> {
        Some(Acknowledgement::failure_with(Code::DataError, violations.to_string()))
    }
}

/// Builds the router Hubject calls for an EMP.
///
/// The authorization paths are the CPO-facing ones — Hubject forwards a CPO's `AuthorizeStart` to
/// the EMP at the same path shape — so this router serves the `operators/{operatorID}` paths.
pub fn emp_router<S: EmpService>(service: Arc<S>) -> axum::Router {
    // Each route awaits its trait method directly; see the note in the CPO router for why the
    // methods are not passed as values.
    axum::Router::new()
        .route(
            Operation::AuthorizeStart.path_template(),
            post(|State(s): State<Arc<S>>, body: Bytes| async move {
                match accept(&body, |v| s.on_invalid_request(v)) {
                    Err(refusal) => {
                        answer(&AuthorizationStartResponse::not_authorized(refusal.status_code.code))
                    }
                    Ok(request) => answer(&s.authorize_start(request).await),
                }
            }),
        )
        .route(
            Operation::AuthorizeStop.path_template(),
            post(|State(s): State<Arc<S>>, body: Bytes| async move {
                match accept(&body, |v| s.on_invalid_request(v)) {
                    Err(refusal) => answer(&not_authorized_stop(refusal.status_code.code)),
                    Ok(request) => answer(&s.authorize_stop(request).await),
                }
            }),
        )
        .route(
            Operation::ChargeDetailRecord.path_template(),
            post(|State(s): State<Arc<S>>, body: Bytes| async move {
                match accept(&body, |v| s.on_invalid_request(v)) {
                    Err(refusal) => answer(&refusal),
                    Ok(cdr) => answer(&s.charge_detail_record(cdr).await),
                }
            }),
        )
        .route(
            Operation::ChargingNotifications.path_template(),
            post(|State(s): State<Arc<S>>, body: Bytes| async move {
                match accept(&body, |v| s.on_invalid_request(v)) {
                    Err(refusal) => answer(&refusal),
                    Ok(notification) => answer(&s.charging_notification(notification).await),
                }
            }),
        )
        .with_state(service)
}

fn not_authorized_stop(code: Code) -> AuthorizationStopResponse {
    AuthorizationStopResponse {
        session_id: None,
        cpo_partner_session_id: None,
        emp_partner_session_id: None,
        provider_id: None,
        authorization_status: crate::cpo::AuthorizationStatus::NotAuthorized,
        status_code: code.into(),
        extensions: crate::types::Extensions::new(),
    }
}

// Fixtures come from `testkit::samples`, so these tests compile when that feature is on.
#[cfg(all(test, feature = "testkit"))]
mod tests {
    use super::*;
    use crate::server::tests::post_to;
    use crate::testkit::samples;
    use crate::types::Validate as _;

    struct Emp {
        refuse: Option<Code>,
        cdrs: std::sync::Mutex<Vec<ChargeDetailRecord>>,
    }

    impl EmpService for Emp {
        async fn authorize_start(&self, _: AuthorizeStartRequest) -> AuthorizationStartResponse {
            match &self.refuse {
                None => AuthorizationStartResponse::authorized(samples::session_id()),
                Some(code) => AuthorizationStartResponse::not_authorized(code.clone()),
            }
        }
        async fn authorize_stop(&self, _: AuthorizeStopRequest) -> AuthorizationStopResponse {
            AuthorizationStopResponse {
                session_id: None,
                cpo_partner_session_id: None,
                emp_partner_session_id: None,
                provider_id: None,
                authorization_status: crate::cpo::AuthorizationStatus::Authorized,
                status_code: Code::Success.into(),
                extensions: crate::types::Extensions::new(),
            }
        }
        async fn charge_detail_record(&self, cdr: ChargeDetailRecord) -> Acknowledgement {
            self.cdrs.lock().unwrap().push(cdr);
            Acknowledgement::success()
        }
        async fn charging_notification(&self, _: ChargingNotification) -> Acknowledgement {
            Acknowledgement::success()
        }
    }

    fn emp(refuse: Option<Code>) -> Emp {
        Emp { refuse, cdrs: std::sync::Mutex::new(vec![]) }
    }

    async fn send<T: serde::de::DeserializeOwned>(
        service: &Arc<impl EmpService>,
        operation: Operation,
        body: &impl serde::Serialize,
    ) -> T {
        post_to(emp_router(service.clone()), operation, serde_json::to_vec(body).unwrap()).await
    }

    #[tokio::test]
    async fn an_authorization_reaches_the_service_and_comes_back_conformant() {
        let request = samples::authorize_start_request("DE*ABC*E1");
        let answer: AuthorizationStartResponse =
            send(&Arc::new(emp(None)), Operation::AuthorizeStart, &request).await;
        assert!(answer.is_authorized());
        assert!(answer.validate().is_ok());
    }

    #[tokio::test]
    async fn a_refusal_carries_the_reason_and_validates() {
        let request = samples::authorize_start_request("DE*ABC*E1");
        let service = Arc::new(emp(Some(Code::NoValidContract)));
        let answer: AuthorizationStartResponse = send(&service, Operation::AuthorizeStart, &request).await;
        assert!(!answer.is_authorized());
        assert_eq!(answer.status_code.code, Code::NoValidContract);
        // A refusal never claims 000.
        assert!(answer.validate().is_ok());
    }

    #[tokio::test]
    async fn a_cdr_reaches_the_service() {
        let service = Arc::new(emp(None));
        let cdr = samples::charge_detail_record("DE*ABC*E1", samples::session_id());
        let answer: Acknowledgement = send(&service, Operation::ChargeDetailRecord, &cdr).await;
        assert!(answer.is_success());
        assert_eq!(service.cdrs.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_body_that_cannot_be_decoded_is_answered_in_the_shape_of_its_operation() {
        let service = Arc::new(emp(None));
        for body in [&b"{"[..], b"", br#"{"not":"a request"}"#] {
            let post = |operation| {
                post_to::<serde_json::Value>(emp_router(service.clone()), operation, body.to_vec())
            };
            for operation in [Operation::AuthorizeStart, Operation::AuthorizeStop] {
                let answer = post(operation).await;
                assert_eq!(answer["AuthorizationStatus"], "NotAuthorized", "{operation:?}");
                assert_eq!(answer["StatusCode"]["Code"], "022");
            }
            for operation in [Operation::ChargeDetailRecord, Operation::ChargingNotifications] {
                let answer = post(operation).await;
                assert_eq!(answer["Result"], false, "{operation:?}");
                assert_eq!(answer["StatusCode"]["Code"], "022");
            }
        }
        assert!(service.cdrs.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_non_conformant_cdr_is_refused_by_default_but_can_be_accepted() {
        let mut cdr = samples::charge_detail_record("DE*ABC*E1", samples::session_id());
        cdr.consumed_energy = crate::types::Number::from(99); // contradicts the meter readings

        let service = Arc::new(emp(None));
        let refused: Acknowledgement = send(&service, Operation::ChargeDetailRecord, &cdr).await;
        assert_eq!(*refused.code(), Code::DataError);
        assert!(service.cdrs.lock().unwrap().is_empty());

        let tolerant = Arc::new(Tolerant(std::sync::Mutex::new(vec![])));
        let accepted: Acknowledgement = send(&tolerant, Operation::ChargeDetailRecord, &cdr).await;
        assert!(accepted.is_success());
        assert_eq!(tolerant.0.lock().unwrap().len(), 1);
    }

    /// An EMP that bills a CDR whatever the violations, and reconciles later.
    struct Tolerant(std::sync::Mutex<Vec<ChargeDetailRecord>>);

    impl EmpService for Tolerant {
        async fn authorize_start(&self, _: AuthorizeStartRequest) -> AuthorizationStartResponse {
            AuthorizationStartResponse::not_authorized(Code::NoValidContract)
        }
        async fn authorize_stop(&self, _: AuthorizeStopRequest) -> AuthorizationStopResponse {
            not_authorized_stop(Code::SessionIsInvalid)
        }
        async fn charge_detail_record(&self, cdr: ChargeDetailRecord) -> Acknowledgement {
            self.0.lock().unwrap().push(cdr);
            Acknowledgement::success()
        }
        async fn charging_notification(&self, _: ChargingNotification) -> Acknowledgement {
            Acknowledgement::success()
        }
        fn on_invalid_request(&self, _: &crate::types::Violations) -> Option<Acknowledgement> {
            None // bill it anyway, and reconcile later
        }
    }

    #[test]
    fn an_emp_serves_exactly_what_the_table_says_an_emp_serves() {
        // The mirror of the CPO check: an EMP implements the *other* four, at paths a CPO calls.
        // `AuthorizeRemoteStart` is the pair that makes the point — an EMP calls it and a CPO
        // serves it, at one path, so no single "direction" on the operation can be true for both.
        use crate::transport::Role;

        let served: Vec<Operation> =
            Operation::ALL.iter().copied().filter(|op| op.is_served_by(Role::Emp)).collect();
        assert_eq!(
            served,
            vec![
                Operation::AuthorizeStart,
                Operation::AuthorizeStop,
                Operation::ChargeDetailRecord,
                Operation::ChargingNotifications,
            ],
            "the four methods on EmpService, and nothing else"
        );

        for operation in [Operation::AuthorizeRemoteStart, Operation::PullEvseData] {
            assert_eq!(
                operation.involvement(Role::Emp),
                Some(crate::transport::Involvement::YouCall),
                "{operation:?} is one an EMP calls"
            );
        }
        assert!(Operation::AuthorizeRemoteStart.is_served_by(Role::Cpo), "and a CPO serves it");
        assert!(Operation::PushEvseData.involvement(Role::Emp).is_none(), "an EMP pushes no fleet");
    }

    #[test]
    fn the_router_builds() {
        let _router = emp_router(Arc::new(emp(None)));
    }
}
