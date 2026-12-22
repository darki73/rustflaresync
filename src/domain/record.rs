use std::fmt;

/// DNS record types this tool manages.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    serde::Deserialize,
    serde::Serialize,
    schemars::JsonSchema,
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

/// A name whose address records should follow the public address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesiredRecord {
    /// Who owns the records at the provider (written into the record comment).
    pub owner: String,
    pub zone: String,
    pub name: String,
    pub kinds: Vec<RecordKind>,
    pub create_if_missing: bool,
    /// Take over an existing record that carries no ownership marker.
    pub adopt: bool,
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
    pub comment: Option<String>,
}

const MARKER: &str = "managed-by: rustflaresync ";

/// The comment written into records this tool owns.
pub fn ownership_marker(owner: &str) -> String {
    format!("{MARKER}{owner}")
}

/// The owner recorded in a record comment, if any.
pub fn owner_of(comment: Option<&str>) -> Option<&str> {
    let c = comment?;
    let start = c.find(MARKER)? + MARKER.len();
    c[start..].split_whitespace().next()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_round_trip() {
        let m = ownership_marker("public-dns/networkit-ae");
        assert_eq!(owner_of(Some(&m)), Some("public-dns/networkit-ae"));
        assert_eq!(owner_of(Some("hand-made")), None);
        assert_eq!(owner_of(None), None);
    }
}
