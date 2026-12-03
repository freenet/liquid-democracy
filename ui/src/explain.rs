//! Plain-language sentences about a proposal and the user's vote. Pure
//! functions over `ld_common` results, so the wording is unit tested and the
//! numbers always agree with `tally`.

use ld_common::resolve::{delegate_of, direct_vote, resolve_member};
use ld_common::{tally, Choice, GroupState, Outcome, ProposalId, Tally, Vk};

pub fn choice_word(c: Choice) -> &'static str {
    match c {
        Choice::Yes => "Yes",
        Choice::No => "No",
    }
}

pub fn member_name(state: &GroupState, vk: &Vk) -> String {
    state
        .members
        .get(vk)
        .map(|c| c.name.clone())
        .unwrap_or_else(|| vk.short())
}

/// Display name that stays unambiguous: when another member has the same
/// name (ignoring case), a short key follows it.
pub fn member_label(state: &GroupState, vk: &Vk) -> String {
    let name = member_name(state, vk);
    let clash = state
        .members
        .values()
        .any(|c| c.member != *vk && c.name.to_lowercase() == name.to_lowercase());
    if clash {
        format!("{name} (key {})", vk.short())
    } else {
        name
    }
}

/// True if some member already has this name (ignoring case).
pub fn name_in_use(state: &GroupState, name: &str) -> bool {
    state
        .members
        .values()
        .any(|c| c.name.to_lowercase() == name.to_lowercase())
}

/// "Yes 3 · No 1 · Not counted 0 · 4 members"
pub fn result_line(t: &Tally) -> String {
    format!(
        "Yes {} \u{b7} No {} \u{b7} Not counted {} \u{b7} {} member{}",
        t.yes,
        t.no,
        t.unresolved,
        t.eligible,
        if t.eligible == 1 { "" } else { "s" }
    )
}

/// Hint for the "Not counted" label.
pub const NOT_COUNTED_HINT: &str = "Not counted: no vote yet, or a loop";

/// "Alice", "Alice and Bob", "Alice, Bob and Carol".
fn join_and(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [a] => a.clone(),
        [rest @ .., last] => format!("{} and {}", rest.join(", "), last),
    }
}

/// Members whose vote was counted through `voter` (not `voter` themself), by name.
fn supporters(state: &GroupState, t: &Tally, voter: &Vk) -> Vec<Vk> {
    let mut v: Vec<(String, Vk)> = t
        .per_member
        .iter()
        .filter(|(m, r)| {
            *m != voter && matches!(&r.outcome, Outcome::Counted { voter: x, .. } if x == voter)
        })
        .map(|(m, _)| (member_name(state, m).to_lowercase(), *m))
        .collect();
    v.sort();
    v.into_iter().map(|(_, m)| m).collect()
}

/// `delegate_of`, except that a delegation to oneself is no representative.
pub fn representative_of(state: &GroupState, me: &Vk) -> Option<Vk> {
    delegate_of(state, me).filter(|d| d != me)
}

/// One sentence (or two) on where `me`'s vote goes for this proposal.
pub fn vote_sentence(state: &GroupState, proposal: &ProposalId, me: &Vk) -> String {
    if let Some(choice) = direct_vote(state, me, proposal) {
        let mut s = format!("You voted {} yourself.", choice_word(choice));
        let t = tally(state, proposal);
        let others = supporters(state, &t, me);
        if !others.is_empty() {
            let mut who = vec!["yours".to_string()];
            who.extend(
                others
                    .iter()
                    .map(|o| format!("{}'s", member_name(state, o))),
            );
            s.push_str(&format!(
                " Your vote counts {} times: {}.",
                who.len(),
                join_and(&who)
            ));
        }
        if let Some(d) = representative_of(state, me) {
            s.push_str(&format!(
                " This overrides your delegation to {} for this proposal.",
                member_name(state, &d)
            ));
        }
        return s;
    }
    let res = resolve_member(state, proposal, me);
    let names: Vec<String> = res
        .path
        .iter()
        .skip(1)
        .map(|v| member_name(state, v))
        .collect();
    let nobody_picked = representative_of(state, me).is_none();
    match res.outcome {
        Outcome::Counted { choice, .. } => {
            let route = names.join(", then ");
            format!(
                "Your vote goes to {route}, who voted {}.",
                choice_word(choice)
            )
        }
        _ if nobody_picked => "You haven't voted on this yet.".to_string(),
        Outcome::NoVote => match names.as_slice() {
            [one] => format!("Your vote goes to {one}, who hasn't voted yet."),
            _ => format!(
                "Your vote goes to {}. None of them has voted yet.",
                names.join(", then ")
            ),
        },
        Outcome::Cycle => {
            // The path ends on the member the chain came back to.
            let back = res.path.last().expect("a cycle has a path");
            let back_name = if back == me {
                "you".to_string()
            } else {
                member_name(state, back)
            };
            let route = names[..names.len().saturating_sub(1)].join(", then ");
            format!(
                "Your vote goes to {route}, and the delegations loop back to {back_name}, so your vote is not counted. Vote yourself, or pick someone else."
            )
        }
    }
}

