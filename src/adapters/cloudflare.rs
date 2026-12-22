//! Cloudflare API v4: zones, DNS records (list, update, create, delete) and token verification.

use serde::Deserialize;
use serde_json::json;

use crate::domain::record::{RecordKind, RemoteRecord};
use crate::ports::{DnsProvider, PortError, TokenStatus};

pub struct Cloudflare {
    base: String,
    token: String,
    client: reqwest::Client,
}

impl Cloudflare {
    pub fn new(base: &str, token: String) -> Result<Self, PortError> {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .user_agent(concat!("rustflaresync/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| PortError::new(format!("http client: {e}")))?;
        Ok(Self {
            base: base.trim_end_matches('/').to_string(),
            token,
            client,
        })
    }

    async fn call<T: for<'de> Deserialize<'de>>(
        &self,
        req: reqwest::RequestBuilder,
    ) -> Result<T, PortError> {
        let resp = req
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(|e| PortError::new(e.to_string()))?;
        let status = resp.status();
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            let retry = resp
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("?")
                .to_string();
            return Err(PortError::new(format!(
                "rate limited by Cloudflare (retry after {retry} s)"
            )));
        }
        let env: Envelope<T> = resp
            .json()
            .await
            .map_err(|e| PortError::new(format!("HTTP {status}: unreadable response: {e}")))?;
        if !env.success {
            let msg = env
                .errors
                .iter()
                .map(|e| format!("{} {}", e.code, e.message))
                .collect::<Vec<_>>()
                .join("; ");
            return Err(PortError::new(format!("HTTP {status}: {msg}")));
        }
        env.result
            .ok_or_else(|| PortError::new(format!("HTTP {status}: no result")))
    }
}

#[derive(Deserialize)]
struct Envelope<T> {
    success: bool,
    #[serde(default)]
    errors: Vec<ApiError>,
    result: Option<T>,
}

#[derive(Deserialize)]
struct ApiError {
    code: i64,
    message: String,
}

#[derive(Deserialize)]
struct Zone {
    id: String,
}

#[derive(Deserialize)]
struct Record {
    id: String,
    name: String,
    #[serde(rename = "type")]
    kind: String,
    content: String,
    #[serde(default)]
    proxied: bool,
    ttl: u32,
    #[serde(default)]
    comment: Option<String>,
}

#[derive(Deserialize)]
struct Ignored {}

#[derive(Deserialize)]
struct TokenVerify {
    status: String,
    #[serde(default)]
    expires_on: Option<String>,
}

fn to_remote(r: Record) -> Option<RemoteRecord> {
    let kind = match r.kind.as_str() {
        "A" => RecordKind::A,
        "AAAA" => RecordKind::AAAA,
        _ => return None,
    };
    Some(RemoteRecord {
        id: r.id,
        name: r.name,
        kind,
        content: r.content,
        proxied: r.proxied,
        ttl: r.ttl,
        comment: r.comment,
    })
}

impl DnsProvider for Cloudflare {
    async fn zone_id(&self, zone: &str) -> Result<String, PortError> {
        let zones: Vec<Zone> = self
            .call(
                self.client
                    .get(format!("{}/zones", self.base))
                    .query(&[("name", zone)]),
            )
            .await?;
        match zones.as_slice() {
            [z] => Ok(z.id.clone()),
            [] => Err(PortError::new(format!(
                "zone {zone} not found (or not visible to this token)"
            ))),
            _ => Err(PortError::new(format!("zone {zone} is ambiguous"))),
        }
    }

    async fn records(&self, zone_id: &str, name: &str) -> Result<Vec<RemoteRecord>, PortError> {
        let url = format!("{}/zones/{zone_id}/dns_records", self.base);
        let records: Vec<Record> = self
            .call(
                self.client
                    .get(url)
                    .query(&[("name", name), ("per_page", "100")]),
            )
            .await?;
        Ok(records.into_iter().filter_map(to_remote).collect())
    }

    async fn update(
        &self,
        zone_id: &str,
        record_id: &str,
        content: &str,
        comment: Option<&str>,
    ) -> Result<(), PortError> {
        let url = format!("{}/zones/{zone_id}/dns_records/{record_id}", self.base);
        let body = match comment {
            Some(c) => json!({ "content": content, "comment": c }),
            None => json!({ "content": content }),
        };
        let _: Ignored = self.call(self.client.patch(url).json(&body)).await?;
        Ok(())
    }

    async fn create(
        &self,
        zone_id: &str,
        name: &str,
        kind: RecordKind,
        content: &str,
        proxied: bool,
        ttl: u32,
        comment: &str,
    ) -> Result<(), PortError> {
        let url = format!("{}/zones/{zone_id}/dns_records", self.base);
        let body = json!({ "type": kind.as_str(), "name": name, "content": content, "proxied": proxied, "ttl": ttl, "comment": comment });
        let _: Ignored = self.call(self.client.post(url).json(&body)).await?;
        Ok(())
    }

    async fn delete(&self, zone_id: &str, record_id: &str) -> Result<(), PortError> {
        let url = format!("{}/zones/{zone_id}/dns_records/{record_id}", self.base);
        let _: Ignored = self.call(self.client.delete(url)).await?;
        Ok(())
    }

    async fn verify_token(&self) -> Result<TokenStatus, PortError> {
        let v: TokenVerify = self
            .call(self.client.get(format!("{}/user/tokens/verify", self.base)))
            .await?;
        Ok(TokenStatus {
            active: v.status == "active",
            expires_on: v.expires_on,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_address_records_are_returned() {
        let r = |kind: &str| Record {
            id: "1".into(),
            name: "example.com".into(),
            kind: kind.into(),
            content: "x".into(),
            proxied: true,
            ttl: 1,
            comment: Some("managed-by: rustflaresync a/b".into()),
        };
        let a = to_remote(r("A")).unwrap();
        assert_eq!(a.kind, RecordKind::A);
        assert_eq!(a.comment.as_deref(), Some("managed-by: rustflaresync a/b"));
        assert_eq!(to_remote(r("AAAA")).unwrap().kind, RecordKind::AAAA);
        assert!(to_remote(r("CNAME")).is_none());
    }

    #[test]
    fn error_envelope_is_readable() {
        let env: Envelope<Vec<Zone>> = serde_json::from_str(
            r#"{"success":false,"errors":[{"code":10000,"message":"Authentication error"}],"result":null}"#,
        )
        .unwrap();
        assert!(!env.success);
        assert_eq!(env.errors[0].code, 10000);
    }

    #[test]
    fn token_verify_result() {
        let env: Envelope<TokenVerify> = serde_json::from_str(
            r#"{"success":true,"errors":[],"result":{"id":"x","status":"active","expires_on":"2027-06-01T00:00:00Z"}}"#,
        )
        .unwrap();
        let v = env.result.unwrap();
        assert_eq!(v.status, "active");
        assert_eq!(v.expires_on.as_deref(), Some("2027-06-01T00:00:00Z"));
    }
}
