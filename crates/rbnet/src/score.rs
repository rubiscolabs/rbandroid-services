//! `FullScore` policies and `NetworkRanker.getBestNetworkByPolicy`
//! (service/.../connectivity/{FullScore,NetworkRanker}.java).
//!
//! Android >= 12 ranks networks by a *set of policy bits*, not by an integer; the legacy int is
//! only kept for telemetry. `POLICY_YIELD_TO_BAD_WIFI` is not modelled (it only matters with a
//! cellular network next to wifi, and the config default is "avoid bad wifi").

use crate::caps::NetworkCapabilities;
use crate::consts::*;

/// The policy flags ConnectivityService computes for a network (FullScore.mPolicies).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FullScore {
    pub is_validated: bool,
    pub ever_validated: bool,
    pub is_vpn: bool,
    pub ever_user_selected: bool,
    pub accept_unvalidated: bool,
    pub avoided_when_unvalidated: bool,
    pub is_unmetered: bool,
    pub is_invincible: bool,
    pub ever_evaluated: bool,
    pub is_destroyed: bool,
    // Agent managed (NetworkScore.java POLICY_*):
    pub transport_primary: bool,
    pub exiting: bool,
    pub vcn: bool,
}

/// What the ranker needs from a candidate.
#[derive(Debug, Clone)]
pub struct Rankable<'a> {
    pub id: i32,
    pub score: &'a FullScore,
    pub caps: &'a NetworkCapabilities,
}

/// `PREFERRED_TRANSPORTS_ORDER` (NetworkRanker.java:123).
const PREFERRED_TRANSPORTS_ORDER: [u32; 4] =
    [TRANSPORT_ETHERNET, TRANSPORT_WIFI, TRANSPORT_BLUETOOTH, TRANSPORT_CELLULAR];

fn partition<'a>(
    src: &[Rankable<'a>],
    test: impl Fn(&Rankable<'a>) -> bool,
) -> (Vec<Rankable<'a>>, Vec<Rankable<'a>>) {
    let mut accepted = Vec::new();
    let mut rejected = Vec::new();
    for c in src {
        if test(c) {
            accepted.push(c.clone());
        } else {
            rejected.push(c.clone());
        }
    }
    (accepted, rejected)
}

/// `NetworkRanker.getBestNetworkByPolicy`. `candidates` must be non empty.
/// Returns the id of the best one.
pub fn get_best_network_by_policy(candidates: &[Rankable<'_>], current_satisfier: Option<i32>) -> Option<i32> {
    if candidates.is_empty() {
        return None;
    }
    let mut cands: Vec<Rankable<'_>> = candidates.to_vec();

    // Each step: partition; one accepted => winner; both non empty => keep the accepted.
    macro_rules! step {
        ($test:expr) => {{
            let (acc, rej) = partition(&cands, $test);
            if acc.len() == 1 {
                return Some(acc[0].id);
            }
            if !acc.is_empty() && !rej.is_empty() {
                cands = acc;
            }
        }};
    }

    // If a network is invincible, use it.
    step!(|n| n.score.is_invincible);
    // If there is a connected VPN, use it.
    step!(|n| n.score.is_vpn);
    // Selected & accept-unvalidated.
    step!(|n| n.score.ever_user_selected && n.score.accept_unvalidated);
    // If any network is validated (or accepted unvalidated), do not choose one that is not.
    // (In NetworkRanker the yield-to-bad-wifi step sits between this partition and the
    // single-candidate return; it is a no-op without POLICY_YIELD_TO_BAD_WIFI.)
    step!(|n| n.score.is_validated || n.score.accept_unvalidated);
    // If any network is not exiting, do not choose one that is.
    step!(|n| !n.score.exiting);
    // Primary-for-its-transport networks beat non-primary ones with the same transports.
    {
        let (acc, mut rej) = partition(&cands, |n| n.score.transport_primary);
        if !acc.is_empty() {
            for p in &acc {
                let t = p.caps.transport_list();
                rej.retain(|n| n.caps.transport_list() != t);
            }
            let mut next = acc;
            next.extend(rej);
            cands = next;
        }
    }
    if cands.len() == 1 {
        return Some(cands[0].id);
    }
    // Best transport.
    for t in PREFERRED_TRANSPORTS_ORDER {
        let (acc, rej) = partition(&cands, |n| n.caps.has_transport(t));
        if acc.len() == 1 {
            return Some(acc[0].id);
        }
        if !acc.is_empty() && !rej.is_empty() {
            cands = acc;
            break;
        }
    }
    // VCN beats the equivalent physical network.
    step!(|n| n.score.vcn);
    // A destroyed network loses against an equivalent one.
    step!(|n| !n.score.is_destroyed);
    // Keep the previous satisfier if it is still among the candidates.
    if let Some(cur) = current_satisfier {
        if cands.iter().any(|c| c.id == cur) {
            return Some(cur);
        }
    }
    Some(cands[0].id)
}

/// `NetworkRanker.getBestNetwork`: candidates are the networks that satisfy the request.
pub fn get_best_network(candidates: &[Rankable<'_>], current_satisfier: Option<i32>) -> Option<i32> {
    match candidates.len() {
        0 => None,
        1 => Some(candidates[0].id),
        _ => get_best_network_by_policy(candidates, current_satisfier),
    }
}
