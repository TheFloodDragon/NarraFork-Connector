//! The sole production dialer. No caller-provided roots, verifier, proxy or plaintext fallback.
use crate::{Endpoint, NetError};
use tokio::io::{AsyncRead, AsyncWrite};

pub(crate) trait Wire: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Wire for T {}
pub(crate) type Stream = Box<dyn Wire>;

#[cfg(target_os = "android")]
static ANDROID_READY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Call with the native app's application context after packaging the verifier AAR.
#[cfg(target_os = "android")]
pub fn init_android_verifier(
    env: &mut jni::Env,
    application_context: jni::objects::JObject,
) -> Result<(), NetError> {
    rustls_platform_verifier::android::init_with_env(env, application_context)
        .map_err(|_| NetError::Tls)?;
    ANDROID_READY.store(true, std::sync::atomic::Ordering::Release);
    Ok(())
}

#[cfg(any(
    windows,
    target_os = "android",
    target_vendor = "apple",
    all(target_os = "linux", not(target_env = "ohos"))
))]
fn connector() -> Result<tokio_rustls::TlsConnector, NetError> {
    use rustls_platform_verifier::BuilderVerifierExt;
    use std::sync::Arc;
    use tokio_rustls::{
        rustls::{self, ClientConfig},
        TlsConnector,
    };
    #[cfg(target_os = "android")]
    if !ANDROID_READY.load(std::sync::atomic::Ordering::Acquire) {
        return Err(NetError::UnsupportedPlatform);
    }
    let mut config =
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .map_err(|_| NetError::Tls)?
            .with_platform_verifier()
            .map_err(|_| NetError::Tls)?
            .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(TlsConnector::from(Arc::new(config)))
}

#[cfg(any(
    windows,
    target_os = "android",
    target_vendor = "apple",
    target_os = "linux",
    target_env = "ohos"
))]
pub(crate) async fn dial(endpoint: &Endpoint) -> Result<Stream, NetError> {
    use tokio::net::TcpStream;
    use tokio_rustls::rustls::pki_types::ServerName;
    use url::{Host, Url};
    #[cfg(target_env = "ohos")]
    let connector = crate::ohos::connector()?;
    #[cfg(not(target_env = "ohos"))]
    let connector = connector()?;
    let base = Url::parse(endpoint.canonical()).map_err(|_| NetError::InvalidInput)?;
    let host = match base.host().ok_or(NetError::InvalidInput)? {
        Host::Domain(d) => d.to_owned(),
        Host::Ipv4(v) => v.to_string(),
        Host::Ipv6(v) => v.to_string(),
    };
    let name = ServerName::try_from(host.clone()).map_err(|_| NetError::InvalidInput)?;
    let tcp = TcpStream::connect((
        host.as_str(),
        base.port_or_known_default().ok_or(NetError::InvalidInput)?,
    ))
    .await
    .map_err(|_| NetError::Offline)?;
    let tls = connector
        .connect(name, tcp)
        .await
        .map_err(|_| NetError::Tls)?;
    Ok(Box::new(tls))
}

#[cfg(not(any(
    windows,
    target_os = "android",
    target_vendor = "apple",
    target_os = "linux",
    target_env = "ohos"
)))]
pub(crate) async fn dial(_: &Endpoint) -> Result<Stream, NetError> {
    Err(NetError::UnsupportedPlatform)
}

#[cfg(all(test, windows))]
#[tokio::test]
async fn windows_rejects_an_untrusted_chain_before_any_http_or_ws() {
    use std::sync::Arc;
    use tokio_rustls::{
        rustls::{
            self,
            pki_types::{PrivatePkcs8KeyDer, ServerName},
            ServerConfig,
        },
        TlsAcceptor,
    };
    let name = "connector-fixture.invalid";
    let pair = rcgen::generate_simple_self_signed(vec![name.into()]).unwrap();
    let server =
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![pair.cert.der().clone()],
                PrivatePkcs8KeyDer::from(pair.signing_key.serialize_der()).into(),
            )
            .unwrap();
    let (local, peer) = tokio::io::duplex(32 * 1024);
    let acceptor = TlsAcceptor::from(Arc::new(server));
    let client = connector().unwrap();
    let (result, _) = tokio::join!(
        client.connect(ServerName::try_from(name).unwrap(), local),
        acceptor.accept(peer)
    );
    let error = result
        .err()
        .expect("untrusted synthetic issuer was accepted");
    assert!(matches!(
        error
            .get_ref()
            .and_then(|e| e.downcast_ref::<rustls::Error>()),
        Some(rustls::Error::InvalidCertificate(_))
    ));
}
