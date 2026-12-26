//! Hardened blocking HTTPS: no redirects, bounded bodies, fixed hosts.

use crate::error::{QuotumError, Result};
use serde_json::Value;
use std::time::Duration;

pub(crate) const MAX_BODY: u64 = 1_048_576;
const USER_AGENT: &str = concat!("quotum/", env!("CARGO_PKG_VERSION"));

/// Which hosts a client may talk to besides the named HTTPS ones.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    PublicOnly,
    PublicAndLoopback,
}

pub struct Http {
    agent: ureq::Agent,
    allow_loopback: bool,
}

pub struct Response {
    pub status: u16,
    pub json: Option<Value>,
}

fn host_of(url: &str) -> Result<(bool, String)> {
    let (https, rest) = if let Some(rest) = url.strip_prefix("https://") {
        (true, rest)
    } else if let Some(rest) = url.strip_prefix("http://") {
        (false, rest)
    } else {
        return Err(QuotumError::InvalidUrl("scheme must be https"));
    };
    if url.chars().any(|c| c.is_control() || c.is_whitespace()) || url.contains('#') {
        return Err(QuotumError::InvalidUrl("control character or fragment"));
    }
    let authority = rest.split(['/', '?']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return Err(QuotumError::InvalidUrl(
            "missing host or embedded credentials",
        ));
    }
    let host = if let Some(inner) = authority.strip_prefix('[') {
        inner.split(']').next().unwrap_or_default()
    } else {
        authority.split(':').next().unwrap_or_default()
    };
    Ok((https, host.to_ascii_lowercase()))
}

fn is_loopback(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}

/// The host must be named by the caller; plain HTTP only reaches loopback,
/// and only when the client was built for tests.
pub(crate) fn validate_endpoint(url: &str, allowed: &[&str], allow_loopback: bool) -> Result<()> {
    let (https, host) = host_of(url)?;
    if https {
        return allowed
            .iter()
            .any(|a| a.eq_ignore_ascii_case(&host))
            .then_some(())
            .ok_or(QuotumError::InvalidUrl("host is not allowed"));
    }
    if allow_loopback && is_loopback(&host) {
        return Ok(());
    }
    Err(QuotumError::InvalidUrl("plain http is refused"))
}

impl Http {
    pub fn new(reach: Reach) -> Self {
        // ring, not aws-lc: no cmake and far less C to build. Its "deprecated"
        // note is about post-quantum key exchange, which these few API hosts
        // do not need. Already installed is fine.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(10)))
            .user_agent(USER_AGENT)
            .build();
        Self {
            agent: ureq::Agent::new_with_config(config),
            allow_loopback: reach == Reach::PublicAndLoopback,
        }
    }

    fn finish(&self, mut response: ureq::http::Response<ureq::Body>) -> Result<Response> {
        let status = response.status().as_u16();
        if (300..400).contains(&status) {
            return Err(QuotumError::RedirectBlocked);
        }
        let body = response
            .body_mut()
            .with_config()
            .limit(MAX_BODY)
            .read_to_vec()
            .map_err(map_error)?;
        Ok(Response {
            status,
            json: serde_json::from_slice(&body).ok(),
        })
    }

    pub fn get(&self, url: &str, allowed: &[&str], headers: &[(&str, &str)]) -> Result<Response> {
        validate_endpoint(url, allowed, self.allow_loopback)?;
        let mut request = self.agent.get(url);
        for (name, value) in headers {
            if value.chars().any(char::is_control) {
                return Err(QuotumError::InvalidUrl("control character in header"));
            }
            request = request.header(*name, *value);
        }
        let response = request.call().map_err(map_error)?;
        self.finish(response)
    }

    pub(crate) fn post_json(
        &self,
        url: &str,
        allowed: &[&str],
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> Result<Response> {
        validate_endpoint(url, allowed, self.allow_loopback)?;
        let mut request = self
            .agent
            .post(url)
            .header("Content-Type", "application/json");
        for (name, value) in headers {
            if value.chars().any(char::is_control) {
                return Err(QuotumError::InvalidUrl("control character in header"));
            }
            request = request.header(*name, *value);
        }
        let response = request.send(body).map_err(map_error)?;
        self.finish(response)
    }

    /// Strict loopback-only GET (used for local daemons like Ollama).
    pub(crate) fn get_loopback(&self, url: &str, headers: &[(&str, &str)]) -> Result<Response> {
        let (_, host) = host_of(url)?;
        if !is_loopback(&host) {
            return Err(QuotumError::InvalidUrl("loopback endpoint required"));
        }
        let mut request = self.agent.get(url);
        for (name, value) in headers {
            if value.chars().any(char::is_control) {
                return Err(QuotumError::InvalidUrl("control character in header"));
            }
            request = request.header(*name, *value);
        }
        let response = request.call().map_err(map_error)?;
        self.finish(response)
    }

    /// Strict loopback-only JSON POST (used for local daemons like Ollama).
    pub(crate) fn post_loopback_json(
        &self,
        url: &str,
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> Result<Response> {
        let (_, host) = host_of(url)?;
        if !is_loopback(&host) {
            return Err(QuotumError::InvalidUrl("loopback endpoint required"));
        }
        let mut request = self
            .agent
            .post(url)
            .header("Content-Type", "application/json");
        for (name, value) in headers {
            if value.chars().any(char::is_control) {
                return Err(QuotumError::InvalidUrl("control character in header"));
            }
            request = request.header(*name, *value);
        }
        let response = request.send(body).map_err(map_error)?;
        self.finish(response)
    }
}

fn map_error(err: ureq::Error) -> QuotumError {
    match err {
        ureq::Error::TooManyRedirects => QuotumError::RedirectBlocked,
        ureq::Error::BodyExceedsLimit(_) => QuotumError::BodyTooLarge,
        other => QuotumError::HttpTransport(Box::new(other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_check_rejects_remote_hosts() {
        assert!(
            validate_endpoint("https://api.github.com/user", &["api.github.com"], false).is_ok()
        );
        assert!(
            validate_endpoint("http://api.github.com/user", &["api.github.com"], true).is_err()
        );
        let http = Http::new(Reach::PublicOnly);
        assert!(matches!(
            http.get_loopback("http://example.com/api/balance", &[]),
            Err(QuotumError::InvalidUrl(_))
        ));
        assert!(matches!(
            http.post_loopback_json("https://192.168.1.1/api/me", &[], b"{}"),
            Err(QuotumError::InvalidUrl(_))
        ));
        assert!(matches!(
            http.get_loopback("http://127.0.0.1@example.com/api/balance", &[]),
            Err(QuotumError::InvalidUrl(_))
        ));
    }
}
