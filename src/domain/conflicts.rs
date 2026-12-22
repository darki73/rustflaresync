//! Two desired records must not claim the same name and type.

use std::collections::BTreeMap;

use super::record::RecordKind;

#[derive(Debug, Clone)]
pub struct Claim {
    pub key: String,
    pub name: String,
    pub kinds: Vec<RecordKind>,
    /// Ordering for "first come": creation time in seconds, earlier wins.
    pub created: i64,
}

/// Losers of every conflict, mapped to the claim that wins. The earliest claim wins; ties go to the smaller key.
pub fn losers(claims: &[Claim]) -> BTreeMap<String, String> {
    let mut sorted: Vec<&Claim> = claims.iter().collect();
    sorted.sort_by(|a, b| a.created.cmp(&b.created).then(a.key.cmp(&b.key)));
    let mut owner: BTreeMap<(String, RecordKind), String> = BTreeMap::new();
    let mut out = BTreeMap::new();
    for c in sorted {
        let taken = c
            .kinds
            .iter()
            .find_map(|k| owner.get(&(c.name.to_ascii_lowercase(), *k)).cloned());
        match taken {
            Some(winner) => {
                out.insert(c.key.clone(), winner);
            }
            None => {
                for k in &c.kinds {
                    owner.insert((c.name.to_ascii_lowercase(), *k), c.key.clone());
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claim(key: &str, name: &str, kinds: &[RecordKind], created: i64) -> Claim {
        Claim {
            key: key.into(),
            name: name.into(),
            kinds: kinds.to_vec(),
            created,
        }
    }

    #[test]
    fn earliest_claim_wins() {
        let l = losers(&[
            claim("b", "example.com", &[RecordKind::A], 20),
            claim("a", "example.com", &[RecordKind::A], 10),
        ]);
        assert_eq!(l.get("b").map(String::as_str), Some("a"));
        assert!(!l.contains_key("a"));
    }

    #[test]
    fn different_types_do_not_conflict() {
        assert!(
            losers(&[
                claim("a", "example.com", &[RecordKind::A], 1),
                claim("b", "example.com", &[RecordKind::AAAA], 2)
            ])
            .is_empty()
        );
    }

    #[test]
    fn names_compare_case_insensitively() {
        assert_eq!(
            losers(&[
                claim("a", "Example.com", &[RecordKind::A], 1),
                claim("b", "example.com", &[RecordKind::A], 2)
            ])
            .len(),
            1
        );
    }
}
