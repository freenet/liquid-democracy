//! Plain-language sentences about a proposal and the user's vote. Pure
//! functions over `ld_common` results, so the wording is unit tested and the
//! numbers always agree with `tally`.

use ld_common::resolve::{delegate_of, direct_vote, resolve_member};
use ld_common::{Choice, GroupState, Outcome, ProposalId, Tally, Vk};

pub fn choice_word(c: Choice) -> &'static str {
    match c {
        Choice::Yes => "Yes",
        Choice::No => "No",
    }
}

pub fn member_name(state: &GroupState, vk: &Vk) -> String {
    state.members.get(vk).map(|c| c.name.clone()).unwrap_or_else(|| vk.short())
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

/// One sentence on where `me`'s vote goes for this proposal.
pub fn vote_sentence(state: &GroupState, proposal: &ProposalId, me: &Vk) -> String {
    if let Some(choice) = direct_vote(state, me, proposal) {
        return match delegate_of(state, me) {
            Some(d) => format!(
                "You voted {} yourself. This overrides your delegation to {} for this proposal.",
                choice_word(choice),
                member_name(state, &d)
            ),
            None => format!("You voted {} yourself.", choice_word(choice)),
        };
    }
    let res = resolve_member(state, proposal, me);
    let names: Vec<String> = res.path.iter().skip(1).map(|v| member_name(state, v)).collect();
    match res.outcome {
        Outcome::Counted { choice, .. } => {
            let route = names.join(", then to ");
            format!("Your vote goes to {route}, who voted {}.", choice_word(choice))
        }
        Outcome::NoVote => match names.first() {
            None => "You have not voted and have not chosen a representative, so your vote is not counted."
                .to_string(),
            Some(first) => format!("Your vote is not counted: {first}'s chain ends with nobody voting."),
        },
        Outcome::Cycle => format!(
            "Your vote is not counted: the delegations loop back on themselves ({}).",
            names.join(", then ")
        ),
    }
}

/// The sentence under "Your representative".
pub fn representative_sentence(state: &GroupState, me: &Vk) -> String {
    match delegate_of(state, me) {
        Some(d) => format!(
            "You let {} vote for you when you don't vote yourself.",
            member_name(state, &d)
        ),
        None => "Nobody votes for you: only your own votes count.".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;
    use ld_common::{tally, Delegation, GroupParams, MemberCert, Proposal, Vote};

    fn setup() -> (GroupParams, GroupState, Vec<SigningKey>, ProposalId) {
        let owner = SigningKey::from_bytes(&[1; 32]);
        let params = GroupParams { owner: Vk::from_signing_key(&owner), nonce: [3; 16] };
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

    #[test]
    fn sentences_cover_every_case() {
        let (params, mut s, keys, id) = setup();
        let alice = vk(&keys[0]);
        assert_eq!(
            vote_sentence(&s, &id, &alice),
            "You have not voted and have not chosen a representative, so your vote is not counted."
        );
        assert_eq!(representative_sentence(&s, &alice), "Nobody votes for you: only your own votes count.");

        let d = Delegation::create(&params, &keys[0], 1, Some(vk(&keys[1])));
        let delta = s.delta_with_delegation(d);
        s.apply_delta(&params, &delta);
        let d = Delegation::create(&params, &keys[1], 1, Some(vk(&keys[2])));
        let delta = s.delta_with_delegation(d);
        s.apply_delta(&params, &delta);
        assert_eq!(
            vote_sentence(&s, &id, &alice),
            "Your vote is not counted: Bob's chain ends with nobody voting."
        );
        assert_eq!(
            representative_sentence(&s, &alice),
            "You let Bob vote for you when you don't vote yourself."
        );

        let v = Vote::create(&params, &keys[2], id, 1, Some(Choice::Yes));
        let delta = s.delta_with_vote(v);
        s.apply_delta(&params, &delta);
        assert_eq!(
            vote_sentence(&s, &id, &alice),
            "Your vote goes to Bob, then to Carol, who voted Yes."
        );

        let v = Vote::create(&params, &keys[0], id, 1, Some(Choice::No));
        let delta = s.delta_with_vote(v);
        s.apply_delta(&params, &delta);
        assert_eq!(
            vote_sentence(&s, &id, &alice),
            "You voted No yourself. This overrides your delegation to Bob for this proposal."
        );
        assert_eq!(result_line(&tally(&s, &id)), "Yes 2 \u{b7} No 1 \u{b7} Not counted 1 \u{b7} 4 members");
    }

    #[test]
    fn cycle_sentence() {
        let (params, mut s, keys, id) = setup();
        for (a, b) in [(0, 1), (1, 0)] {
            let d = Delegation::create(&params, &keys[a], 1, Some(vk(&keys[b])));
            let delta = s.delta_with_delegation(d);
            s.apply_delta(&params, &delta);
        }
        let t = vote_sentence(&s, &id, &vk(&keys[0]));
        assert!(t.starts_with("Your vote is not counted: the delegations loop back"), "{t}");
    }
}
