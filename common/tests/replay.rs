//! Replay and same-identity conflicts: last-writer-wins on the author's own
//! `(seq, signature)`, independent of arrival order.

mod support;

use ld_common::state::{update, GroupDelta, GroupState};
use ld_common::{next_seq, Choice, Delegation, ProposalId, Vote};
use support::*;

use Choice::{No, Yes};

fn permutations<T: Clone>(items: &[T]) -> Vec<Vec<T>> {
    if items.len() <= 1 {
        return vec![items.to_vec()];
    }
    let mut out = Vec::new();
    for i in 0..items.len() {
        let mut rest = items.to_vec();
        let x = rest.remove(i);
        for mut p in permutations(&rest) {
            p.insert(0, x.clone());
            out.push(p);
        }
    }
    out
}

fn base() -> (Group, ProposalId) {
    let mut g = Group::new(&["alice", "bob", "carol"]);
    let p = g.propose("alice", 1, "p");
    (g, p)
}

#[test]
fn replaying_an_older_vote_in_any_order_leaves_the_newest() {
    let (g, p) = base();
    let sk = g.sk("bob");
    let versions: Vec<Vote> = vec![
        Vote::create(&g.params, sk, p, 1, Some(Yes)),
        Vote::create(&g.params, sk, p, 2, Some(No)),
        Vote::create(&g.params, sk, p, 3, None), // withdrawal tombstone
        Vote::create(&g.params, sk, p, 4, Some(Yes)),
    ];
    let newest = versions[3].clone();
    for order in permutations(&versions) {
        // Via client-style deltas, one at a time.
        let mut s = g.state.clone();
        for v in &order {
            let d = s.delta_with_vote(v.clone());
            assert_eq!(s.apply_delta(&g.params, &d), 0);
        }
        assert_eq!(
            s.votes[&(g.vk("bob"), p)],
            newest,
            "order {:?}",
            order.iter().map(|v| v.seq).collect::<Vec<_>>()
        );
        GroupState::validate(&g.params, &s.to_bytes()).unwrap();

        // Via whole states, one record each.
        let mut t = g.state.clone();
        for v in &order {
            let mut other = g.state.clone();
            other.votes.insert((v.voter, v.proposal), v.clone());
            t = GroupState::decode(
                &update(&g.params, &t.to_bytes(), &[&other.to_bytes()], &[]).unwrap(),
            )
            .unwrap();
        }
        assert_eq!(t, s);
    }
}

#[test]
fn a_withdrawal_cannot_be_undone_by_replaying_the_older_vote() {
    let (mut g, p) = base();
    g.vote("bob", p, Some(Yes));
    let old = g.state.votes[&(g.vk("bob"), p)].clone();
    g.vote("bob", p, None);
    let d = g.state.delta_with_vote(old);
    assert_eq!(g.state.apply_delta(&g.params, &d), 0);
    assert_eq!(g.state.votes[&(g.vk("bob"), p)].choice, None);
    assert_eq!(g.counts(&p), (0, 0, 3));
}

#[test]
fn replaying_an_older_delegation_in_any_order_leaves_the_newest() {
    let (g, _) = base();
    let sk = g.sk("bob");
    let versions: Vec<Delegation> = vec![
        Delegation::create(&g.params, sk, 5, Some(g.vk("alice"))),
        Delegation::create(&g.params, sk, 6, Some(g.vk("carol"))),
        Delegation::create(&g.params, sk, 7, None), // revocation tombstone
        Delegation::create(&g.params, sk, 8, Some(g.vk("alice"))),
    ];
    let newest = versions[3].clone();
    for order in permutations(&versions) {
        let mut s = g.state.clone();
        for d in &order {
            let delta = s.delta_with_delegation(d.clone());
            assert_eq!(s.apply_delta(&g.params, &delta), 0);
        }
        assert_eq!(s.delegations[&g.vk("bob")], newest);
        GroupState::validate(&g.params, &s.to_bytes()).unwrap();
    }
    // A revocation is not undone by replaying what it revoked.
    let mut s = g.state.clone();
    for d in [&versions[1], &versions[2], &versions[0]] {
        let delta = s.delta_with_delegation(d.clone());
        s.apply_delta(&g.params, &delta);
    }
    assert_eq!(s.delegations[&g.vk("bob")].target, None);
}

