//! Agreeing on the public address from several independent observations.

use std::collections::BTreeMap;
use std::net::IpAddr;

/// Outcome of comparing what the address sources reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Consensus {
    /// At least `min_agree` sources reported this address and no other address got as many votes.
    Agreed(IpAddr),
    /// Too few sources answered to decide; nothing should be written.
    Unknown { answered: usize, required: usize },
    /// Sources answered with different addresses and none reached the quorum; nothing should be written.
    Disputed(Vec<(IpAddr, usize)>),
}

/// Decides the public address from source observations (`None` = the source failed).
///
/// An address is accepted only when it has at least `min_agree` votes and strictly more votes than any other
/// address, so a single wrong source can never cause a write.
pub fn consensus(observations: &[Option<IpAddr>], min_agree: usize) -> Consensus {
    let required = min_agree.max(1);
    let mut votes: BTreeMap<IpAddr, usize> = BTreeMap::new();
    for ip in observations.iter().flatten() {
        *votes.entry(*ip).or_default() += 1;
    }
    let answered: usize = votes.values().sum();
    if answered < required {
        return Consensus::Unknown { answered, required };
    }
    let mut ranked: Vec<(IpAddr, usize)> = votes.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let (best, count) = ranked[0];
    let runner_up = ranked.get(1).map_or(0, |r| r.1);
    if count >= required && count > runner_up {
        Consensus::Agreed(best)
    } else {
        Consensus::Disputed(ranked)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> Option<IpAddr> {
        Some(s.parse().unwrap())
    }

    #[test]
    fn agreeing_sources_win() {
        let c = consensus(&[ip("1.2.3.4"), ip("1.2.3.4"), None], 2);
        assert_eq!(c, Consensus::Agreed("1.2.3.4".parse().unwrap()));
    }

    #[test]
    fn one_wrong_source_is_outvoted() {
        let c = consensus(&[ip("1.2.3.4"), ip("9.9.9.9"), ip("1.2.3.4")], 2);
        assert_eq!(c, Consensus::Agreed("1.2.3.4".parse().unwrap()));
    }

    #[test]
    fn too_few_answers_is_unknown() {
        assert_eq!(
            consensus(&[ip("1.2.3.4"), None, None], 2),
            Consensus::Unknown {
                answered: 1,
                required: 2
            }
        );
        assert_eq!(
            consensus(&[], 2),
            Consensus::Unknown {
                answered: 0,
                required: 2
            }
        );
    }

    #[test]
    fn a_tie_is_disputed() {
        let c = consensus(&[ip("1.2.3.4"), ip("9.9.9.9")], 1);
        assert!(matches!(c, Consensus::Disputed(_)));
    }

    #[test]
    fn quorum_not_reached_is_disputed() {
        let c = consensus(&[ip("1.2.3.4"), ip("9.9.9.9"), ip("5.5.5.5")], 2);
        assert!(matches!(c, Consensus::Disputed(_)));
    }
}
