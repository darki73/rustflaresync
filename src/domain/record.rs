use std::fmt;

/// DNS record types this tool manages.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Deserialize, serde::Serialize,
)]
pub enum RecordKind {
    A,
    #[allow(clippy::upper_case_acronyms)]
    AAAA,
}

impl RecordKind {
    pub fn as_str(self) -> &'static str {
        match self {
            RecordKind::A => "A",
            RecordKind::AAAA => "AAAA",
        }
    }
}

impl fmt::Display for RecordKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A record this tool is responsible for, as configured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedRecord {
    pub zone: String,
    pub name: String,
    pub kind: RecordKind,
}

/// A record as it currently exists at the DNS provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteRecord {
    pub id: String,
    pub name: String,
    pub kind: RecordKind,
    pub content: String,
    pub proxied: bool,
    pub ttl: u32,
}
