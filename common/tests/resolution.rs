//! Vote resolution, on states built through the real `apply_delta` path.

mod support;

use ed25519_dalek::SigningKey;
use ld_common::resolve::{delegate_of, direct_vote, resolve_member, Outcome};
use ld_common::state::GroupState;
use ld_common::{tally, Choice, ProposalId, Vk};
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use support::*;

use Choice::{No, Yes};

fn four() -> (Group, ProposalId) {
    let mut g = Group::new(&["alice", "bob", "carol", "dave"]);
    let p = g.propose("alice", 1, "Proposal");
    (g, p)
}

#[test]
fn ordinary_direct_voting() {
    let (mut g, p) = four();
    g.vote("alice", p, Some(Yes));
    g.vote("bob", p, Some(Yes));
    g.vote("carol", p, Some(No));
    // dave does not vote
    let t = g.tally(&p);
    assert_eq!((t.yes, t.no, t.unresolved, t.eligible), (2, 1, 1, 4));
    for n in ["alice", "bob", "carol"] {
        assert_eq!(t.weight[&g.vk(n)], 1, "{n} counts only themself");
    }
    assert!(!t.weight.contains_key(&g.vk("dave")));
    assert_eq!(t.per_member[&g.vk("dave")].outcome, Outcome::NoVote);
}

#[test]
fn single_level_delegation() {
    let (mut g, p) = four();
    g.delegate("alice", Some("bob"));
    g.vote("bob", p, Some(Yes));
    let t = g.tally(&p);
    assert_eq!((t.yes, t.no, t.unresolved), (2, 0, 2));
    assert_eq!(t.weight[&g.vk("bob")], 2);
    let r = &t.per_member[&g.vk("alice")];
    assert_eq!(
        r.outcome,
        Outcome::Counted {
            choice: Yes,
            voter: g.vk("bob")
        }
    );
    assert_eq!(r.path, vec![g.vk("alice"), g.vk("bob")]);
}

#[test]
fn multi_level_transitive_delegation_has_no_depth_limit() {
    let names: Vec<String> = (0..12).map(|i| format!("m{i}")).collect();
    let mut g = Group::new(&names);
    let p = g.propose("m0", 1, "deep");
    // m0 -> m1 -> ... -> m11, m11 votes.
    for i in 0..11 {
        g.delegate(&names[i], Some(&names[i + 1]));
    }
    g.vote("m11", p, Some(Yes));
    let t = g.tally(&p);
    assert_eq!((t.yes, t.no, t.unresolved, t.eligible), (12, 0, 0, 12));
    assert_eq!(t.weight[&g.vk("m11")], 12);
    let r = &t.per_member[&g.vk("m0")];
    assert_eq!(r.path.len(), 12);
    assert_eq!(r.path.last(), Some(&g.vk("m11")));
    assert_eq!(
        r.outcome,
        Outcome::Counted {
            choice: Yes,
            voter: g.vk("m11")
        }
    );
}

#[test]
fn direct_vote_overrides_delegation_and_leaves_delegates_weight() {
    let (mut g, p) = four();
    g.delegate("alice", Some("bob"));
    g.vote("bob", p, Some(Yes));
    assert_eq!(g.tally(&p).weight[&g.vk("bob")], 2);
    // Alice votes for herself: her own vote counts, Bob loses her weight.
    g.vote("alice", p, Some(No));
    let t = g.tally(&p);
    assert_eq!((t.yes, t.no, t.unresolved), (1, 1, 2));
    assert_eq!(t.weight[&g.vk("bob")], 1);
    assert_eq!(t.weight[&g.vk("alice")], 1);
    assert_eq!(
        t.per_member[&g.vk("alice")].outcome,
        Outcome::Counted {
            choice: No,
            voter: g.vk("alice")
        }
    );
    // The delegation record is untouched, only overridden.
    assert_eq!(
        g.state.delegations[&g.vk("alice")].target,
        Some(g.vk("bob"))
    );
}