/// The sentence under "Your representative".
pub fn representative_sentence(state: &GroupState, me: &Vk) -> String {
    match representative_of(state, me) {
        Some(d) => format!(
            "You let {} vote for you when you don't vote yourself.",
            member_name(state, &d)
        ),
        None => "You haven't picked anyone to vote for you. You vote on your own.".to_string(),
    }
}

/// If `candidate` were `me`'s representative, would the chain come back to `me`?
pub fn makes_loop(state: &GroupState, me: &Vk, candidate: &Vk) -> bool {
    let mut seen = std::collections::BTreeSet::new();
    let mut cur = *candidate;
    loop {
        if cur == *me {
            return true;
        }
        if !seen.insert(cur) {
            return false;
        }
        match delegate_of(state, &cur) {
            Some(next) => cur = next,
            None => return false,
        }
    }
}

/// The warning shown beside a choice that would make a loop.
pub fn loop_warning(state: &GroupState, me: &Vk, candidate: &Vk) -> Option<String> {
    if !makes_loop(state, me, candidate) {
        return None;
    }
    let name = member_label(state, candidate);
    Some(if delegate_of(state, candidate) == Some(*me) {
        format!("{name} already lets you vote for them: this makes a loop")
    } else {
        format!("{name}'s chain already leads back to you: this makes a loop")
    })
}

