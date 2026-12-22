//! Checks, before watching, that the operator may do everything it needs in the watched namespace.

use k8s_openapi::api::authorization::v1::{
    ResourceAttributes, SelfSubjectAccessReview, SelfSubjectAccessReviewSpec,
};
use kube::api::PostParams;
use kube::{Api, Client};

use super::crd::GROUP;

/// (API group, resource, verb) the controller uses in a namespace holding DynamicRecords.
pub const REQUIRED: &[(&str, &str, &str)] = &[
    (GROUP, "dynamicrecords", "list"),
    (GROUP, "dynamicrecords", "watch"),
    (GROUP, "dynamicrecords", "patch"),
    (GROUP, "dynamicrecords/status", "patch"),
    (GROUP, "dynamicrecords/finalizers", "update"),
    ("events.k8s.io", "events", "create"),
];

/// The required permissions this identity does not have in `namespace` (`None` = cluster-wide).
pub async fn missing(client: &Client, namespace: Option<&str>) -> Result<Vec<String>, kube::Error> {
    let api: Api<SelfSubjectAccessReview> = Api::all(client.clone());
    let mut out = Vec::new();
    for &(group, resource, verb) in REQUIRED {
        let (res, sub) = match resource.split_once('/') {
            Some((r, s)) => (r, Some(s.to_string())),
            None => (resource, None),
        };
        let review = SelfSubjectAccessReview {
            spec: SelfSubjectAccessReviewSpec {
                resource_attributes: Some(ResourceAttributes {
                    group: Some(group.to_string()),
                    resource: Some(res.to_string()),
                    subresource: sub,
                    verb: Some(verb.to_string()),
                    namespace: namespace.map(str::to_string),
                    ..Default::default()
                }),
                ..Default::default()
            },
            ..Default::default()
        };
        let result = api.create(&PostParams::default(), &review).await?;
        if !result.status.is_some_and(|s| s.allowed) {
            out.push(format!("{verb} {resource}"));
        }
    }
    Ok(out)
}

/// The operator-facing explanation for missing permissions.
pub fn explain(namespace: Option<&str>, missing: &[String]) -> String {
    match namespace {
        Some(ns) => format!(
            "cannot manage DynamicRecords in namespace {ns}: missing {}. Bind the ClusterRole rustflaresync-records to this operator's ServiceAccount with a RoleBinding in {ns}",
            missing.join(", ")
        ),
        None => format!(
            "cannot manage DynamicRecords cluster-wide: missing {}. Bind the ClusterRole rustflaresync-records with a ClusterRoleBinding",
            missing.join(", ")
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explanation_names_the_fix() {
        let m = explain(
            Some("public-dns"),
            &["list dynamicrecords".into(), "watch dynamicrecords".into()],
        );
        assert!(m.contains("namespace public-dns"));
        assert!(m.contains("list dynamicrecords, watch dynamicrecords"));
        assert!(m.contains("RoleBinding in public-dns"));
    }

    #[test]
    fn required_matches_the_released_cluster_role() {
        let rbac = include_str!("../../../deploy/rbac.yaml");
        for (_, resource, verb) in REQUIRED {
            let block = rbac
                .split("resources: [")
                .find(|b| b.starts_with(&format!("{resource}]")))
                .unwrap_or_else(|| panic!("{resource} not in deploy/rbac.yaml"));
            let verbs = block
                .split("verbs: [")
                .nth(1)
                .and_then(|v| v.split(']').next())
                .unwrap_or_default();
            assert!(
                verbs.split(',').any(|v| v.trim() == *verb),
                "deploy/rbac.yaml does not grant {verb} {resource}"
            );
        }
    }
}
