//! Building the signed records for each write command. Pure: given the state
//! the node returned and the caller's key, produce the delta to send and the
//! condition that proves the record landed.

use crate::keys::KeyFile;
use crate::lookup::{find_proposal, parse_delegate_target, VoteArg};
use ld_common::{
    next_seq, Choice, Delegation, GroupDelta, GroupParams, GroupState, JoinCode, MemberCert,
    Proposal, ProposalId, Vk, Vote, MAX_BODY, MAX_TITLE,
};

/// What must be true of a re-fetched state for the write to count as done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Confirm {
    Member(Vk),
    Proposal(ProposalId),
    /// This exact record is the one the group holds. A record that lost the
    /// merge (say to a newer one signed on another machine) does not count.
    Delegation(Box<Delegation>),
    Vote(Box<Vote>),
}

impl Confirm {
    pub fn holds(&self, s: &GroupState) -> bool {
        match self {
            Confirm::Member(vk) => s.members.contains_key(vk),
            Confirm::Proposal(id) => s.proposals.contains_key(id),
            Confirm::Delegation(d) => s.delegations.get(&d.delegator) == Some(d.as_ref()),
            Confirm::Vote(v) => s.votes.get(&(v.voter, v.proposal)) == Some(v.as_ref()),
        }
    }
}

#[derive(Debug)]
pub struct Write {
    pub delta: GroupDelta,
    pub confirm: Confirm,
    /// One line for the user once the write is confirmed.
    pub done: String,
}

fn require_member(state: &GroupState, key: &KeyFile) -> Result<(), String> {
    if state.is_member(&key.vk()) {
        Ok(())
    } else {
        Err(format!(
            "{} ({}) is not a member of this group yet. Send your join code ({}) to the group owner to be admitted.",
            key.name,
            key.vk().short(),
            key.join_code()
        ))
    }
}

pub fn admit(
    params: &GroupParams,
    state: &GroupState,
    owner: &KeyFile,
    code: &str,
) -> Result<Write, String> {
    if owner.vk() != params.owner {
        return Err(
            "only the group owner can admit members, and this key is not the owner's".into(),
        );
    }
    let jc = JoinCode::decode(code)?;
    if !jc.fits(params) {
        return Err(format!("this join code was made for a different group; ask {} for the code shown when joining this one", jc.name));
    }
    // Refuse any key that already has a certificate: a second cert for the same
    // key with another name would let whoever sent the code rename that member.
    if let Some(existing) = state.members.get(&jc.member) {
        return Err(format!(
            "that key is already a member, as {}",
            existing.name
        ));
    }
    let cert = MemberCert::create(params, &owner.key, jc.member, &jc.name);
    Ok(Write {
        delta: GroupState::delta_with_member(cert),
        confirm: Confirm::Member(jc.member),
        done: format!("admitted {} ({})", jc.name, jc.member.short()),
    })
}

pub fn delegate(
    params: &GroupParams,
    state: &GroupState,
    key: &KeyFile,
    target: &str,
    now_ms: u64,
) -> Result<Write, String> {
    require_member(state, key)?;
    let target = parse_delegate_target(state, target)?;
    let me = key.vk();
    let seq = next_seq(state.delegation_seq(&me), now_ms);
    let d = Delegation::create(params, &key.key, seq, target);
    let done = match target {
        Some(t) => format!("{} now delegates to {}", key.name, state.members[&t].name),
        None => format!("{} no longer delegates", key.name),
    };
    Ok(Write {
        confirm: Confirm::Delegation(Box::new(d.clone())),
        delta: state.delta_with_delegation(d),
        done,
    })
}

pub fn propose(
    params: &GroupParams,
    state: &GroupState,
    key: &KeyFile,
    title: &str,
    body: &str,
    now_ms: u64,
) -> Result<(Write, ProposalId), String> {
    require_member(state, key)?;
    if title.trim().is_empty() || title.len() > MAX_TITLE {
        return Err(format!("the title must be 1 to {MAX_TITLE} bytes"));
    }
    if body.len() > MAX_BODY {
        return Err(format!("the body must be at most {MAX_BODY} bytes"));
    }
    let p = Proposal::create(params, &key.key, now_ms, title, body);
    let id = p.id(params);
    Ok((
        Write {
            delta: state.delta_with_proposal(p),
            confirm: Confirm::Proposal(id),
            done: format!("proposal '{title}' created"),
        },
        id,
    ))
}

