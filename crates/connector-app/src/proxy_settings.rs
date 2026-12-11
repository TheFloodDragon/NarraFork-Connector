use crate::{ProxyConfig, ProxyCredentials, Result};
use chacha20poly1305::{
    aead::{Aead, Payload},
    KeyInit, XChaCha20Poly1305, XNonce,
};
use serde_json::Value;
use zeroize::Zeroizing;

pub(crate) type ProxyKey = Zeroizing<[u8; 32]>;
const NONCE_LEN: usize = 24;
const TAG_LEN: usize = 16;
const PURPOSE: &[u8] = b"NarraFork proxy credentials v1\0";

fn proxy_credentials(value: &Value) -> Result<ProxyCredentials> {
    let invalid = "invalidProxy";
    let fields = value
        .as_object()
        .filter(|fields| fields.len() == 2)
        .ok_or(invalid)?;
    let username = fields
        .get("username")
        .and_then(Value::as_str)
        .ok_or(invalid)?;
    let password = fields
        .get("password")
        .and_then(Value::as_str)
        .ok_or(invalid)?;
    ProxyCredentials::new(username.to_owned(), password.to_owned()).map_err(|_| invalid.into())
}

/// Validate the trusted settings write before a host relays it to the engine.
pub fn validate_proxy_request(request: &Value) -> Result<()> {
    parse_proxy_update(request).map(|_| ())
}

pub(crate) fn parse_proxy_update(
    request: &Value,
) -> Result<(ProxyConfig, Option<Option<ProxyCredentials>>)> {
    let invalid = "invalidProxy";
    let route: ProxyConfig =
        serde_json::from_value(request["proxy"].clone()).map_err(|_| invalid)?;
    let route = route.canonicalized().map_err(|_| invalid)?;
    let update = match request.get("credentials") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(value) => {
            let pair = proxy_credentials(value)?;
            pair.validate_for(&route).map_err(|_| invalid)?;
            Some(Some(pair))
        }
    };
    Ok((route, update))
}

#[derive(PartialEq, Eq)]
pub(crate) struct ProxySetting {
    pub route: ProxyConfig,
    pub sealed: Option<Vec<u8>>,
}

impl ProxySetting {
    pub fn public(&self) -> Value {
        let mut view = serde_json::json!(self.route);
        if self.sealed.is_some() {
            view["hasCredentials"] = Value::Bool(true);
        }
        view
    }

    fn associated_data(&self) -> Result<Vec<u8>> {
        let mut data = PURPOSE.to_vec();
        serde_json::to_writer(&mut data, &self.route).map_err(|_| "invalidProxy".to_owned())?;
        Ok(data)
    }

    pub fn credentials(&self, key: Option<&ProxyKey>) -> Result<Option<ProxyCredentials>> {
        let Some(sealed) = self.sealed.as_ref() else {
            return Ok(None);
        };
        let unavailable = "proxyCredentialsUnavailable";
        let key = key.ok_or(unavailable)?;
        if sealed.len() < NONCE_LEN + TAG_LEN {
            return Err(unavailable.into());
        }
        let (nonce, message) = sealed.split_at(NONCE_LEN);
        let plaintext = Zeroizing::new(
            XChaCha20Poly1305::new((&**key).into())
                .decrypt(
                    XNonce::from_slice(nonce),
                    Payload {
                        msg: message,
                        aad: &self.associated_data()?,
                    },
                )
                .map_err(|_| unavailable)?,
        );
        let credentials = unpack_credentials(&plaintext).ok_or(unavailable)?;
        credentials
            .validate_for(&self.route)
            .map_err(|_| unavailable)?;
        Ok(Some(credentials))
    }

    pub fn seal(&mut self, key: Option<&ProxyKey>, credentials: &ProxyCredentials) -> Result<()> {
        let unavailable = "proxyCredentialsUnavailable";
        let key = key.ok_or(unavailable)?;
        let mut nonce = [0; NONCE_LEN];
        getrandom::getrandom(&mut nonce).map_err(|_| unavailable)?;
        let plaintext = pack_credentials(credentials);
        let encrypted = XChaCha20Poly1305::new((&**key).into())
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: &plaintext,
                    aad: &self.associated_data()?,
                },
            )
            .map_err(|_| unavailable)?;
        let mut sealed = Vec::with_capacity(nonce.len() + encrypted.len());
        sealed.extend_from_slice(&nonce);
        sealed.extend_from_slice(&encrypted);
        self.sealed = Some(sealed);
        Ok(())
    }
}

pub(crate) fn pack_credentials(value: &ProxyCredentials) -> Zeroizing<Vec<u8>> {
    let username = value.username().as_bytes();
    let password = value.password().as_bytes();
    let mut out = Zeroizing::new(Vec::with_capacity(1 + username.len() + password.len()));
    out.push(username.len() as u8);
    out.extend_from_slice(username);
    out.extend_from_slice(password);
    out
}

fn unpack_credentials(bytes: &[u8]) -> Option<ProxyCredentials> {
    let (&len, input) = bytes.split_first()?;
    let (username, password) = input.split_at_checked(usize::from(len))?;
    let username = std::str::from_utf8(username).ok()?;
    let password = std::str::from_utf8(password).ok()?;
    ProxyCredentials::new(username.to_owned(), password.to_owned()).ok()
}
