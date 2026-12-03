//! Vote resolution: derived from state on every read, never stored.
//!
//! For each proposal, each member's effective vote is resolved independently:
//! 1. a direct vote is used as-is (and ends traversal, even if that member
//!    also delegates);
//! 2. otherwise follow the member's delegation, if its target is a member;
//! 3. repeat until reaching someone who voted directly;
//! 4. a chain that ends without a vote, or revisits a member (a cycle,
//!    including delegating to oneself), leaves the original member with no
//!    effective vote.
//!
//! Every member contributes exactly one unit to exactly one of yes / no /
//! unresolved, so `yes + no + unresolved == eligible` always.

use crate::model::{Choice, ProposalId, Vk};
use crate::state::GroupState;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Outcome {
    /// Resolved to `choice`, cast directly by `voter` (who may be the member).
    Counted { choice: Choice, voter: Vk },
    /// The chain ended at someone who has not voted and does not delegate.
    NoVote,
    /// The chain revisited a member.
    Cycle,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Resolution {
    pub outcome: Outcome,
    /// The members visited, starting with the member themself. For a counted
    /// vote the last entry is the direct voter.
    pub path: Vec<Vk>,
}

#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Tally {
    pub yes: u32,
    pub no: u32,
    pub unresolved: u32,
    pub eligible: u32,
    pub per_member: BTreeMap<Vk, Resolution>,
    /// Effective voting weight of each direct voter: the number of members
    /// (themself included) whose vote resolves to them. Only direct voters appear.
    pub weight: BTreeMap<Vk, u32>,
}

/// The member a member's delegation points to, if it points to a member.
pub fn delegate_of(state: &GroupState, member: &Vk) -> Option<Vk> {
    state
        .delegations
        .get(member)
        .and_then(|d| d.target)
        .filter(|t| state.members.contains_key(t))
}

pub fn direct_vote(state: &GroupState, member: &Vk, proposal: &ProposalId) -> Option<Choice> {
    state
        .votes
        .get(&(*member, *proposal))
        .and_then(|v| v.choice)
}

pub fn resolve_member(state: &GroupState, proposal: &ProposalId, member: &Vk) -> Resolution {
    let mut path = vec![*member];
    let mut seen = BTreeSet::from([*member]);
    let mut cur = *member;
    loop {
        if let Some(choice) = direct_vote(state, &cur, proposal) {
            return Resolution {
                outcome: Outcome::Counted { choice, voter: cur },
                path,
            };
        }
        match delegate_of(state, &cur) {
            None => {
                return Resolution {
                    outcome: Outcome::NoVote,
                    path,
                }
            }
            Some(next) => {
                if !seen.insert(next) {
                    path.push(next);
                    return Resolution {
                        outcome: Outcome::Cycle,
                        path,
                    };
                }
                path.push(next);
                cur = next;
            }
        }
    }
}

pub fn tally(state: &GroupState, proposal: &ProposalId) -> Tally {
    let mut t = Tally::default();
    for m in state.members.keys() {
        let r = resolve_member(state, proposal, m);
        t.eligible += 1;
        match &r.outcome {
            Outcome::Counted { choice, voter } => {
                match choice {
                    Choice::Yes => t.yes += 1,
                    Choice::No => t.no += 1,
                }
                *t.weight.entry(*voter).or_default() += 1;
            }
            Outcome::NoVote | Outcome::Cycle => t.unresolved += 1,
        }
        t.per_member.insert(*m, r);
    }
    t
}
