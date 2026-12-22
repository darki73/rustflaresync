//! The `DynamicRecord` custom resource.

use kube::{CustomResource, KubeSchema};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::domain::record::{DesiredRecord, RecordKind};

pub const GROUP: &str = "rustflaresync.darki73.github.io";

/// What happens at the DNS provider when the object is deleted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub enum DeletionPolicy {
    /// Leave the records in place (default).
    #[default]
    Retain,
    /// Delete the records this object owns.
    Delete,
}

/// A DNS name whose A/AAAA records follow the current public address.
#[derive(CustomResource, KubeSchema, Debug, Clone, PartialEq, Deserialize, Serialize)]
#[kube(
    group = "rustflaresync.darki73.github.io",
    version = "v1alpha1",
    kind = "DynamicRecord",
    namespaced,
    status = "DynamicRecordStatus",
    shortname = "dynrec",
    category = "dns",
    printcolumn = r#"{"name":"Record","type":"string","jsonPath":".spec.name"}"#,
    printcolumn = r#"{"name":"Types","type":"string","jsonPath":".spec.types"}"#,
    printcolumn = r#"{"name":"Address","type":"string","jsonPath":".status.address"}"#,
    printcolumn = r#"{"name":"Ready","type":"string","jsonPath":".status.conditions[?(@.type==\"Ready\")].status"}"#,
    printcolumn = r#"{"name":"Reason","type":"string","jsonPath":".status.conditions[?(@.type==\"Ready\")].reason"}"#,
    printcolumn = r#"{"name":"Synced","type":"date","jsonPath":".status.lastSyncTime"}"#,
    printcolumn = r#"{"name":"Changed","type":"date","jsonPath":".status.lastChangeTime"}"#
)]
#[x_kube(validation = Rule::new("self.name == self.zone || self.name.endsWith('.' + self.zone)").message("name must be the zone itself or a name inside the zone"))]
#[serde(rename_all = "camelCase")]
pub struct DynamicRecordSpec {
    /// The Cloudflare zone, e.g. `example.com`.
    pub zone: String,
    /// The record name: the zone itself or a name inside it, e.g. `www.example.com`.
    pub name: String,
    /// Record types to keep on the public address.
    #[serde(default = "default_types")]
    #[schemars(length(min = 1))]
    pub types: Vec<RecordKind>,
    /// Create the records when they do not exist.
    #[serde(default)]
    pub create_if_missing: bool,
    /// Take over existing records that carry no ownership marker.
    #[serde(default)]
    pub adopt: bool,
    /// What happens to the records when this object is deleted.
    #[serde(default)]
    pub deletion_policy: DeletionPolicy,
}

fn default_types() -> Vec<RecordKind> {
    vec![RecordKind::A]
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DynamicRecordStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_generation: Option<i64>,
    #[serde(default)]
    pub conditions: Vec<Condition>,
    /// The addresses the records point to, e.g. `A=203.0.113.7`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    /// Per record type: what was found and done.
    #[serde(default)]
    pub records: Vec<RecordTypeStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sync_time: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_change_time: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RecordTypeStatus {
    #[serde(rename = "type")]
    pub kind: RecordKind,
    /// InSync, Changed, Created, Adopted, AddressUnknown, Missing, Ambiguous or NotOwned.
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// A standard Kubernetes-style condition.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Condition {
    #[serde(rename = "type")]
    pub type_: String,
    /// "True", "False" or "Unknown".
    pub status: String,
    pub reason: String,
    pub message: String,
    pub last_transition_time: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_generation: Option<i64>,
}

impl DynamicRecord {
    /// `<namespace>/<name>`: the owner written into the provider's records.
    pub fn key(&self) -> String {
        format!(
            "{}/{}",
            self.metadata.namespace.as_deref().unwrap_or_default(),
            self.metadata.name.as_deref().unwrap_or_default()
        )
    }

    pub fn desired(&self) -> DesiredRecord {
        let mut kinds = self.spec.types.clone();
        kinds.sort();
        kinds.dedup();
        DesiredRecord {
            owner: self.key(),
            zone: self.spec.zone.trim_end_matches('.').to_ascii_lowercase(),
            name: self.spec.name.trim_end_matches('.').to_ascii_lowercase(),
            kinds,
            create_if_missing: self.spec.create_if_missing,
            adopt: self.spec.adopt,
        }
    }
}

#[cfg(test)]
mod tests {
    use kube::CustomResourceExt;

    use super::*;

    #[test]
    fn crd_has_validation_and_columns() {
        let crd = serde_json::to_value(DynamicRecord::crd()).unwrap();
        let text = crd.to_string();
        assert_eq!(crd["spec"]["group"], GROUP);
        assert!(text.contains("x-kubernetes-validations"), "{text}");
        assert!(text.contains("self.name.endsWith('.' + self.zone)"));
        assert!(text.contains(r#""name":"Ready""#));
        assert_eq!(crd["spec"]["scope"], "Namespaced");
    }

    #[test]
    fn desired_record_from_object() {
        let mut r = DynamicRecord::new(
            "apex",
            DynamicRecordSpec {
                zone: "Example.com.".into(),
                name: "Example.com".into(),
                types: vec![RecordKind::AAAA, RecordKind::A, RecordKind::A],
                create_if_missing: false,
                adopt: true,
                deletion_policy: DeletionPolicy::Retain,
            },
        );
        r.metadata.namespace = Some("public-dns".into());
        let d = r.desired();
        assert_eq!(d.owner, "public-dns/apex");
        assert_eq!(d.zone, "example.com");
        assert_eq!(d.kinds, vec![RecordKind::A, RecordKind::AAAA]);
        assert!(d.adopt);
    }
}
