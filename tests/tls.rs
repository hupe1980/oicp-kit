//! The client over mutual TLS, against a server whose certificate comes from a private authority,
//! as Hubject's do.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use oicp_kit::client::{ClientConfig, ClientIdentity, EmpClient};
use oicp_kit::emp::PullEvseDataRequest;
use oicp_kit::transport::{HubjectEnv, OicpError, PageQuery};
use oicp_kit::types::GeoCoordinatesFormat;
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio_rustls::rustls::server::WebPkiClientVerifier;
use tokio_rustls::rustls::{RootCertStore, ServerConfig, crypto::aws_lc_rs};

const PAGE: &str = r#"{"content":[],"number":0,"size":2000,"totalElements":0,"totalPages":0,"first":true,"last":true,"numberOfElements":0}"#;

struct Server {
    environment: HubjectEnv,
    ca_pem: String,
    identity: ClientIdentity,
    connections: Arc<AtomicUsize>,
}

fn response(status: &str, headers: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n{headers}\r\n{body}",
        body.len()
    )
}

/// Serves `answer` to every request that arrives with a certificate from the same authority.
async fn serve(answer: String) -> Server {
    let mut authority = CertificateParams::new(vec![]).unwrap();
    authority.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let authority = CertifiedIssuer::self_signed(authority, KeyPair::generate().unwrap()).unwrap();

    let server_key = KeyPair::generate().unwrap();
    let server =
        CertificateParams::new(vec!["localhost".into()]).unwrap().signed_by(&server_key, &authority).unwrap();
    let client_key = KeyPair::generate().unwrap();
    let client =
        CertificateParams::new(vec!["DE-DCB".into()]).unwrap().signed_by(&client_key, &authority).unwrap();

    let provider = Arc::new(aws_lc_rs::default_provider());
    let mut roots = RootCertStore::empty();
    roots.add(authority.der().clone()).unwrap();
    let verifier =
        WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider.clone()).build().unwrap();
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_client_cert_verifier(verifier)
        .with_single_cert(
            vec![server.der().clone()],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(server_key.serialize_der())),
        )
        .unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let connections = Arc::new(AtomicUsize::new(0));
    let counter = connections.clone();
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            counter.fetch_add(1, Ordering::SeqCst);
            let (acceptor, answer) = (acceptor.clone(), answer.clone());
            tokio::spawn(async move {
                let Ok(mut tls) = acceptor.accept(tcp).await else { return };
                let mut request = vec![0; 16 * 1024];
                let _ = tls.read(&mut request).await;
                let _ = tls.write_all(answer.as_bytes()).await;
                let _ = tls.shutdown().await;
            });
        }
    });

    Server {
        environment: HubjectEnv::Custom(format!("https://localhost:{port}/api/oicp")),
        ca_pem: authority.pem(),
        identity: ClientIdentity::from_pem(format!("{}{}", client.pem(), client_key.serialize_pem()))
            .unwrap(),
        connections,
    }
}

async fn pull(server: &Server, trusted: bool, config: ClientConfig) -> Result<u64, OicpError> {
    let mut builder = EmpClient::builder()
        .environment(server.environment.clone())
        .provider_id("DE-DCB".parse().unwrap())
        .identity(server.identity.clone())
        .config(config);
    if trusted {
        builder = builder.trusted_ca_pem(server.ca_pem.clone());
    }
    let request = PullEvseDataRequest::full("DE-DCB".parse().unwrap(), GeoCoordinatesFormat::Google);
    let page = builder.build()?.pull_evse_data_page(&request, PageQuery::new()).await?;
    Ok(page.total_elements)
}

#[tokio::test]
async fn a_private_authority_and_a_client_certificate_complete_the_handshake() {
    let server = serve(response("200 OK", "", PAGE)).await;
    assert_eq!(pull(&server, true, ClientConfig::default()).await.unwrap(), 0);
}

#[tokio::test]
async fn an_untrusted_server_is_refused_once_with_the_cause_and_the_remedy() {
    let server = serve(response("200 OK", "", PAGE)).await;
    let error = pull(&server, false, ClientConfig::default()).await.unwrap_err();
    assert!(matches!(error, OicpError::Connect { retryable: false, .. }), "{error:?}");
    assert!(error.to_string().contains("invalid peer certificate"), "{error}");
    assert!(error.to_string().contains("trusted_ca_pem"), "{error}");
    assert_eq!(server.connections.load(Ordering::SeqCst), 1, "a refused certificate is not retried");
}

#[tokio::test]
async fn a_redirect_is_an_error_and_is_not_followed() {
    let elsewhere = serve(response("200 OK", "", PAGE)).await;
    let HubjectEnv::Custom(target) = &elsewhere.environment else { unreachable!() };
    let server = serve(response("307 Temporary Redirect", &format!("location: {target}\r\n"), "")).await;
    let error = pull(&server, true, ClientConfig::default()).await.unwrap_err();
    assert!(matches!(error, OicpError::Http { status: 307, .. }), "{error:?}");
    assert_eq!(elsewhere.connections.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn an_answer_over_the_limit_is_not_buffered() {
    let server = serve(response("200 OK", "", PAGE)).await;
    let limited = |max_response_bytes| ClientConfig { max_response_bytes, ..ClientConfig::default() };
    assert!(pull(&server, true, limited(PAGE.len())).await.is_ok(), "exactly at the limit is fine");
    let error = pull(&server, true, limited(PAGE.len() - 1)).await.unwrap_err();
    assert!(error.to_string().contains("larger than"), "{error}");
    assert!(!error.is_retryable());
}

#[test]
fn a_trust_setting_without_a_certificate_is_refused() {
    let built = EmpClient::builder().provider_id("DE-DCB".parse().unwrap()).trusted_ca_pem("").build();
    assert!(built.unwrap_err().to_string().contains("holds no certificate"));
}
