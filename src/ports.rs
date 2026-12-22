//! What the use case needs from the outside world. Adapters implement these traits.

use std::future::Future;
use std::net::IpAddr;

use crate::app::CycleReport;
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
    ) -> impl Future<Output = Result<(), PortError>> + Send;
    fn create(
        &self,
        zone_id: &str,
        name: &str,
        kind: RecordKind,
        content: &str,
        proxied: bool,
        ttl: u32,
    ) -> impl Future<Output = Result<(), PortError>> + Send;
}

/// Whether this instance may write right now.
pub trait Leadership: Send + Sync {
    fn is_leader(&self) -> bool;
}

/// Where the results of each cycle are reported (metrics).
pub trait Telemetry: Send + Sync {
    fn observe(&self, report: &CycleReport);
    fn leadership(&self, leader: bool);
}