#[test]
fn equal_seq_different_content_resolves_the_same_in_any_order() {
    let (g, p) = base();
    let sk = g.sk("bob");

    // Votes: same key, same seq, opposite choices (two devices).
    let a = Vote::create(&g.params, sk, p, 9, Some(Yes));
    let b = Vote::create(&g.params, sk, p, 9, Some(No));
    let c = Vote::create(&g.params, sk, p, 9, None);
    let winner = [a.clone(), b.clone(), c.clone()]
        .into_iter()
        .max_by_key(|v| v.sig)
        .unwrap();
    for order in permutations(&[a, b, c]) {
        let mut s = g.state.clone();
        for v in &order {
            let d = s.delta_with_vote(v.clone());
            s.apply_delta(&g.params, &d);
        }
        assert_eq!(
            s.votes[&(g.vk("bob"), p)],
            winner,
            "higher signature bytes must win"
        );
    }

    // Delegations likewise.
    let a = Delegation::create(&g.params, sk, 9, Some(g.vk("alice")));
    let b = Delegation::create(&g.params, sk, 9, Some(g.vk("carol")));
    let c = Delegation::create(&g.params, sk, 9, None);
    let winner = [a.clone(), b.clone(), c.clone()]
        .into_iter()
        .max_by_key(|d| d.sig)
        .unwrap();
    for order in permutations(&[a, b, c]) {
        let mut s = g.state.clone();
        for d in &order {
            let delta = s.delta_with_delegation(d.clone());
            s.apply_delta(&g.params, &delta);
        }
        assert_eq!(s.delegations[&g.vk("bob")], winner);
    }
}

#[test]
fn equal_seq_conflict_across_replicas_converges_through_state_merge() {
    let (g, p) = base();
    let sk = g.sk("bob");
    let yes = Vote::create(&g.params, sk, p, 9, Some(Yes));
    let no = Vote::create(&g.params, sk, p, 9, Some(No));
    let mut r1 = g.state.clone();
    let mut r2 = g.state.clone();
    r1.votes.insert((yes.voter, p), yes);
    r2.votes.insert((no.voter, p), no);
    let (b1, b2) = (r1.to_bytes(), r2.to_bytes());
    let m12 = update(&g.params, &b1, &[&b2], &[]).unwrap();
    let m21 = update(&g.params, &b2, &[&b1], &[]).unwrap();
    assert_eq!(m12, m21);
    // And through summary/delta both ways.
    let d12 = r2.delta_for(&r1.summary()).unwrap();
    let d21 = r1.delta_for(&r2.summary()).unwrap();
    let x = update(&g.params, &b1, &[], &[&d12.to_bytes()]).unwrap();
    let y = update(&g.params, &b2, &[], &[&d21.to_bytes()]).unwrap();
    assert_eq!(x, y);
    assert_eq!(x, m12);
}

#[test]
fn next_seq_always_moves_forward() {
    // Nothing held: the clock.
    assert_eq!(next_seq(None, 1_700_000_000_000), 1_700_000_000_000);
    assert_eq!(next_seq(None, 0), 0);
    // Held value ahead of the clock (clock skew): one past it.
    assert_eq!(next_seq(Some(50), 10), 51);
    // Clock ahead of the held value: the clock.
    assert_eq!(next_seq(Some(10), 1000), 1000);
    // Never overflows.
    assert_eq!(next_seq(Some(u64::MAX), 5), u64::MAX);
}

#[test]
fn a_stale_client_still_wins_with_next_seq() {
    let (mut g, p) = base();
    let t0 = 1_700_000_000_000u64;
    // Another device already wrote a vote at time t0.
    let sk = g.sk("bob").clone();
    do_vote(&g.params, &sk, &mut g.state, p, t0, Some(Yes));
    assert_eq!(g.state.vote_seq(&g.vk("bob"), &p), Some(t0));

    // A stale client holds an old seq but has a later clock: it still overrides.
    let seq = next_seq(Some(3), t0 + 5);
    let v = Vote::create(&g.params, &sk, p, seq, Some(No));
    let d = g.state.delta_with_vote(v);
    g.state.apply_delta(&g.params, &d);
    assert_eq!(g.state.votes[&(g.vk("bob"), p)].choice, Some(No));

    // Same for delegations, with a client whose clock is behind what the state holds: it
    // reads the held seq from the state it fetched and moves one past it.
    let alice = g.vk("alice");
    do_delegate(&g.params, &sk, &mut g.state, t0, Some(alice));
    let held = g.state.delegation_seq(&g.vk("bob"));
    let seq = next_seq(held, 1);
    assert_eq!(seq, t0 + 1);
    let del = Delegation::create(&g.params, &sk, seq, None);
    let d = GroupDelta {
        delegations: vec![del],
        members: vec![],
        ..Default::default()
    };
    assert_eq!(g.state.apply_delta(&g.params, &d), 0);
    assert_eq!(g.state.delegations[&g.vk("bob")].target, None);
}
