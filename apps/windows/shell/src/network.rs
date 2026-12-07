//! One validated Engine routing snapshot per app start, shared by all browser environments.
use connector_app::ProxyConfig;
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Snapshot {
    proxy: ProxyConfig,
    active_proxy: ProxyConfig,
    restart_required: bool,
}

#[derive(Clone)]
pub(crate) struct BrowserProxy {
    arguments: String,
    route: ProxyConfig,
}

impl BrowserProxy {
    pub(crate) fn from_status(value: Value) -> Result<Self, &'static str> {
        let snapshot: Snapshot =
            serde_json::from_value(value).map_err(|_| "invalidNetworkConfig")?;
        snapshot
            .proxy
            .validate()
            .map_err(|_| "invalidNetworkConfig")?;
        snapshot
            .active_proxy
            .validate()
            .map_err(|_| "invalidNetworkConfig")?;
        if snapshot.restart_required != (snapshot.proxy != snapshot.active_proxy) {
            return Err("invalidNetworkConfig");
        }
        Self::new(&snapshot.active_proxy)
    }

    fn new(proxy: &ProxyConfig) -> Result<Self, &'static str> {
        // Reuse the transport validator before constructing any Chromium arguments. No shell,
        // URL credentials, PAC, bypass lists, or unvalidated option text crosses this boundary.
        let proxy = proxy.canonicalized().map_err(|_| "invalidNetworkConfig")?;
        let arguments = match &proxy {
            ProxyConfig::Direct {} => "--no-proxy-server".to_owned(),
            ProxyConfig::Http { host, port } => Self::manual("http", host, *port),
            ProxyConfig::Socks5 { host, port } => Self::manual("socks5", host, *port),
        };
        Ok(Self {
            arguments,
            route: proxy,
        })
    }

    fn manual(scheme: &str, host: &str, port: u16) -> String {
        let host = if host.contains(':') {
            format!("[{host}]")
        } else {
            host.to_owned()
        };
        // Chromium's implicit localhost/link-local bypass must not leak traffic around the
        // selected proxy. A single proxy URI deliberately has no direct:// fallback entry.
        format!("--proxy-server={scheme}://{host}:{port} --proxy-bypass-list=<-loopback>")
    }

    pub(crate) fn arguments(&self) -> &str {
        &self.arguments
    }
    pub(crate) fn download_route(&self) -> ProxyConfig {
        self.route.clone()
    }

    #[cfg(test)]
    pub(crate) fn direct() -> Self {
        Self::new(&ProxyConfig::default()).unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn status(proxy: Value) -> Value {
        json!({"proxy":proxy,"activeProxy":proxy,"restartRequired":false})
    }

    #[test]
    fn routing_is_explicit_and_manual_modes_disable_implicit_bypass() {
        assert_eq!(BrowserProxy::direct().arguments(), "--no-proxy-server");
        for (mode, host, expected) in [
            ("http", "proxy.example.org", "http://proxy.example.org:8080"),
            ("socks5", "127.0.0.1", "socks5://127.0.0.1:8080"),
            ("http", "::1", "http://[::1]:8080"),
        ] {
            let p = BrowserProxy::from_status(status(json!({"mode":mode,"host":host,"port":8080})))
                .unwrap();
            assert_eq!(
                p.arguments(),
                format!("--proxy-server={expected} --proxy-bypass-list=<-loopback>")
            );
            assert!(!p.arguments().contains("direct://"));
        }
    }

    #[test]
    fn saved_changes_do_not_change_existing_environment_options() {
        let active = json!({"mode":"socks5","host":"localhost","port":1080});
        let initial = BrowserProxy::from_status(status(active.clone())).unwrap();
        let staged = BrowserProxy::from_status(
            json!({"proxy":{"mode":"direct"},"activeProxy":active,"restartRequired":true}),
        )
        .unwrap();
        assert_eq!(initial.arguments(), staged.arguments());
        assert_eq!(initial.download_route(), staged.download_route());
        assert_eq!(initial.clone().arguments(), initial.arguments());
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
            assert!(BrowserProxy::from_status(status(proxy)).is_err());
        }
        assert!(BrowserProxy::from_status(json!({"proxy":{"mode":"direct"},"activeProxy":{"mode":"direct"},"restartRequired":true})).is_err());
        assert!(
            BrowserProxy::from_status(
                json!({"proxy":{"mode":"direct"},"activeProxy":{"mode":"direct"}})
            )
            .is_err()
        );
        assert!(BrowserProxy::from_status(json!({"proxy":{"mode":"direct"},"activeProxy":{"mode":"direct"},"restartRequired":false,"arguments":"--no-proxy-server"})).is_err());
    }
}