#[test]
fn withdrawing_a_direct_vote_reverts_to_the_delegation() {
    let (mut g, p) = four();
    g.delegate("alice", Some("bob"));
    g.vote("bob", p, Some(Yes));
    g.vote("alice", p, Some(No));
    assert_eq!(g.counts(&p), (1, 1, 2));
    // choice None with a higher seq withdraws it.
    g.vote("alice", p, None);
    assert!(g.state.votes[&(g.vk("alice"), p)].seq > 0);
    assert_eq!(direct_vote(&g.state, &g.vk("alice"), &p), None);
    let t = g.tally(&p);
    assert_eq!((t.yes, t.no, t.unresolved), (2, 0, 2));
    assert_eq!(t.weight[&g.vk("bob")], 2);
    assert!(!t.weight.contains_key(&g.vk("alice")));
}

#[test]
fn revocation_and_reassignment_of_a_delegation() {
    let (mut g, p) = four();
    g.vote("bob", p, Some(Yes));
    g.vote("carol", p, Some(No));
    g.delegate("alice", Some("bob"));
    assert_eq!(g.counts(&p), (2, 1, 1));

    // Reassign to Carol.
    g.delegate("alice", Some("carol"));
    let t = g.tally(&p);
    assert_eq!((t.yes, t.no, t.unresolved), (1, 2, 1));
    assert_eq!(t.weight[&g.vk("carol")], 2);
    assert_eq!(t.weight[&g.vk("bob")], 1);

    // Revoke: Alice is no longer counted.
    g.delegate("alice", None);
    assert_eq!(delegate_of(&g.state, &g.vk("alice")), None);
    assert_eq!(g.counts(&p), (1, 1, 2));
    assert_eq!(
        g.tally(&p).per_member[&g.vk("alice")].outcome,
        Outcome::NoVote
    );
}

#[test]
fn uncast_votes_leave_the_chain_unresolved() {
    let (mut g, p) = four();
    g.delegate("alice", Some("bob"));
    g.delegate("bob", Some("carol"));
    // carol never votes
    let t = g.tally(&p);
    assert_eq!((t.yes, t.no, t.unresolved, t.eligible), (0, 0, 4, 4));
    assert!(t.weight.is_empty());
    assert_eq!(t.per_member[&g.vk("alice")].outcome, Outcome::NoVote);
    assert_eq!(
        t.per_member[&g.vk("alice")].path,
        vec![g.vk("alice"), g.vk("bob"), g.vk("carol")]
    );
}

#[test]
fn circular_delegation_is_unresolved() {
    let (mut g, p) = four();
    g.delegate("alice", Some("bob"));
    g.delegate("bob", Some("carol"));
    g.delegate("carol", Some("alice"));
    g.vote("dave", p, Some(Yes));
    let t = g.tally(&p);
    assert_eq!((t.yes, t.no, t.unresolved), (1, 0, 3));
    for n in ["alice", "bob", "carol"] {
        assert_eq!(t.per_member[&g.vk(n)].outcome, Outcome::Cycle, "{n}");
    }
    // A member outside the cycle who points into it is unresolved too.
    g.delegate("dave", Some("alice")); // dave also votes directly: the direct vote ends traversal
    assert_eq!(g.counts(&p), (1, 0, 3));
}

#[test]
fn self_delegation_is_unresolved() {
    let (mut g, p) = four();
    g.delegate("alice", Some("alice"));
    let t = g.tally(&p);
    assert_eq!(t.per_member[&g.vk("alice")].outcome, Outcome::Cycle);
    assert_eq!((t.yes, t.no, t.unresolved), (0, 0, 4));
    // ... until Alice votes herself.
    g.vote("alice", p, Some(Yes));
    assert_eq!(g.counts(&p), (1, 0, 3));
}

#[test]
fn a_member_pointing_into_a_cycle_is_unresolved() {
    let (mut g, p) = four();
    g.delegate("alice", Some("bob"));
    g.delegate("bob", Some("alice"));
    g.delegate("carol", Some("alice"));
    let t = g.tally(&p);
    assert_eq!(t.per_member[&g.vk("carol")].outcome, Outcome::Cycle);
    assert_eq!((t.yes, t.no, t.unresolved), (0, 0, 4));
}