pub fn vote(
    params: &GroupParams,
    state: &GroupState,
    key: &KeyFile,
    proposal: &str,
    choice: VoteArg,
    now_ms: u64,
) -> Result<Write, String> {
    require_member(state, key)?;
    let id = find_proposal(state, proposal)?;
    let me = key.vk();
    let seq = next_seq(state.vote_seq(&me, &id), now_ms);
    let c = match choice {
        VoteArg::Yes => Some(Choice::Yes),
        VoteArg::No => Some(Choice::No),
        VoteArg::Withdraw => None,
    };
    let v = Vote::create(params, &key.key, id, seq, c);
    let what = match choice {
        VoteArg::Yes => "voted Yes on",
        VoteArg::No => "voted No on",
        VoteArg::Withdraw => "withdrew the vote on",
    };
    Ok(Write {
        confirm: Confirm::Vote(Box::new(v.clone())),
        delta: state.delta_with_vote(v),
        done: format!("{} {what} '{}'", key.name, state.proposals[&id].title),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lookup::find_proposal;
    use crate::lookup::testutil::*;
    use ld_common::tally;

    fn kf(n: u8, name: &str) -> KeyFile {
        KeyFile {
            name: name.into(),
            key: sk(n),
        }
    }

    /// Apply a write to a copy of the state the way the contract would.
    fn apply(p: &GroupParams, s: &GroupState, w: &Write) -> GroupState {
        let mut s2 = s.clone();
        let skipped = s2.apply_delta(p, &w.delta);
        assert_eq!(skipped, 0, "the contract skipped part of the delta");
        s2
    }

    #[test]
    fn admit_needs_the_owner_and_a_valid_code() {
        let p = params();
        let s = GroupState::create(&p, &sk(1), "G", "Carol");
        let joiner = kf(7, "Dave");
        let w = admit(&p, &s, &kf(1, "Carol"), &joiner.join_code()).unwrap();
        let s2 = apply(&p, &s, &w);
        assert!(w.confirm.holds(&s2));
        assert!(!w.confirm.holds(&s));
        assert!(admit(&p, &s, &kf(2, "Alice"), &joiner.join_code())
            .unwrap_err()
            .contains("owner"));
        assert!(admit(&p, &s, &kf(1, "Carol"), "garbage").is_err());
        assert!(admit(&p, &s2, &kf(1, "Carol"), &joiner.join_code())
            .unwrap_err()
            .contains("already"));
    }

    #[test]
    fn non_members_are_told_how_to_join() {
        let p = params();
        let s = state(false);
        let stranger = kf(99, "Zed");
        let e = delegate(&p, &s, &stranger, "Bob", 10).unwrap_err();
        assert!(e.contains("not a member") && e.contains("ldjoin1-"), "{e}");
        assert!(propose(&p, &s, &stranger, "t", "", 10).is_err());
        assert!(vote(&p, &s, &stranger, "Plant", VoteArg::Yes, 10).is_err());
    }

    #[test]
    fn delegate_then_revoke_moves_seq_forward() {
        let p = params();
        let s = state(false);
        let alice = kf(2, "Alice");
        let w1 = delegate(&p, &s, &alice, "bob", 100).unwrap();
        let s1 = apply(&p, &s, &w1);
        assert!(w1.confirm.holds(&s1));
        // a clock that went backwards still moves the counter forward
        let w2 = delegate(&p, &s1, &alice, "none", 50).unwrap();
        let s2 = apply(&p, &s1, &w2);
        assert!(w2.confirm.holds(&s2));
        assert_eq!(s2.delegations[&alice.vk()].target, None);
        assert!(w2.done.contains("no longer"));
        assert!(delegate(&p, &s, &alice, "nobody", 1).is_err());
    }

    #[test]
    fn propose_vote_and_withdraw() {
        let p = params();
        let s = state(false);
        let bob = kf(3, "Bob");
        let (w, id) = propose(&p, &s, &bob, "Buy a bench", "oak", 5000).unwrap();
        let s1 = apply(&p, &s, &w);
        assert!(w.confirm.holds(&s1));
        assert!(propose(&p, &s, &bob, &"x".repeat(MAX_TITLE + 1), "", 1).is_err());

        let w = vote(&p, &s1, &bob, "buy a", VoteArg::Yes, 6000).unwrap();
        let s2 = apply(&p, &s1, &w);
        assert!(w.confirm.holds(&s2));
        assert_eq!(tally(&s2, &id).yes, 1);

        let w = vote(&p, &s2, &bob, &id.to_base58(), VoteArg::Withdraw, 6001).unwrap();
        let s3 = apply(&p, &s2, &w);
        assert!(w.confirm.holds(&s3));
        assert_eq!(tally(&s3, &id).yes, 0);
        assert!(w.done.contains("withdrew"));
    }

    #[test]
    fn a_vote_that_lost_the_merge_is_not_confirmed() {
        let p = params();
        let s = state(false);
        let bob = kf(3, "Bob");
        let id = find_proposal(&s, "Repair").unwrap();
        // Bob votes Yes on another machine whose clock is far ahead.
        let ahead = vote(&p, &s, &bob, "Repair", VoteArg::Yes, 1_000_000).unwrap();
        let held = apply(&p, &s, &ahead);
        // This machine has not seen it yet and votes No with a smaller counter.
        let behind = vote(&p, &s, &bob, "Repair", VoteArg::No, 2_000).unwrap();
        let mut merged = held.clone();
        merged.apply_delta(&p, &behind.delta);
        assert_eq!(tally(&merged, &id).yes, 1, "the newer Yes wins the merge");
        assert!(
            !behind.confirm.holds(&merged),
            "the lost No must not be reported as cast"
        );
    }
}
