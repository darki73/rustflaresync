//! Address sources over HTTPS: plain-text responses ("203.0.113.7") and Cloudflare's trace format ("ip=...").

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use crate::ports::{AddressSource, PortError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    V4,
    V6,
}

pub struct HttpAddressSource {
    url: String,
    family: Family,
    client: reqwest::Client,
}

impl HttpAddressSource {
    /// The client binds to the family's unspecified address, so the request leaves over that family.
    pub fn new(url: &str, family: Family, timeout: Duration) -> Result<Self, PortError> {
        let local: IpAddr = match family {
            Family::V4 => Ipv4Addr::UNSPECIFIED.into(),
            Family::V6 => Ipv6Addr::UNSPECIFIED.into(),
        };
        let client = reqwest::Client::builder()
            .local_address(local)
            .timeout(timeout)
            .user_agent(concat!("rustflaresync/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| PortError::new(format!("http client: {e}")))?;
        Ok(Self {
            url: url.to_string(),
            family,
            client,
        })
    }
}

/// Extracts the address from a response body.
pub fn parse_body(body: &str) -> Option<IpAddr> {
    if let Some(line) = body.lines().find_map(|l| l.trim().strip_prefix("ip=")) {
        return line.trim().parse().ok();
    }
    body.trim().parse().ok()
}

impl AddressSource for HttpAddressSource {
    fn name(&self) -> &str {
        &self.url
    }

    async fn fetch(&self) -> Result<IpAddr, PortError> {
        let resp = self
            .client
            .get(&self.url)
            .send()
            .await
            .map_err(|e| PortError::new(e.to_string()))?;
        if !resp.status().is_success() {
            return Err(PortError::new(format!("HTTP {}", resp.status())));
        }
        let body = resp
            .text()
            .await
            .map_err(|e| PortError::new(e.to_string()))?;
        let ip = parse_body(&body).ok_or_else(|| PortError::new("no address in the response"))?;
        let family_ok = matches!(
            (self.family, ip),
            (Family::V4, IpAddr::V4(_)) | (Family::V6, IpAddr::V6(_))
        );
        if !family_ok || ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
            return Err(PortError::new(format!("unusable address {ip}")));
        }
        Ok(ip)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_bodies() {
        assert_eq!(
            parse_body("203.0.113.7\n"),
            Some("203.0.113.7".parse().unwrap())
        );
        assert_eq!(
            parse_body("2001:db8::7"),
            Some("2001:db8::7".parse().unwrap())
        );
        assert_eq!(parse_body("<html>nope</html>"), None);
    }

    #[test]
    fn cloudflare_trace_body() {
        let body = "fl=12f\nh=1.1.1.1\nip=203.0.113.7\nts=1797842318.1\nvisit_scheme=https\n";
        assert_eq!(parse_body(body), Some("203.0.113.7".parse().unwrap()));
    }
}
