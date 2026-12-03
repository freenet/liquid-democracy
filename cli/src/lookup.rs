//! Turning what a person typed into a member or a proposal. Pure functions.

use ld_common::{GroupState, ProposalId, Vk};

fn describe_members(state: &GroupState, keys: &[Vk]) -> String {
    keys.iter()
        .map(|k| format!("{} ({})", state.members[k].name, k.short()))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Find a member by display name (case-insensitive), full base58 key, or a
/// unique prefix (at least 4 characters) of the base58 key. An ambiguous name
/// is refused rather than guessed.
pub fn find_member(state: &GroupState, query: &str) -> Result<Vk, String> {
    let q = query.trim();
    if q.is_empty() {
        return Err("no member name given".into());
    }
    if let Ok(vk) = Vk::from_base58(q) {
        if state.members.contains_key(&vk) {
            return Ok(vk);
        }
        return Err(format!("{q} is a valid key but not a member of this group"));
    }
    let by_name: Vec<Vk> = state
        .members
        .iter()
        .filter(|(_, c)| c.name.trim().to_lowercase() == q.to_lowercase())
        .map(|(k, _)| *k)
        .collect();
    let by_prefix: Vec<Vk> = if q.len() >= 4 {
        state
            .members
            .keys()
            .filter(|k| k.to_base58().starts_with(q))
            .copied()
            .collect()
    } else {
        Vec::new()
    };
    // A member may be named after someone else's key prefix: never guess between them.
    let mut both: Vec<Vk> = by_name.iter().chain(&by_prefix).copied().collect();
    both.sort();
    both.dedup();
    match both.len() {
        1 => return Ok(both[0]),
        n if n > 1 => {
            return Err(format!(
                "'{q}' is ambiguous, it matches {n} members: {}. Use the full base58 key.",
                describe_members(state, &both)
            ))
        }
        _ => {}
    }
    let all: Vec<Vk> = state.members.keys().copied().collect();
    Err(format!(
        "no member '{q}'. Members: {}",
        describe_members(state, &all)
    ))
}

/// Find a proposal by full base58 id, else by case-insensitive title prefix or
/// id prefix (at least 6 characters); refused if those match different proposals.
pub fn find_proposal(state: &GroupState, query: &str) -> Result<ProposalId, String> {
    let q = query.trim();
    if q.is_empty() {
        return Err("no proposal given".into());
    }
    if let Ok(id) = ProposalId::from_base58(q) {
        if state.proposals.contains_key(&id) {
            return Ok(id);
        }
    }
    let lower = q.to_lowercase();
    let describe = |ids: &[ProposalId]| {
        ids.iter()
            .map(|i| format!("'{}' ({})", state.proposals[i].title, &i.to_base58()[..8]))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let by_title: Vec<ProposalId> = state
        .proposals
        .iter()
        .filter(|(_, p)| p.title.to_lowercase().starts_with(&lower))
        .map(|(i, _)| *i)
        .collect();
    let by_id: Vec<ProposalId> = if q.len() >= 6 {
        state
            .proposals
            .keys()
            .filter(|i| i.to_base58().starts_with(q))
            .copied()
            .collect()
    } else {
        Vec::new()
    };
    // A title may imitate another proposal's id prefix: never guess between them.
    let mut both: Vec<ProposalId> = by_title.iter().chain(&by_id).copied().collect();
    both.sort();
    both.dedup();
    match both.len() {
        1 => return Ok(both[0]),
        n if n > 1 => {
            return Err(format!(
                "'{q}' matches {n} proposals: {}. Use the full proposal id.",
                describe(&both)
            ))
        }
        _ => {}
    }
    let all: Vec<ProposalId> = state.proposals.keys().copied().collect();
    if all.is_empty() {
        Err(format!(
            "no proposal '{q}': this group has no proposals yet"
        ))
    } else {
        Err(format!("no proposal '{q}'. Proposals: {}", describe(&all)))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum VoteArg {
    Yes,
    No,
    Withdraw,
}

pub fn parse_vote(s: &str) -> Result<VoteArg, String> {
    match s.trim().to_lowercase().as_str() {
        "yes" | "y" => Ok(VoteArg::Yes),
        "no" | "n" => Ok(VoteArg::No),
        "withdraw" | "none" => Ok(VoteArg::Withdraw),
        other => Err(format!("'{other}' is not a vote: use yes, no or withdraw")),
    }
}

/// The delegate argument: `none` revokes; anything else names a member.
pub fn parse_delegate_target(state: &GroupState, s: &str) -> Result<Option<Vk>, String> {
    if s.trim().eq_ignore_ascii_case("none") {
        return Ok(None);
    }
    find_member(state, s).map(Some)
}

#[cfg(test)]
pub(crate) mod testutil {
    use ed25519_dalek::SigningKey;
    use ld_common::{GroupParams, GroupState, Proposal, Vk};

    pub fn sk(n: u8) -> SigningKey {
        SigningKey::from_bytes(&[n; 32])
    }

    pub fn params() -> GroupParams {
        GroupParams {
            owner: Vk::from_signing_key(&sk(1)),
            nonce: [9; 16],
        }
    }

    /// Owner Carol (key 1), members Alice (2), Bob (3), a second "bob" (4).
    pub fn state(with_dup_bob: bool) -> GroupState {
        let p = params();
        let mut s = GroupState::create(&p, &sk(1), "Garden", "Carol");
        for (n, name) in [(2u8, "Alice"), (3, "Bob")] {
            let c = ld_common::MemberCert::create(&p, &sk(1), Vk::from_signing_key(&sk(n)), name);
            s.members.insert(c.member, c);
        }
        if with_dup_bob {
            let c = ld_common::MemberCert::create(&p, &sk(1), Vk::from_signing_key(&sk(4)), "bob");
            s.members.insert(c.member, c);
        }
        for (i, t) in ["Plant fruit trees", "Plant flowers", "Repair the fence"]
            .iter()
            .enumerate()
        {
            let pr = Proposal::create(&p, &sk(2), 1000 + i as u64, t, "");
            s.proposals.insert(pr.id(&p), pr);
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::testutil::*;
    use super::*;

    #[test]
    fn member_by_name_is_case_insensitive() {
        let s = state(false);
        assert_eq!(
            find_member(&s, "alice").unwrap(),
            Vk::from_signing_key(&sk(2))
        );
        assert_eq!(
            find_member(&s, " CAROL ").unwrap(),
            Vk::from_signing_key(&sk(1))
        );
    }

    #[test]
    fn ambiguous_name_is_refused() {
        let s = state(true);
        let e = find_member(&s, "BOB").unwrap_err();
        assert!(e.contains("ambiguous"), "{e}");
        // the full key still disambiguates
        let k = Vk::from_signing_key(&sk(4));
        assert_eq!(find_member(&s, &k.to_base58()).unwrap(), k);
    }

    #[test]
    fn member_by_key_and_prefix_and_errors() {
        let s = state(false);
        let k = Vk::from_signing_key(&sk(3));
        assert_eq!(find_member(&s, &k.to_base58()).unwrap(), k);
        assert_eq!(find_member(&s, &k.to_base58()[..10]).unwrap(), k);
        let stranger = Vk::from_signing_key(&sk(50));
        assert!(find_member(&s, &stranger.to_base58())
            .unwrap_err()
            .contains("not a member"));
        assert!(find_member(&s, "Zed").unwrap_err().contains("no member"));
        assert!(find_member(&s, "").is_err());
    }

    #[test]
    fn proposal_by_title_prefix_or_id() {
        let s = state(false);
        let by_title = find_proposal(&s, "plant fruit").unwrap();
        assert_eq!(s.proposals[&by_title].title, "Plant fruit trees");
        assert_eq!(find_proposal(&s, &by_title.to_base58()).unwrap(), by_title);
        assert_eq!(
            find_proposal(&s, &by_title.to_base58()[..8]).unwrap(),
            by_title
        );
        assert_eq!(
            s.proposals[&find_proposal(&s, "Repair").unwrap()].title,
            "Repair the fence"
        );
    }

    #[test]
    fn ambiguous_or_missing_proposal_is_refused() {
        let s = state(false);
        assert!(find_proposal(&s, "Plant")
            .unwrap_err()
            .contains("matches 2"));
        assert!(find_proposal(&s, "Nothing")
            .unwrap_err()
            .contains("no proposal"));
    }

    #[test]
    fn a_title_or_name_imitating_an_id_prefix_is_refused() {
        let p = params();
        let mut s = state(false);
        let target = find_proposal(&s, "Repair").unwrap();
        let prefix = target.to_base58()[..8].to_string();
        let fake = ld_common::Proposal::create(&p, &sk(3), 5000, &prefix, "");
        s.proposals.insert(fake.id(&p), fake);
        assert!(find_proposal(&s, &prefix)
            .unwrap_err()
            .contains("matches 2"));
        assert_eq!(find_proposal(&s, &target.to_base58()).unwrap(), target);

        let bob = Vk::from_signing_key(&sk(3));
        let bob_prefix = bob.to_base58()[..6].to_string();
        let c =
            ld_common::MemberCert::create(&p, &sk(1), Vk::from_signing_key(&sk(5)), &bob_prefix);
        s.members.insert(c.member, c);
        assert!(find_member(&s, &bob_prefix)
            .unwrap_err()
            .contains("ambiguous"));
        assert_eq!(find_member(&s, &bob.to_base58()).unwrap(), bob);
    }

    #[test]
    fn vote_and_delegate_args() {
        let s = state(false);
        assert_eq!(parse_vote("YES").unwrap(), VoteArg::Yes);
        assert_eq!(parse_vote("withdraw").unwrap(), VoteArg::Withdraw);
        assert!(parse_vote("maybe").is_err());
        assert_eq!(parse_delegate_target(&s, "none").unwrap(), None);
        assert_eq!(
            parse_delegate_target(&s, "bob").unwrap(),
            Some(Vk::from_signing_key(&sk(3)))
        );
    }
}
