//! What the use case needs from the outside world. Adapters implement these traits.

use std::future::Future;
use std::net::IpAddr;

use crate::app::{Addresses, RecordOutcome, SourceResult};
use crate::domain::record::{RecordKind, RemoteRecord};

#[derive(Debug, Clone, thiserror::Error)]
#[error("{0}")]
pub struct PortError(pub String);

impl PortError {
    pub fn new(msg: impl Into<String>) -> Self {
        Self(msg.into())
    }
}

/// Reports the public address as seen from the outside.
pub trait AddressSource: Send + Sync {
    fn name(&self) -> &str;
    fn fetch(&self) -> impl Future<Output = Result<IpAddr, PortError>> + Send;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenStatus {
    pub active: bool,
    /// RFC 3339 expiry, when the token has one.
    pub expires_on: Option<String>,
}

/// The DNS provider holding the records.
pub trait DnsProvider: Send + Sync {
    fn zone_id(&self, zone: &str) -> impl Future<Output = Result<String, PortError>> + Send;
    /// Every A and AAAA record with exactly this name.
    fn records(
        &self,
        zone_id: &str,
        name: &str,
    ) -> impl Future<Output = Result<Vec<RemoteRecord>, PortError>> + Send;
    fn update(
        &self,
        zone_id: &str,
        record_id: &str,
        content: &str,
        comment: Option<&str>,
    ) -> impl Future<Output = Result<(), PortError>> + Send;
    #[allow(clippy::too_many_arguments)]
    fn create(
        &self,
        zone_id: &str,
        name: &str,
        kind: RecordKind,
        content: &str,
        proxied: bool,
        ttl: u32,
        comment: &str,
    ) -> impl Future<Output = Result<(), PortError>> + Send;
    fn delete(
        &self,
        zone_id: &str,
        record_id: &str,
    ) -> impl Future<Output = Result<(), PortError>> + Send;
    fn verify_token(&self) -> impl Future<Output = Result<TokenStatus, PortError>> + Send;
}

/// Whether this instance may write right now.
pub trait Leadership: Send + Sync {
    fn is_leader(&self) -> bool;
}

/// Where results are reported (metrics).
pub trait Telemetry: Send + Sync {
    fn leadership(&self, leader: bool);
    fn addresses(&self, addresses: &Addresses, sources: &[SourceResult]);
    fn record(&self, key: &str, outcome: &RecordOutcome);
    fn forget_record(&self, key: &str);
    fn token(&self, status: Option<&TokenStatus>);
}
