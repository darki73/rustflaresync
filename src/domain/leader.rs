//! Lease-based leader election decisions (the Kubernetes `coordination.k8s.io/v1` Lease model).

/// The parts of a Lease that matter for the decision. Times are seconds since the Unix epoch.
#[derive(Debug, Clone, PartialEq)]
pub struct LeaseView {
    pub holder: Option<String>,
    pub renewed_at: Option<f64>,
    pub duration_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeaseAction {
    /// No lease exists yet: create it with this candidate as holder.
    Create,
    /// This candidate holds the lease: renew it.
    Renew,
    /// The lease is free or expired: take it over.
    TakeOver { previous: Option<String> },
    /// Another candidate holds a valid lease.
    Follow { holder: String },
}

pub fn decide(lease: Option<&LeaseView>, me: &str, now: f64) -> LeaseAction {
    let Some(lease) = lease else {
        return LeaseAction::Create;
    };
    match lease.holder.as_deref().filter(|h| !h.is_empty()) {
        Some(h) if h == me => LeaseAction::Renew,
        Some(h) => {
            let expired = lease
                .renewed_at
                .is_none_or(|t| now > t + lease.duration_secs as f64);
            if expired {
                LeaseAction::TakeOver {
                    previous: Some(h.to_string()),
                }
            } else {
                LeaseAction::Follow {
                    holder: h.to_string(),
                }
            }
        }
        None => LeaseAction::TakeOver { previous: None },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lease(holder: Option<&str>, renewed_at: Option<f64>) -> LeaseView {
        LeaseView {
            holder: holder.map(str::to_string),
            renewed_at,
            duration_secs: 15,
        }
    }

    #[test]
    fn no_lease_is_created() {
        assert_eq!(decide(None, "a", 100.0), LeaseAction::Create);
    }

    #[test]
    fn own_lease_is_renewed() {
        assert_eq!(
            decide(Some(&lease(Some("a"), Some(90.0))), "a", 100.0),
            LeaseAction::Renew
        );
    }

    #[test]
    fn valid_foreign_lease_is_followed() {
        assert_eq!(
            decide(Some(&lease(Some("b"), Some(90.0))), "a", 100.0),
            LeaseAction::Follow { holder: "b".into() }
        );
    }

    #[test]
    fn expired_foreign_lease_is_taken_over() {
        assert_eq!(
            decide(Some(&lease(Some("b"), Some(80.0))), "a", 100.0),
            LeaseAction::TakeOver {
                previous: Some("b".into())
            }
        );
    }

    #[test]
    fn released_lease_is_taken_over() {
        assert_eq!(
            decide(Some(&lease(None, Some(99.0))), "a", 100.0),
            LeaseAction::TakeOver { previous: None }
        );
        assert_eq!(
            decide(Some(&lease(Some(""), Some(99.0))), "a", 100.0),
            LeaseAction::TakeOver { previous: None }
        );
    }
}