/// The line under a member's name in the Members card for a selected proposal.
pub fn member_detail(state: &GroupState, t: &Tally, vk: &Vk) -> String {
    match &t.per_member[vk].outcome {
        Outcome::Counted { choice, voter } if voter == vk => {
            let others = supporters(state, t, vk);
            if others.is_empty() {
                format!("Voted {}.", choice_word(*choice))
            } else {
                let names: Vec<String> = others.iter().map(|o| member_name(state, o)).collect();
                format!(
                    "Voted {}. Counts {} votes: own + {}",
                    choice_word(*choice),
                    others.len() + 1,
                    names.join(", ")
                )
            }
        }
        Outcome::Counted { choice, voter } => {
            format!(
                "Their vote went to {} ({})",
                member_name(state, voter),
                choice_word(*choice)
            )
        }
        Outcome::NoVote => "Not counted: no vote yet.".to_string(),
        Outcome::Cycle => "Not counted: their delegations loop.".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;
    use ld_common::{Delegation, GroupParams, MemberCert, Proposal, Vote};

    fn setup() -> (GroupParams, GroupState, Vec<SigningKey>, ProposalId) {
        let owner = SigningKey::from_bytes(&[1; 32]);
        let params = GroupParams {
            owner: Vk::from_signing_key(&owner),
            nonce: [3; 16],
        };
        let mut s = GroupState::create(&params, &owner, "G", "Alice");
        let mut keys = vec![owner.clone()];
        for (i, n) in ["Bob", "Carol", "Dave"].iter().enumerate() {
            let k = SigningKey::from_bytes(&[2 + i as u8; 32]);
            let c = MemberCert::create(&params, &owner, Vk::from_signing_key(&k), n);
            s.apply_delta(&params, &GroupState::delta_with_member(c));
            keys.push(k);
        }
        let p = Proposal::create(&params, &keys[2], 1, "Bridge", "");
        let id = p.id(&params);
        let d = s.delta_with_proposal(p);
        s.apply_delta(&params, &d);
        (params, s, keys, id)
    }

    fn vk(k: &SigningKey) -> Vk {
        Vk::from_signing_key(k)
    }

    fn delegate(
        params: &GroupParams,
        s: &mut GroupState,
        keys: &[SigningKey],
        from: usize,
        to: Option<usize>,
    ) {
        let seq = s.delegation_seq(&vk(&keys[from])).unwrap_or(0) + 1;
        let d = Delegation::create(params, &keys[from], seq, to.map(|t| vk(&keys[t])));
        let delta = s.delta_with_delegation(d);
        s.apply_delta(params, &delta);
    }

    fn vote(
        params: &GroupParams,
        s: &mut GroupState,
        keys: &[SigningKey],
        who: usize,
        id: ProposalId,
        c: Choice,
    ) {
        let v = Vote::create(params, &keys[who], id, 1, Some(c));
        let delta = s.delta_with_vote(v);
        s.apply_delta(params, &delta);
    }

    #[test]
    fn sentences_cover_every_case() {
        let (params, mut s, keys, id) = setup();
        let alice = vk(&keys[0]);
        assert_eq!(
            vote_sentence(&s, &id, &alice),
            "You haven't voted on this yet."
        );
        assert_eq!(
            representative_sentence(&s, &alice),
            "You haven't picked anyone to vote for you. You vote on your own."
        );

        delegate(&params, &mut s, &keys, 0, Some(1));
        delegate(&params, &mut s, &keys, 1, Some(2));
        assert_eq!(
            vote_sentence(&s, &id, &alice),
            "Your vote goes to Bob, then Carol. None of them has voted yet."
        );
        assert_eq!(
            representative_sentence(&s, &alice),
            "You let Bob vote for you when you don't vote yourself."
        );

        vote(&params, &mut s, &keys, 2, id, Choice::Yes);
        assert_eq!(
            vote_sentence(&s, &id, &alice),
            "Your vote goes to Bob, then Carol, who voted Yes."
        );

        vote(&params, &mut s, &keys, 0, id, Choice::No);
        assert_eq!(
            vote_sentence(&s, &id, &alice),
            "You voted No yourself. This overrides your delegation to Bob for this proposal."
        );
        assert_eq!(
            result_line(&tally(&s, &id)),
            "Yes 2 \u{b7} No 1 \u{b7} Not counted 1 \u{b7} 4 members"
        );
    }

    #[test]
    fn a_chain_ending_at_one_person_names_them() {
        let (params, mut s, keys, id) = setup();
        delegate(&params, &mut s, &keys, 0, Some(1));
        assert_eq!(
            vote_sentence(&s, &id, &vk(&keys[0])),
            "Your vote goes to Bob, who hasn't voted yet."
        );
    }

    #[test]
    fn a_weight_above_one_is_explained() {
        let (params, mut s, keys, id) = setup();
        delegate(&params, &mut s, &keys, 0, Some(1));
        delegate(&params, &mut s, &keys, 1, Some(2));
        vote(&params, &mut s, &keys, 2, id, Choice::Yes);
        assert_eq!(
            vote_sentence(&s, &id, &vk(&keys[2])),
            "You voted Yes yourself. Your vote counts 3 times: yours, Alice's and Bob's."
        );
        let t = tally(&s, &id);
        assert_eq!(
            member_detail(&s, &t, &vk(&keys[2])),
            "Voted Yes. Counts 3 votes: own + Alice, Bob"
        );
        assert_eq!(
            member_detail(&s, &t, &vk(&keys[0])),
            "Their vote went to Carol (Yes)"
        );
        // One supporter: "yours and Bob's".
        delegate(&params, &mut s, &keys, 0, None);
        assert_eq!(
            vote_sentence(&s, &id, &vk(&keys[2])),
            "You voted Yes yourself. Your vote counts 2 times: yours and Bob's."
        );
    }

    #[test]
    fn an_unweighted_direct_vote_has_no_count() {
        let (params, mut s, keys, id) = setup();
        vote(&params, &mut s, &keys, 3, id, Choice::No);
        assert_eq!(
            vote_sentence(&s, &id, &vk(&keys[3])),
            "You voted No yourself."
        );
        let t = tally(&s, &id);
        assert_eq!(member_detail(&s, &t, &vk(&keys[3])), "Voted No.");
        assert_eq!(
            member_detail(&s, &t, &vk(&keys[1])),
            "Not counted: no vote yet."
        );
    }

    #[test]
    fn cycle_sentences_say_where_the_chain_comes_back() {
        let (params, mut s, keys, id) = setup();
        delegate(&params, &mut s, &keys, 0, Some(1));
        delegate(&params, &mut s, &keys, 1, Some(0));
        let t = vote_sentence(&s, &id, &vk(&keys[0]));
        assert_eq!(
            t,
            "Your vote goes to Bob, and the delegations loop back to you, so your vote is not counted. Vote yourself, or pick someone else."
        );
        // Dave leads into the loop but is not in it.
        delegate(&params, &mut s, &keys, 3, Some(0));
        let t = vote_sentence(&s, &id, &vk(&keys[3]));
        assert_eq!(
            t,
            "Your vote goes to Alice, then Bob, and the delegations loop back to Alice, so your vote is not counted. Vote yourself, or pick someone else."
        );
        let tl = tally(&s, &id);
        assert_eq!(
            member_detail(&s, &tl, &vk(&keys[0])),
            "Not counted: their delegations loop."
        );
    }

    #[test]
    fn a_self_delegation_is_no_representative() {
        let (params, mut s, keys, id) = setup();
        delegate(&params, &mut s, &keys, 0, Some(0));
        let alice = vk(&keys[0]);
        assert_eq!(
            vote_sentence(&s, &id, &alice),
            "You haven't voted on this yet."
        );
        assert_eq!(
            representative_sentence(&s, &alice),
            "You haven't picked anyone to vote for you. You vote on your own."
        );
        // Voting yourself with a self-delegation says nothing about an override.
        vote(&params, &mut s, &keys, 0, id, Choice::Yes);
        assert_eq!(vote_sentence(&s, &id, &alice), "You voted Yes yourself.");
    }

    #[test]
    fn loops_are_found_before_they_are_made() {
        let (params, mut s, keys, _) = setup();
        let (alice, bob, carol) = (vk(&keys[0]), vk(&keys[1]), vk(&keys[2]));
        assert!(!makes_loop(&s, &alice, &bob));
        delegate(&params, &mut s, &keys, 1, Some(0));
        assert!(makes_loop(&s, &alice, &bob));
        assert_eq!(
            loop_warning(&s, &alice, &bob).unwrap(),
            "Bob already lets you vote for them: this makes a loop"
        );
        delegate(&params, &mut s, &keys, 2, Some(1));
        assert_eq!(
            loop_warning(&s, &alice, &carol).unwrap(),
            "Carol's chain already leads back to you: this makes a loop"
        );
        assert!(loop_warning(&s, &alice, &vk(&keys[3])).is_none());
    }

    #[test]
    fn colliding_names_get_a_short_key() {
        let (params, mut s, keys, _) = setup();
        let owner = &keys[0];
        let k = SigningKey::from_bytes(&[40; 32]);
        let c = MemberCert::create(&params, owner, vk(&k), "bob");
        s.apply_delta(&params, &GroupState::delta_with_member(c));
        assert!(member_label(&s, &vk(&keys[1])).starts_with("Bob (key "));
        assert!(member_label(&s, &vk(&k)).starts_with("bob (key "));
        assert_eq!(member_label(&s, &vk(&keys[2])), "Carol");
        assert!(name_in_use(&s, "BOB"));
        assert!(!name_in_use(&s, "Zed"));
    }
}