#[test]
fn cycle_resolved_by_a_direct_vote_inside_the_cycle() {
    let (mut g, p) = four();
    g.delegate("alice", Some("bob"));
    g.delegate("bob", Some("carol"));
    g.delegate("carol", Some("alice"));
    g.delegate("dave", Some("alice")); // outside, pointing in
    assert_eq!(g.counts(&p), (0, 0, 4));
    g.vote("bob", p, Some(No));
    let t = g.tally(&p);
    assert_eq!((t.yes, t.no, t.unresolved), (0, 4, 0));
    assert_eq!(t.weight[&g.vk("bob")], 4);
    for n in ["alice", "carol", "dave"] {
        assert_eq!(
            t.per_member[&g.vk(n)].outcome,
            Outcome::Counted {
                choice: No,
                voter: g.vk("bob")
            },
            "{n}"
        );
    }
    // Bob's direct vote wins even though Bob also delegates onward.
    assert!(delegate_of(&g.state, &g.vk("bob")).is_some());
}

#[test]
fn delegation_to_a_non_member_key_is_ignored() {
    let (mut g, p) = four();
    let stranger = g.outsider("stranger");
    // Even if the stranger has a key, they are not a member: nothing can count through them.
    let sk = g.sk("alice").clone();
    do_delegate(&g.params, &sk, &mut g.state, 0, Some(stranger));
    assert_eq!(g.state.delegations[&g.vk("alice")].target, Some(stranger));
    assert_eq!(delegate_of(&g.state, &g.vk("alice")), None);
    g.vote("bob", p, Some(Yes));
    let t = g.tally(&p);
    assert_eq!((t.yes, t.no, t.unresolved, t.eligible), (1, 0, 3, 4));
    assert_eq!(t.per_member[&g.vk("alice")].outcome, Outcome::NoVote);
    assert_eq!(t.per_member[&g.vk("alice")].path, vec![g.vk("alice")]);
    // The result is derived on read: once the stranger is admitted, the delegation takes effect.
    g.admit("stranger");
    g.vote("stranger", p, Some(No));
    let t = g.tally(&p);
    assert_eq!((t.yes, t.no, t.unresolved, t.eligible), (1, 2, 2, 5));
    assert_eq!(t.weight[&g.vk("stranger")], 2);
}

#[test]
fn the_video_scenario() {
    // Alice -> Bob, Bob -> Carol, Carol votes Yes, Dave votes No.
    let (mut g, p) = four();
    g.delegate("alice", Some("bob"));
    g.delegate("bob", Some("carol"));
    g.vote("carol", p, Some(Yes));
    g.vote("dave", p, Some(No));
    let t = g.tally(&p);
    assert_eq!((t.yes, t.no, t.unresolved, t.eligible), (3, 1, 0, 4));
    assert_eq!(t.weight[&g.vk("carol")], 3);
    assert_eq!(t.weight[&g.vk("dave")], 1);
    assert_eq!(t.weight.len(), 2);

    // Then Alice votes No herself.
    g.vote("alice", p, Some(No));
    let t = g.tally(&p);
    assert_eq!((t.yes, t.no, t.unresolved, t.eligible), (2, 2, 0, 4));
    assert_eq!(t.weight[&g.vk("carol")], 2);
    assert_eq!(t.weight[&g.vk("alice")], 1);
    assert_eq!(t.weight[&g.vk("dave")], 1);
    assert!(!t.weight.contains_key(&g.vk("bob")));
    g.assert_valid();
}

#[test]
fn each_proposal_is_resolved_independently() {
    let (mut g, p1) = four();
    let p2 = g.propose("bob", 2, "second");
    g.delegate("alice", Some("bob"));
    g.vote("bob", p1, Some(Yes));
    g.vote("bob", p2, Some(No));
    g.vote("alice", p2, Some(Yes));
    assert_eq!(g.counts(&p1), (2, 0, 2));
    assert_eq!(g.counts(&p2), (1, 1, 2));
}

