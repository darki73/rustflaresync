//! Configuration file (TOML).

use std::path::Path;
use std::time::Duration;

use serde::Deserialize;

use crate::domain::record::{DesiredRecord, RecordKind};

pub const DEFAULT_IPV4_SOURCES: &[&str] = &[
    "https://api.ipify.org",
    "https://ipv4.icanhazip.com",
    "https://1.1.1.1/cdn-cgi/trace",
];
pub const DEFAULT_IPV6_SOURCES: &[&str] = &[
    "https://api6.ipify.org",
    "https://ipv6.icanhazip.com",
    "https://[2606:4700:4700::1111]/cdn-cgi/trace",
];

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// How often every record is reconciled even without changes (drift correction).
    #[serde(default = "default_interval", with = "duration")]
    pub interval: Duration,
    /// How often the address sources are asked.
    #[serde(default = "default_address_interval", with = "duration")]
    pub address_interval: Duration,
    #[serde(default)]
    pub dry_run: bool,
    /// Create managed records that do not exist (file records; objects set it per record).
    #[serde(default)]
    pub create_missing: bool,
    #[serde(default = "default_min_agree")]
    pub min_agree: usize,
    pub cloudflare: CloudflareConfig,
    /// Records from this file (standalone use). In Kubernetes, records are `DynamicRecord` objects instead.
    #[serde(default)]
    pub records: Vec<RecordConfig>,
    /// Watch `DynamicRecord` objects (operator mode).
    pub kubernetes: Option<KubernetesConfig>,
    #[serde(default)]
    pub sources: SourcesConfig,
    pub leader_election: Option<LeaderElectionConfig>,
    #[serde(default)]
    pub metrics: MetricsConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloudflareConfig {
    /// File holding a Cloudflare API token (scope: Zone - DNS - Edit, plus Zone - Read, on the managed zones).
    pub token_file: Option<String>,
    /// Environment variable holding the token when no file is given.
    #[serde(default = "default_token_env")]
    pub token_env: String,
    #[serde(default = "default_api_base")]
    pub api_base: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordConfig {
    pub zone: String,
    pub name: String,
    #[serde(default = "default_types")]
    pub types: Vec<RecordKind>,
    /// Take over an existing record that carries no ownership marker.
    #[serde(default)]
    pub adopt: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KubernetesConfig {
    /// Namespace to watch; default: the namespace this instance runs in.
    pub namespace: Option<String>,
    /// Watch every namespace (needs cluster-wide permissions).
    #[serde(default)]
    pub all_namespaces: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourcesConfig {
    #[serde(default = "default_ipv4")]
    pub ipv4: Vec<String>,
    #[serde(default = "default_ipv6")]
    pub ipv6: Vec<String>,
    #[serde(default = "default_timeout", with = "duration")]
    pub timeout: Duration,
}

impl Default for SourcesConfig {
    fn default() -> Self {
        Self {
            ipv4: default_ipv4(),
            ipv6: default_ipv6(),
            timeout: default_timeout(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeaderElectionConfig {
    /// Namespace of the Lease; default: the namespace this instance runs in.
    pub namespace: Option<String>,
    #[serde(default = "default_lease_name")]
    pub lease_name: String,
    /// Environment variable with this instance's identity (the pod name).
    #[serde(default = "default_identity_env")]
    pub identity_env: String,
    #[serde(default = "default_lease_duration", with = "duration")]
    pub lease_duration: Duration,
    #[serde(default = "default_renew_interval", with = "duration")]
    pub renew_interval: Duration,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetricsConfig {
    #[serde(default = "default_listen")]
    pub listen: String,
}

impl Default for MetricsConfig {
    fn default() -> Self {
        Self {
            listen: default_listen(),
        }
    }
}

fn default_interval() -> Duration {
    Duration::from_secs(600)
}
fn default_address_interval() -> Duration {
    Duration::from_secs(60)
}
fn default_min_agree() -> usize {
    2
}
fn default_token_env() -> String {
    "CLOUDFLARE_API_TOKEN".into()
}
fn default_api_base() -> String {
    "https://api.cloudflare.com/client/v4".into()
}
fn default_types() -> Vec<RecordKind> {
    vec![RecordKind::A]
}
fn default_ipv4() -> Vec<String> {
    DEFAULT_IPV4_SOURCES.iter().map(|s| s.to_string()).collect()
}
fn default_ipv6() -> Vec<String> {
    DEFAULT_IPV6_SOURCES.iter().map(|s| s.to_string()).collect()
}
fn default_timeout() -> Duration {
    Duration::from_secs(10)
}
fn default_lease_name() -> String {
    "rustflaresync".into()
}
fn default_identity_env() -> String {
    "POD_NAME".into()
}
fn default_lease_duration() -> Duration {
    Duration::from_secs(15)
}
fn default_renew_interval() -> Duration {
    Duration::from_secs(5)
}
fn default_listen() -> String {
    "0.0.0.0:9090".into()
}

/// `"5m"`, `"30s"`, ... via humantime.
mod duration {
    use std::time::Duration;

    use serde::{Deserialize, Deserializer};

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Duration, D::Error> {
        let s = String::deserialize(d)?;
        humantime::parse_duration(&s).map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read {0}: {1}")]
    Read(String, std::io::Error),
    #[error("invalid configuration: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("invalid configuration: {0}")]
    Invalid(String),
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| ConfigError::Read(path.display().to_string(), e))?;
        Self::parse(&text)
    }

    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let c: Config = toml::from_str(text)?;
        c.validate()?;
        Ok(c)
    }

    fn validate(&self) -> Result<(), ConfigError> {
        if self.records.is_empty() && self.kubernetes.is_none() {
            return Err(ConfigError::Invalid(
                "no records: add [[records]] or a [kubernetes] section".into(),
            ));
        }
        if !self.records.is_empty() && self.kubernetes.is_some() {
            return Err(ConfigError::Invalid(
                "use either [[records]] or [kubernetes], not both".into(),
            ));
        }
        if self.min_agree == 0 {
            return Err(ConfigError::Invalid("min_agree must be at least 1".into()));
        }
        if self.sources.ipv4.len() < self.min_agree {
            return Err(ConfigError::Invalid(format!(
                "{} IPv4 sources can never reach min_agree = {}",
                self.sources.ipv4.len(),
                self.min_agree
            )));
        }
        for r in &self.records {
            let zone = r.zone.trim_end_matches('.');
            let name = r.name.trim_end_matches('.');
            if !(name == zone || name.ends_with(&format!(".{zone}"))) {
                return Err(ConfigError::Invalid(format!(
                    "record {name} is not inside zone {zone}"
                )));
            }
            if r.types.is_empty() {
                return Err(ConfigError::Invalid(format!("record {name}: no types")));
            }
        }
        if let Some(le) = &self.leader_election
            && le.renew_interval >= le.lease_duration
        {
            return Err(ConfigError::Invalid(
                "leader_election.renew_interval must be shorter than lease_duration".into(),
            ));
        }
        Ok(())
    }

    /// Records from the file, owned as `config/<name>`.
    pub fn desired_records(&self) -> Vec<DesiredRecord> {
        self.records
            .iter()
            .map(|r| {
                let name = r.name.trim_end_matches('.').to_string();
                DesiredRecord {
                    owner: format!("config/{name}"),
                    zone: r.zone.trim_end_matches('.').to_string(),
                    name,
                    kinds: r.types.clone(),
                    create_if_missing: self.create_missing,
                    adopt: r.adopt,
                }
            })
            .collect()
    }

    pub fn wants_ipv6(&self) -> bool {
        self.kubernetes.is_some()
            || self
                .records
                .iter()
                .any(|r| r.types.contains(&RecordKind::AAAA))
    }

    /// The API token from the configured file or environment variable (never logged).
    pub fn api_token(&self) -> Result<String, ConfigError> {
        let token = match &self.cloudflare.token_file {
            Some(f) => std::fs::read_to_string(f).map_err(|e| ConfigError::Read(f.clone(), e))?,
            None => std::env::var(&self.cloudflare.token_env).map_err(|_| {
                ConfigError::Invalid(format!(
                    "no token: set cloudflare.token_file or {}",
                    self.cloudflare.token_env
                ))
            })?,
        };
        let token = token.trim().to_string();
        if token.is_empty() {
            return Err(ConfigError::Invalid(
                "the Cloudflare API token is empty".into(),
            ));
        }
        Ok(token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINIMAL: &str = r#"
        [cloudflare]
        token_file = "/run/secrets/token"

        [[records]]
        zone = "example.com"
        name = "example.com"
        types = ["A", "AAAA"]

        [[records]]
        zone = "example.com"
        name = "www.example.com"
    "#;

    #[test]
    fn minimal_config_gets_safe_defaults() {
        let c = Config::parse(MINIMAL).unwrap();
        assert_eq!(c.interval, Duration::from_secs(600));
        assert_eq!(c.address_interval, Duration::from_secs(60));
        assert_eq!(c.min_agree, 2);
        assert!(!c.create_missing && !c.dry_run);
        assert_eq!(c.sources.ipv4.len(), 3);
        assert!(c.leader_election.is_none());
        let d = c.desired_records();
        assert_eq!(d.len(), 2);
        assert_eq!(d[0].owner, "config/example.com");
        assert_eq!(d[0].kinds, vec![RecordKind::A, RecordKind::AAAA]);
        assert_eq!(d[1].kinds, vec![RecordKind::A]);
        assert!(!d[0].adopt);
    }

    #[test]
    fn record_outside_its_zone_is_rejected() {
        let bad = MINIMAL.replace("name = \"www.example.com\"", "name = \"www.example.org\"");
        assert!(
            Config::parse(&bad)
                .unwrap_err()
                .to_string()
                .contains("not inside zone")
        );
    }

    #[test]
    fn unknown_keys_are_rejected() {
        assert!(Config::parse(&format!("intervall = \"5m\"\n{MINIMAL}")).is_err());
    }

    #[test]
    fn quorum_must_be_reachable() {
        assert!(
            Config::parse(&format!("min_agree = 4\n{MINIMAL}"))
                .unwrap_err()
                .to_string()
                .contains("can never reach")
        );
    }

    #[test]
    fn kubernetes_mode_needs_no_file_records() {
        let c = Config::parse("[cloudflare]\ntoken_file = \"/t\"\n[kubernetes]\n").unwrap();
        assert!(c.kubernetes.is_some() && c.records.is_empty());
        assert!(
            Config::parse(&format!("{MINIMAL}\n[kubernetes]\n"))
                .unwrap_err()
                .to_string()
                .contains("not both")
        );
        assert!(
            Config::parse("[cloudflare]\ntoken_file = \"/t\"\n")
                .unwrap_err()
                .to_string()
                .contains("no records")
        );
    }

    #[test]
    fn durations_are_human_readable() {
        let c = Config::parse(&format!(
            "interval = \"90s\"\n{MINIMAL}\n[leader_election]\nlease_duration = \"20s\"\n"
        ))
        .unwrap();
        assert_eq!(c.interval, Duration::from_secs(90));
        assert_eq!(
            c.leader_election.unwrap().lease_duration,
            Duration::from_secs(20)
        );
    }
}
