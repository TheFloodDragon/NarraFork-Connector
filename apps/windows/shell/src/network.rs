//! One validated Engine routing snapshot per app start, shared by all browser environments.
use connector_app::{Engine, ProxyConfig, ProxyCredentials};
use std::sync::Arc;
use url::Url;

#[derive(Clone)]
pub(crate) struct BrowserProxy {
    arguments: String,
    route: ProxyConfig,
    auth: Result<Option<Arc<HttpProxyAuth>>, &'static str>,
}

pub(crate) struct HttpProxyAuth {
    origin: url::Origin,
    pub(crate) credentials: ProxyCredentials,
}

impl HttpProxyAuth {
    pub(crate) fn matches_origin(&self, url: &Url) -> bool {
        url.origin() == self.origin
    }

    pub(crate) fn accepts_challenge(&self, uri: &str, challenge: &str) -> bool {
        challenge
            .split_ascii_whitespace()
            .next()
            .is_some_and(|s| s.eq_ignore_ascii_case("basic"))
            && Url::parse(uri).is_ok_and(|url| {
                self.matches_origin(&url)
                    && url.path() == "/"
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none()
            })
    }
}

impl BrowserProxy {
    pub(crate) fn from_engine(engine: &Engine) -> Result<Self, &'static str> {
        Self::new(
            engine.active_proxy(),
            engine
                .active_proxy_credentials()
                .map_err(|_| "proxyCredentialsUnavailable"),
        )
    }

    fn new(
        proxy: &ProxyConfig,
        credentials: Result<Option<&ProxyCredentials>, &'static str>,
    ) -> Result<Self, &'static str> {
        let route = proxy.canonicalized().map_err(|_| "invalidNetworkConfig")?;
        let (scheme, host, port) = match &route {
            ProxyConfig::Direct {} => {
                return Ok(Self {
                    arguments: "--no-proxy-server".to_owned(),
                    route,
                    auth: Ok(None),
                });
            }
            ProxyConfig::Http { host, port } => ("http", host, *port),
            ProxyConfig::Socks5 { host, port } => ("socks5", host, *port),
        };
        let host = if host.contains(':') {
            format!("[{host}]")
        } else {
            host.to_owned()
        };
        let uri = format!("{scheme}://{host}:{port}");
        let auth = credentials.and_then(|value| match value {
            Some(credentials) if scheme == "http" => Ok(Some(Arc::new(HttpProxyAuth {
                origin: Url::parse(&uri)
                    .map_err(|_| "invalidNetworkConfig")?
                    .origin(),
                credentials: credentials.clone(),
            }))),
            Some(_) => Err("browserProxyCredentialsUnsupported"),
            None => Ok(None),
        });
        // Disable Chromium's implicit localhost/link-local bypass.
        let arguments = format!("--proxy-server={uri} --proxy-bypass-list=<-loopback>");
        Ok(Self {
            arguments,
            route,
            auth,
        })
    }

    pub(crate) fn arguments(&self) -> &str {
        &self.arguments
    }

    pub(crate) fn credentials(&self) -> Result<Option<Arc<HttpProxyAuth>>, &'static str> {
        self.auth.clone()
    }

    pub(crate) fn download_route(
        &self,
    ) -> Result<(ProxyConfig, Option<ProxyCredentials>), &'static str> {
        let credentials = self.credentials()?.map(|auth| auth.credentials.clone());
        Ok((self.route.clone(), credentials))
    }

    #[cfg(test)]
    pub(crate) fn direct() -> Self {
        Self::new(&ProxyConfig::default(), Ok(None)).unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn routing_is_explicit_and_manual_modes_disable_implicit_bypass() {
        assert_eq!(BrowserProxy::direct().arguments(), "--no-proxy-server");
        for (mode, host, expected) in [
            ("http", "proxy.example.org", "http://proxy.example.org:8080"),
            ("socks5", "127.0.0.1", "socks5://127.0.0.1:8080"),
            ("http", "::1", "http://[::1]:8080"),
        ] {
            let route =
                serde_json::from_value(json!({"mode":mode,"host":host,"port":8080})).unwrap();
            let p = BrowserProxy::new(&route, Ok(None)).unwrap();
            assert_eq!(
                p.arguments(),
                format!("--proxy-server={expected} --proxy-bypass-list=<-loopback>")
            );
            assert!(!p.arguments().contains("direct://"));
        }
    }

    #[test]
    fn saved_changes_do_not_change_existing_environment_options() {
        let dir = tempfile::tempdir().unwrap();
        let engine = Engine::open(dir.path()).unwrap();
        let first = BrowserProxy::from_engine(&engine).unwrap();
        let request =
            json!({"op":"network.set","proxy":{"mode":"socks5","host":"localhost","port":1080}});
        let reply: serde_json::Value =
            serde_json::from_str(&engine.call(&request.to_string())).unwrap();
        assert_eq!(reply["data"]["restartRequired"], true);
        let staged = BrowserProxy::from_engine(&engine).unwrap();
        assert_eq!(staged.arguments(), first.arguments());
        assert_eq!(
            staged.download_route().unwrap().0,
            first.download_route().unwrap().0
        );
        assert!(staged.download_route().unwrap().1.is_none());
        assert_eq!(first.clone().arguments(), first.arguments());
    }

    #[test]
    fn malformed_settings_never_produce_direct_or_injected_arguments() {
        for proxy in [
            json!({"mode":"direct","host":"ignored.invalid"}),
            json!({"mode":"system"}),
            json!({"mode":"http","host":"good --no-proxy-server","port":80}),
            json!({"mode":"http","host":"proxy;direct://","port":80}),
            json!({"mode":"http","host":"user:password@proxy","port":80}),
            json!({"mode":"socks5","host":"127.1","port":1080}),
            json!({"mode":"http","host":"proxy","port":0}),
            json!({"mode":"http","host":"proxy","port":65536}),
            json!({"mode":"http","host":"proxy","port":"80"}),
            json!({"mode":"http","host":"proxy","port":80,"password":"secret"}),
        ] {
            let result = serde_json::from_value::<ProxyConfig>(proxy);
            assert!(result.is_err() || BrowserProxy::new(&result.unwrap(), Ok(None)).is_err());
        }
    }

    #[test]
    fn basic_auth_matches_only_the_configured_proxy_uri() {
        let route = ProxyConfig::Http {
            host: "::1".to_owned(),
            port: 8080,
        };
        let pair = ProxyCredentials::new("fixture-user".into(), "fixture-password".into()).unwrap();
        let proxy = BrowserProxy::new(&route, Ok(Some(&pair))).unwrap();
        let auth = proxy.credentials().unwrap().unwrap();
        let (download_route, download_credentials) = proxy.download_route().unwrap();
        assert_eq!(download_route, route);
        assert!(download_credentials.is_some());
        assert!(auth.accepts_challenge("http://[::1]:8080", "Basic realm=\"fixture\""));
        for uri in [
            "http://nf.example:8080/",
            "https://[::1]:8080/",
            "http://[::1]:8081/",
            "http://[::1]:8080/work/",
            "http://[::1]:8080/?field=other",
        ] {
            assert!(!auth.accepts_challenge(uri, "Basic realm=\"fixture\""));
        }
        assert!(!auth.accepts_challenge("http://[::1]:8080", "Digest realm=\"fixture\""));
        assert!(!proxy.arguments().contains("fixture"));
        let socks = ProxyConfig::Socks5 {
            host: "::1".to_owned(),
            port: 8080,
        };
        let socks = BrowserProxy::new(&socks, Ok(Some(&pair))).unwrap();
        assert_eq!(
            socks.credentials().err(),
            Some("browserProxyCredentialsUnsupported")
        );
    }
}