/// Independent, naive resolution used as a cross-check.
fn reference(s: &GroupState, pid: &ProposalId, m: &Vk) -> Option<(Choice, Vk)> {
    let mut cur = *m;
    for _ in 0..=s.members.len() {
        if let Some(c) = s.votes.get(&(cur, *pid)).and_then(|v| v.choice) {
            return Some((c, cur));
        }
        match s.delegations.get(&cur).and_then(|d| d.target) {
            Some(t) if s.members.contains_key(&t) => cur = t,
            _ => return None,
        }
    }
    None
}

#[test]
fn conservation_over_random_states() {
    let cases = fuzz_cases().max(300);
    let mut saw_cycle = false;
    let mut saw_counted_chain = false;
    for seed in 0..cases {
        let mut rng = StdRng::seed_from_u64(0xC0FFEE ^ seed);
        let n = rng.gen_range(2..=12usize);
        let names: Vec<String> = (0..n).map(|i| format!("m{i}")).collect();
        let mut g = Group::seeded(seed, &names);
        let p = g.propose("m0", 1, "p");
        let stranger = Vk::from_signing_key(&SigningKey::generate(&mut rng));
        for i in 0..n {
            let sk = g.sk(&names[i]).clone();
            // Up to two delegation versions: only the latest counts.
            for _ in 0..rng.gen_range(0..=2) {
                let target = match rng.gen_range(0..10) {
                    0 => None,
                    1 => Some(stranger),
                    2 => Some(g.vk(&names[i])),
                    _ => Some(g.vk(&names[rng.gen_range(0..n)])),
                };
                do_delegate(&g.params, &sk, &mut g.state, 0, target);
            }
            for _ in 0..rng.gen_range(0..=2) {
                if rng.gen_bool(0.35) {
                    let c = match rng.gen_range(0..3) {
                        0 => None,
                        1 => Some(Yes),
                        _ => Some(No),
                    };
                    do_vote(&g.params, &sk, &mut g.state, p, 0, c);
                }
            }
        }
        g.assert_valid();

        let t = tally(&g.state, &p);
        assert_eq!(t.eligible as usize, g.state.members.len());
        assert_eq!(t.eligible as usize, n);
        assert_eq!(t.yes + t.no + t.unresolved, t.eligible, "seed {seed}");
        assert_eq!(t.per_member.len(), n);
        let wsum: u32 = t.weight.values().sum();
        assert_eq!(
            wsum,
            t.yes + t.no,
            "seed {seed}: weights must sum to the counted votes"
        );

        let mut expect_weight = std::collections::BTreeMap::<Vk, u32>::new();
        for (m, r) in &t.per_member {
            assert_eq!(r.path[0], *m);
            let refr = reference(&g.state, &p, m);
            match &r.outcome {
                Outcome::Counted { choice, voter } => {
                    assert_eq!(refr, Some((*choice, *voter)), "seed {seed}");
                    assert_eq!(r.path.last(), Some(voter));
                    assert_eq!(direct_vote(&g.state, voter, &p), Some(*choice));
                    // Only the last step has a direct vote, every step follows a delegation to a member.
                    for w in r.path.windows(2) {
                        assert_eq!(direct_vote(&g.state, &w[0], &p), None);
                        assert_eq!(delegate_of(&g.state, &w[0]), Some(w[1]));
                    }
                    *expect_weight.entry(*voter).or_default() += 1;
                    saw_counted_chain |= r.path.len() > 2;
                }
                Outcome::NoVote | Outcome::Cycle => {
                    assert_eq!(refr, None, "seed {seed}");
                    saw_cycle |= matches!(r.outcome, Outcome::Cycle);
                }
            }
            assert_eq!(resolve_member(&g.state, &p, m), *r);
        }
        assert_eq!(expect_weight, t.weight, "seed {seed}");
    }
    assert!(saw_cycle, "generator never produced a cycle");
    assert!(
        saw_counted_chain,
        "generator never produced a chain of depth >= 2"
    );
}
