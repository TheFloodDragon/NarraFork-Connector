//! HarmonyOS NetStack is the trust authority; no peer- or caller-supplied roots.
use std::ffi::{CStr, CString};
use std::sync::Arc;
use tokio_rustls::{
    rustls::{
        self,
        client::{
            danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
            verify_server_name,
        },
        crypto::{self, CryptoProvider},
        pki_types::{CertificateDer, ServerName, UnixTime},
        server::ParsedCertificate,
        CertificateError, ClientConfig, DigitallySignedStruct, Error, SignatureScheme,
    },
    TlsConnector,
};

const MAX_CERTS: usize = 16;
const MAX_CERT_BYTES: usize = 128 * 1024;
const MAX_CHAIN_BYTES: usize = 512 * 1024;

pub(crate) fn connector() -> Result<TlsConnector, crate::NetError> {
    let provider = Arc::new(crypto::ring::default_provider());
    let verifier = OhosVerifier {
        provider: Arc::clone(&provider),
    };
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
        .map_err(|_| crate::NetError::Tls)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier))
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(TlsConnector::from(Arc::new(config)))
}

struct BoundedChain<'a> {
    leaf: &'a [u8],
    intermediates: &'a [CertificateDer<'a>],
}

impl<'a> BoundedChain<'a> {
    fn new(
        leaf: &'a CertificateDer<'_>,
        intermediates: &'a [CertificateDer<'a>],
    ) -> Result<Self, Error> {
        if intermediates.len() >= MAX_CERTS {
            return Err(CertificateError::BadEncoding.into());
        }
        let chain = Self {
            leaf: leaf.as_ref(),
            intermediates,
        };
        let mut remaining = MAX_CHAIN_BYTES;
        for der in chain.leaf_first() {
            if der.is_empty() || der.len() > MAX_CERT_BYTES || der.len() > remaining {
                return Err(CertificateError::BadEncoding.into());
            }
            remaining -= der.len();
        }
        Ok(chain)
    }

    fn leaf_first(&self) -> impl Iterator<Item = &[u8]> {
        std::iter::once(self.leaf).chain(self.intermediates.iter().map(|der| der.as_ref()))
    }

    fn descriptors(&self) -> Vec<NfDerSlice> {
        self.leaf_first()
            .map(|der| NfDerSlice {
                data: der.as_ptr(),
                len: der.len(),
            })
            .collect()
    }
}

#[repr(C)]
struct NfDerSlice {
    data: *const u8,
    len: usize,
}

fn hostname(server_name: &ServerName<'_>) -> Result<CString, Error> {
    let host = match server_name {
        ServerName::DnsName(dns) => {
            // DnsName already checks label lengths and hyphens, but permits underscores.
            let dns = dns.as_ref();
            if dns.is_empty()
                || !dns
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.'))
            {
                return Err(CertificateError::NotValidForName.into());
            }
            // Check A-labels with the same IDNA parser used for the selected endpoint.
            match url::Host::parse(dns) {
                Ok(url::Host::Domain(host)) if host.eq_ignore_ascii_case(dns) => host,
                _ => return Err(CertificateError::NotValidForName.into()),
            }
        }
        ServerName::IpAddress(ip) => std::net::IpAddr::from(*ip).to_string(),
        _ => return Err(CertificateError::NotValidForName.into()),
    };
    CString::new(host).map_err(|_| CertificateError::NotValidForName.into())
}

#[derive(Debug)]
struct OhosVerifier {
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for OhosVerifier {
    fn verify_server_cert(
        &self,
        leaf: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        // The fixed NetStack ABI cannot authenticate a stapled OCSP response.
        if !ocsp_response.is_empty() {
            return Err(CertificateError::InvalidOcspResponse.into());
        }
        let chain = BoundedChain::new(leaf, intermediates)?;
        let host = hostname(server_name)?;
        let parsed =
            ParsedCertificate::try_from(leaf).map_err(|_| CertificateError::BadEncoding)?;
        verify_server_name(&parsed, server_name).map_err(|_| CertificateError::NotValidForName)?;

        let root = system_trust::VerifiedRoot::obtain(&chain, &host)?;
        root.verify_server_path(&parsed, intermediates, now, &self.provider)?;
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        crypto::verify_tls12_signature(
            msg,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
        .map_err(|_| CertificateError::BadSignature.into())
    }

    fn verify_tls13_signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        crypto::verify_tls13_signature(
            msg,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
        .map_err(|_| CertificateError::BadSignature.into())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

mod system_trust {
    use super::*;
    use rustls::{client::verify_server_cert_signed_by_trust_anchor, RootCertStore};

    // Only obtain() can construct this type in production. In particular, no caller
    // may nominate a CA, even one present at the end of the peer's chain.
    pub(super) struct VerifiedRoot(RootCertStore);

    impl VerifiedRoot {
        pub(super) fn obtain(chain: &BoundedChain<'_>, hostname: &CStr) -> Result<Self, Error> {
            let mut output = vec![0; MAX_CERT_BYTES];
            let mut len = 0;
            let status = ffi::verify(chain, hostname, &mut output, &mut len);
            Self::from_netstack_reply(status, &output, len, chain.leaf)
        }

        fn from_netstack_reply(
            status: u32,
            output: &[u8],
            len: usize,
            leaf: &[u8],
        ) -> Result<Self, Error> {
            if status != 0 || !(1..=MAX_CERT_BYTES).contains(&len) {
                return Err(CertificateError::ApplicationVerificationFailure.into());
            }
            let root = output
                .get(..len)
                .ok_or(CertificateError::ApplicationVerificationFailure)?;
            if root == leaf {
                return Err(CertificateError::ApplicationVerificationFailure.into());
            }
            let mut store = RootCertStore::empty();
            store
                .add(CertificateDer::from(root))
                .map_err(|_| CertificateError::BadEncoding)?;
            Ok(Self(store))
        }

        pub(super) fn verify_server_path(
            &self,
            leaf: &ParsedCertificate<'_>,
            intermediates: &[CertificateDer<'_>],
            now: UnixTime,
            provider: &CryptoProvider,
        ) -> Result<(), Error> {
            // NetStack authenticated this root for this hostname and handshake; webpki
            // also requires a path suitable for TLS server authentication at rustls' time.
            verify_server_cert_signed_by_trust_anchor(
                leaf,
                &self.0,
                intermediates,
                now,
                provider.signature_verification_algorithms.all,
            )
            .map_err(|err| {
                use CertificateError::*;
                match err {
                    Error::InvalidCertificate(InvalidPurpose | InvalidPurposeContext { .. }) => {
                        InvalidPurpose
                    }
                    Error::InvalidCertificate(Expired | ExpiredContext { .. }) => Expired,
                    Error::InvalidCertificate(NotValidYet | NotValidYetContext { .. }) => {
                        NotValidYet
                    }
                    _ => ApplicationVerificationFailure,
                }
                .into()
            })
        }
    }

    #[cfg(all(test, windows))]
    mod tests {
        use super::*;
        use rcgen::{
            BasicConstraints, CertificateParams, CertifiedIssuer, DnType, ExtendedKeyUsagePurpose,
            IsCa, KeyPair, KeyUsagePurpose,
        };
        use std::time::Duration;

        fn ca_params(name: &str) -> CertificateParams {
            let mut p = CertificateParams::default();
            p.distinguished_name.push(DnType::CommonName, name);
            p.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
            p.key_usages = vec![KeyUsagePurpose::KeyCertSign];
            p
        }

        fn root(name: &str) -> CertifiedIssuer<'static, KeyPair> {
            CertifiedIssuer::self_signed(ca_params(name), KeyPair::generate().unwrap()).unwrap()
        }

        #[test]
        fn accepts_only_success_and_bounded_nonleaf_der_from_the_output() {
            let ca = root("synthetic root");
            let der = ca.der().as_ref();
            let mut output = vec![0xa5; MAX_CERT_BYTES];
            output[..der.len()].copy_from_slice(der);
            let reply = |status, len| {
                VerifiedRoot::from_netstack_reply(status, &output, len, b"different leaf")
            };
            assert!(reply(0, der.len()).is_ok()); // Only the reported prefix, not the padding.
            for (status, len) in [
                (1, der.len()),
                (u32::MAX, der.len()),
                (0, 0),
                (0, MAX_CERT_BYTES + 1),
                (0, usize::MAX),
            ] {
                assert!(reply(status, len).is_err());
            }
            assert!(
                VerifiedRoot::from_netstack_reply(0, der, der.len() + 1, b"different leaf")
                    .is_err()
            );
            assert!(VerifiedRoot::from_netstack_reply(0, &output, der.len(), der).is_err());
            assert!(reply(0, 1).is_err());
        }

        #[test]
        fn rechecks_server_eku_time_and_chain_only_to_the_platform_anchor() {
            let ca = root("synthetic system root");
            let intermediate = CertifiedIssuer::signed_by(
                ca_params("synthetic intermediate"),
                KeyPair::generate().unwrap(),
                &ca,
            )
            .unwrap();
            let issue = |eku| {
                let mut p = CertificateParams::new(vec!["peer.invalid".into()]).unwrap();
                p.not_before = rcgen::date_time_ymd(2024, 1, 1);
                p.not_after = rcgen::date_time_ymd(2026, 1, 1);
                p.key_usages = vec![KeyUsagePurpose::DigitalSignature];
                p.extended_key_usages = vec![eku];
                p.signed_by(&KeyPair::generate().unwrap(), &intermediate)
                    .unwrap()
            };
            let server = issue(ExtendedKeyUsagePurpose::ServerAuth);
            let client = issue(ExtendedKeyUsagePurpose::ClientAuth);
            let provider = Arc::new(crypto::ring::default_provider());
            let path = std::slice::from_ref(intermediate.der());
            let parsed = ParsedCertificate::try_from(server.der()).unwrap();
            let client_only = ParsedCertificate::try_from(client.der()).unwrap();
            let at = |seconds| UnixTime::since_unix_epoch(Duration::from_secs(seconds));
            let now = at(1_735_689_600); // 2025-01-01, inside the leaf validity interval.
            let netstack_reply = |ca: &CertificateDer<'_>, leaf: &CertificateDer<'_>| {
                VerifiedRoot::from_netstack_reply(0, ca.as_ref(), ca.as_ref().len(), leaf.as_ref())
                    .unwrap()
            };
            let verified = netstack_reply(ca.der(), server.der());
            assert_eq!(
                verified.verify_server_path(&parsed, path, now, &provider),
                Ok(())
            );
            assert_eq!(
                netstack_reply(ca.der(), client.der()).verify_server_path(
                    &client_only,
                    path,
                    now,
                    &provider
                ),
                Err(CertificateError::InvalidPurpose.into())
            );
            assert_eq!(
                verified.verify_server_path(&parsed, path, at(0), &provider),
                Err(CertificateError::NotValidYet.into())
            );
            assert_eq!(
                verified.verify_server_path(&parsed, path, at(1_893_456_000), &provider),
                Err(CertificateError::Expired.into())
            );
            assert!(verified
                .verify_server_path(&parsed, &[], now, &provider)
                .is_err());

            // A complete chain including its own root cannot substitute for the platform result.
            let peer_chain = [intermediate.der().clone(), ca.der().clone()];
            let wrong_root = root("unrelated root");
            assert!(netstack_reply(wrong_root.der(), server.der())
                .verify_server_path(&parsed, &peer_chain, now, &provider)
                .is_err());
            let verifier = OhosVerifier { provider };
            let name = ServerName::try_from("peer.invalid").unwrap();
            assert_eq!(
                verifier
                    .verify_server_cert(server.der(), &peer_chain, &name, &[], now)
                    .unwrap_err(),
                Error::InvalidCertificate(CertificateError::ApplicationVerificationFailure)
            );
        }
    }
}

#[cfg(target_env = "ohos")]
#[allow(unsafe_code)]
mod ffi {
    use super::{BoundedChain, CStr, NfDerSlice};
    use std::ffi::c_char;

    unsafe extern "C" {
        fn nf_ohos_verify_chain(
            leaf_first: *const NfDerSlice,
            count: usize,
            hostname: *const c_char,
            verified_root_der: *mut u8,
            root_cap: usize,
            verified_root_len: *mut usize,
        ) -> u32;
    }

    pub(super) fn verify(
        chain: &BoundedChain<'_>,
        hostname: &CStr,
        root: &mut [u8],
        root_len: &mut usize,
    ) -> u32 {
        let descriptors = chain.descriptors();
        // SAFETY: descriptors contains count initialized C-layout entries, borrowing
        // live DER, and hostname is NUL-terminated. The disjoint output buffer and
        // length are exclusively writable for the call. The trusted shim respects
        // root_cap, only writes the two outputs, retains/frees nothing, and never unwinds.
        unsafe {
            nf_ohos_verify_chain(
                descriptors.as_ptr(),
                descriptors.len(),
                hostname.as_ptr(),
                root.as_mut_ptr(),
                root.len(),
                root_len,
            )
        }
    }
}

// No foreign symbol, trust store or configurable verifier in Windows unit tests.
#[cfg(all(test, windows))]
mod ffi {
    use super::{BoundedChain, CStr};

    pub(super) fn verify(
        _: &BoundedChain<'_>,
        _: &CStr,
        _: &mut [u8],
        root_len: &mut usize,
    ) -> u32 {
        *root_len = 0;
        u32::MAX
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use rustls::internal::msgs::codec::Codec;
    use rustls::pki_types::PrivatePkcs8KeyDer;

    fn verifier() -> OhosVerifier {
        OhosVerifier {
            provider: Arc::new(crypto::ring::default_provider()),
        }
    }

    #[test]
    fn leaf_first_and_chain_limits_are_inclusive() {
        let leaf = CertificateDer::from(&b"leaf"[..]);
        let issuers = [
            CertificateDer::from(&b"first"[..]),
            CertificateDer::from(&b"second"[..]),
        ];
        let chain = BoundedChain::new(&leaf, &issuers).unwrap();
        let descriptors = chain.descriptors();
        assert_eq!(descriptors.len(), 3);
        for (entry, der) in descriptors.iter().zip([&leaf, &issuers[0], &issuers[1]]) {
            assert_eq!(entry.data, der.as_ref().as_ptr());
            assert_eq!(entry.len, der.as_ref().len());
        }
        assert_eq!(
            BoundedChain::new(&leaf, &[]).unwrap().leaf_first().count(),
            1
        );
        let issuers = vec![leaf.clone(); MAX_CERTS];
        assert!(BoundedChain::new(&leaf, &issuers[..MAX_CERTS - 1]).is_ok());
        assert!(BoundedChain::new(&leaf, &issuers).is_err());

        let empty = CertificateDer::from(&[][..]);
        assert!(BoundedChain::new(&empty, &[]).is_err());
        assert!(BoundedChain::new(&leaf, &[empty]).is_err());
        let bytes = vec![0; MAX_CERT_BYTES + 1];
        let oversize = CertificateDer::from(bytes.as_slice());
        assert!(BoundedChain::new(&oversize, &[]).is_err());
        assert!(BoundedChain::new(&leaf, &[oversize]).is_err());
        let max = CertificateDer::from(&bytes[..MAX_CERT_BYTES]);
        let mut rest = vec![max.clone(); 3];
        assert!(BoundedChain::new(&max, &rest).is_ok());
        rest.push(CertificateDer::from(&b"x"[..]));
        assert!(BoundedChain::new(&max, &rest).is_err());
    }

    #[test]
    fn passes_only_canonical_nul_terminated_dns_and_ip_hosts() {
        for (input, expected) in [
            ("EXAMPLE.test.", "example.test"),
            ("xn--bcher-kva.test", "xn--bcher-kva.test"),
            ("192.0.2.1", "192.0.2.1"),
            ("2001:0DB8:0:0:0:0:0:1", "2001:db8::1"),
        ] {
            let name = hostname(&ServerName::try_from(input).unwrap()).unwrap();
            assert_eq!(
                name.as_bytes_with_nul(),
                [expected.as_bytes(), &[0]].concat()
            );
        }
        for input in [
            "",
            ".",
            "bad..test",
            "_srv.test",
            "xn--a.test",
            "bad\0.test",
            "host:443",
            "fe80::1%eth0",
        ] {
            assert!(
                ServerName::try_from(input)
                    .ok()
                    .and_then(|name| hostname(&name).ok())
                    .is_none(),
                "{input:?}"
            );
        }
    }

    #[test]
    fn checks_sans_staples_and_platform_denial_on_the_verifier() {
        let names = ["peer.invalid", "192.0.2.1", "2001:db8::1"];
        let pair = rcgen::generate_simple_self_signed(
            names.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
        )
        .unwrap();
        let verifier = verifier();
        let verify = |cert: &CertificateDer<'_>, host: &str, staple: &[u8]| {
            verifier.verify_server_cert(
                cert,
                &[],
                &ServerName::try_from(host).unwrap(),
                staple,
                UnixTime::now(),
            )
        };
        for name in names {
            assert_eq!(
                verify(pair.cert.der(), name, &[]).unwrap_err(),
                Error::InvalidCertificate(CertificateError::ApplicationVerificationFailure)
            );
        }
        for name in ["other.invalid", "192.0.2.2", "2001:db8::2"] {
            assert_eq!(
                verify(pair.cert.der(), name, &[]).unwrap_err(),
                Error::InvalidCertificate(CertificateError::NotValidForName)
            );
        }
        assert_eq!(
            verify(pair.cert.der(), names[0], b"staple").unwrap_err(),
            Error::InvalidCertificate(CertificateError::InvalidOcspResponse)
        );
        assert_eq!(
            verify(&CertificateDer::from(&b"not DER"[..]), names[0], &[]).unwrap_err(),
            Error::InvalidCertificate(CertificateError::BadEncoding)
        );
    }

    #[test]
    fn both_tls_versions_verify_the_peer_signature_with_the_configured_ring_provider() {
        let connector = connector().unwrap();
        let config = connector.config();
        assert_eq!(config.alpn_protocols, [b"http/1.1".to_vec()]);
        assert!(!config.client_auth_cert_resolver.has_certs());
        let provider = config.crypto_provider();
        let verifier = verifier();
        assert_eq!(
            verifier.supported_verify_schemes(),
            provider
                .signature_verification_algorithms
                .supported_schemes()
        );

        let pair = rcgen::generate_simple_self_signed(vec!["peer.invalid".into()]).unwrap();
        let key = provider
            .key_provider
            .load_private_key(PrivatePkcs8KeyDer::from(pair.signing_key.serialize_der()).into())
            .unwrap();
        let signer = key
            .choose_scheme(&[SignatureScheme::ECDSA_NISTP256_SHA256])
            .unwrap();
        let msg = b"synthetic handshake transcript";
        let sig = signer.sign(msg).unwrap();
        // DigitallySignedStruct has no public constructor. Decode a real TLS wire signature.
        let mut wire = signer.scheme().get_encoding();
        u16::try_from(sig.len()).unwrap().encode(&mut wire);
        wire.extend_from_slice(&sig);
        let dss = DigitallySignedStruct::read_bytes(&wire).unwrap();
        let cert = pair.cert.der();
        assert!(verifier.verify_tls12_signature(msg, cert, &dss).is_ok());
        assert!(verifier.verify_tls13_signature(msg, cert, &dss).is_ok());
        assert!(verifier
            .verify_tls12_signature(b"different transcript", cert, &dss)
            .is_err());
        assert!(verifier
            .verify_tls13_signature(b"different transcript", cert, &dss)
            .is_err());
    }
}
