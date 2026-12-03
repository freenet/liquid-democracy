#![allow(
    clippy::type_complexity,
    clippy::needless_range_loop,
    clippy::inconsistent_digit_grouping
)]
//! Merge laws and convergence, on exact bytes. `update` is the real
//! `update_state` logic; `GroupState::summary` / `delta_for` are the real
//! `summarize_state` / `get_state_delta`.
//!
//! The fuzzers are deterministic (seeded). `LD_FUZZ_CASES` raises the case
//! count (default 200).

mod support;

use ld_common::state::{update, GroupDelta, GroupState};
use ld_common::{
    Choice, Delegation, GroupParams, MemberCert, Proposal, ProposalId, SignedMeta, Vk, Vote,
    MAX_PROPOSALS_PER_AUTHOR,
};
use rand::rngs::StdRng;
use rand::seq::SliceRandom;
use rand::{Rng, SeedableRng};
use std::collections::{BTreeMap, BTreeSet};
use support::*;

// ---------------------------------------------------------------------------
// Pools of signed records, shared by the states of one case.
// ---------------------------------------------------------------------------

struct Pool {
    g: Group,
    metas: Vec<SignedMeta>,
    certs: Vec<Vec<MemberCert>>,
    proposals: Vec<Proposal>,
    delegations: Vec<Vec<Delegation>>,
    /// Grouped by (voter, proposal): every version of one record together.
    votes: Vec<Vec<Vote>>,
}

impl Pool {
    fn build(seed: u64) -> Pool {
        let mut rng = StdRng::seed_from_u64(seed.wrapping_mul(0x9E37_79B9).wrapping_add(17));
        let n = rng.gen_range(3..=6usize);
        let names: Vec<String> = (0..n).map(|i| format!("m{i}")).collect();
        let g = Group::from_rng(&mut rng, &names);
        let owner = g.owner_sk().clone();
        let params = g.params;

        let metas = ["alpha", "beta"]
            .iter()
            .map(|n| SignedMeta::create(&params, &owner, n))
            .collect();
        let certs = names
            .iter()
            .enumerate()
            .map(|(i, nm)| {
                (0..rng.gen_range(1..=2))
                    .map(|k| MemberCert::create(&params, &owner, g.vk(nm), &format!("n{i}-{k}")))
                    .collect()
            })
            .collect();

        let heavy = rng.gen_range(0..n);
        let mut proposals = Vec::new();
        for (i, nm) in names.iter().enumerate() {
            let count = if i == heavy {
                rng.gen_range(33..=38)
            } else {
                rng.gen_range(1..=3)
            };
            for j in 0..count {
                let created = rng.gen_range(0..40u64); // plenty of ties on `created`
                proposals.push(Proposal::create(
                    &params,
                    g.sk(nm),
                    created,
                    &format!("t{i}-{j}"),
                    "b",
                ));
            }
        }

        let delegations = names
            .iter()
            .map(|nm| {
                (0..3)
                    .map(|_| {
                        let target = match rng.gen_range(0..8) {
                            0 => None,
                            _ => Some(g.vk(&names[rng.gen_range(0..n)])),
                        };
                        Delegation::create(&params, g.sk(nm), rng.gen_range(0..4), target)
                    })
                    .collect()
            })
            .collect();

        let mut votes = Vec::new();
        for nm in &names {
            let mut picks: Vec<usize> = (0..proposals.len()).collect();
            picks.shuffle(&mut rng);
            for &pi in picks.iter().take(rng.gen_range(4..12)) {
                let pid = proposals[pi].id(&params);
                votes.push(
                    (0..2)
                        .map(|_| {
                            let c = match rng.gen_range(0..3) {
                                0 => None,
                                1 => Some(Choice::Yes),
                                _ => Some(Choice::No),
                            };
                            Vote::create(&params, g.sk(nm), pid, rng.gen_range(0..3), c)
                        })
                        .collect(),
                );
            }
        }
        Pool {
            g,
            metas,
            certs,
            proposals,
            delegations,
            votes,
        }
    }

    fn params(&self) -> GroupParams {
        self.g.params
    }

    /// A random VALID state: a random subset of the pool, with random older
    /// versions of records, built through the real `apply_delta` path (so
    /// caps and dependency rules are applied by the code under test).
    fn random_state(&self, rng: &mut StdRng) -> GroupState {
        let meta = self.metas[rng.gen_range(0..self.metas.len())].clone();
        let mut s = GroupState {
            meta,
            members: BTreeMap::new(),
            proposals: BTreeMap::new(),
            delegations: BTreeMap::new(),
            votes: BTreeMap::new(),
        };
        let dens: f64 = rng.gen_range(0.3..1.0);
        let mut d = GroupDelta::default();
        for variants in &self.certs {
            if rng.gen_bool(0.9) {
                d.members
                    .push(variants[rng.gen_range(0..variants.len())].clone());
            }
        }
        for p in &self.proposals {
            if rng.gen_bool(dens) {
                d.proposals.push(p.clone());
            }
        }
        for variants in &self.delegations {
            if rng.gen_bool(dens) {
                d.delegations
                    .push(variants[rng.gen_range(0..variants.len())].clone());
            }
        }
        for variants in &self.votes {
            if rng.gen_bool(dens * 0.6) {
                d.votes
                    .push(variants[rng.gen_range(0..variants.len())].clone());
            }
        }
        // Shuffle delivery order: the result must not depend on it.
        d.members.shuffle(rng);
        d.proposals.shuffle(rng);
        d.delegations.shuffle(rng);
        d.votes.shuffle(rng);
        s.apply_delta(&self.params(), &d);
        s
    }
}

fn merge(p: &GroupParams, a: &[u8], b: &[u8]) -> Vec<u8> {
    update(p, a, &[b], &[]).expect("merging two valid states cannot fail")
}

fn author_counts(states: &[&GroupState]) -> BTreeMap<Vk, usize> {
    let mut ids: BTreeMap<ProposalId, Vk> = BTreeMap::new();
    for s in states {
        for (id, p) in &s.proposals {
            ids.insert(*id, p.author);
        }
    }
    let mut out = BTreeMap::new();
    for a in ids.values() {
        *out.entry(*a).or_default() += 1;
    }
    out
}

#[derive(Default)]
struct Stats {
    cap_hit: usize,
    votes_dropped_by_cap: usize,
    non_trivial_merges: usize,
}

fn check_laws(
    p: &GroupParams,
    a: &GroupState,
    b: &GroupState,
    c: &GroupState,
    stats: &mut Stats,
    ctx: &str,
) {
    let (ab, bb, cb) = (a.to_bytes(), b.to_bytes(), c.to_bytes());
    for (n, s) in [("A", &ab), ("B", &bb), ("C", &cb)] {
        GroupState::validate(p, s)
            .unwrap_or_else(|e| panic!("{ctx}: generated state {n} invalid: {e}"));
    }

    // Idempotence.
    assert_eq!(merge(p, &ab, &ab), ab, "{ctx}: merge(A,A) != A");
    // Commutativity.
    let m_ab = merge(p, &ab, &bb);
    assert_eq!(m_ab, merge(p, &bb, &ab), "{ctx}: merge not commutative");
    // Emitted state passes validate_state.
    GroupState::validate(p, &m_ab)
        .unwrap_or_else(|e| panic!("{ctx}: merge(A,B) emitted an invalid state: {e}"));
    // Absorption.
    assert_eq!(merge(p, &m_ab, &bb), m_ab, "{ctx}: absorption fails");
    assert_eq!(
        merge(p, &m_ab, &ab),
        m_ab,
        "{ctx}: absorption fails (A side)"
    );
    // The merge is an upper bound: merging the result in again changes nothing, and it is a fixpoint.
    assert_eq!(
        merge(p, &m_ab, &m_ab),
        m_ab,
        "{ctx}: merge output is not a fixpoint"
    );
    // Strict associativity, on raw valid states.
    let m_bc = merge(p, &bb, &cb);
    let left = merge(p, &m_ab, &cb);
    let right = merge(p, &ab, &m_bc);
    assert_eq!(left, right, "{ctx}: merge not associative");
    GroupState::validate(p, &left)
        .unwrap_or_else(|e| panic!("{ctx}: three-way merge invalid: {e}"));
    // Several states in one update call agree with the fold.
    assert_eq!(
        update(p, &ab, &[&bb, &cb], &[]).unwrap(),
        left,
        "{ctx}: multi-state update differs from fold"
    );
    // Merge outputs are themselves inputs to the laws.
    assert_eq!(
        merge(p, &left, &m_ab),
        left,
        "{ctx}: absorption of a sub-merge fails"
    );
    assert_eq!(
        merge(p, &m_ab, &cb),
        merge(p, &cb, &m_ab),
        "{ctx}: merge output not commutative with C"
    );
    // Determinism.
    assert_eq!(
        merge(p, &ab, &bb),
        m_ab,
        "{ctx}: merge is not deterministic"
    );

    // Deltas: apply-twice == apply-once, and the delta path agrees with the state path.
    let sa = a.summary();
    let delta = b.delta_for(&sa).unwrap().to_bytes();
    let once = update(p, &ab, &[], &[&delta]).unwrap();
    let twice = update(p, &once, &[], &[&delta]).unwrap();
    assert_eq!(once, twice, "{ctx}: delta is not idempotent");
    GroupState::validate(p, &once).unwrap_or_else(|e| panic!("{ctx}: delta result invalid: {e}"));
    assert_eq!(
        once, m_ab,
        "{ctx}: path agreement: get_state_delta(B, summary(A)) applied to A != merge(A, B)"
    );
    let rev = a.delta_for(&b.summary()).unwrap().to_bytes();
    assert_eq!(
        update(p, &bb, &[], &[&rev]).unwrap(),
        m_ab,
        "{ctx}: path agreement (reverse)"
    );
    // Applying the delta to the merged state is a no-op.
    assert_eq!(
        update(p, &m_ab, &[], &[&delta]).unwrap(),
        m_ab,
        "{ctx}: delta not absorbed"
    );

    // Bookkeeping for the coverage assertions below.
    let merged = GroupState::decode(&m_ab).unwrap();
    let union = author_counts(&[a, b]);
    let after = author_counts(&[&merged]);
    for (author, n) in &union {
        if *n > MAX_PROPOSALS_PER_AUTHOR {
            stats.cap_hit += 1;
            assert_eq!(
                after[author], MAX_PROPOSALS_PER_AUTHOR,
                "{ctx}: cap not applied exactly"
            );
        }
    }
    let union_votes: BTreeSet<_> = a.votes.keys().chain(b.votes.keys()).collect();
    stats.votes_dropped_by_cap += union_votes
        .iter()
        .filter(|k| !merged.votes.contains_key(**k))
        .count();
    if m_ab != ab && m_ab != bb {
        stats.non_trivial_merges += 1;
    }
}

#[test]
fn merge_laws_hold_on_random_valid_states() {
    let cases = fuzz_cases();
    let mut stats = Stats::default();
    for seed in 0..cases {
        let pool = Pool::build(seed);
        let mut rng = StdRng::seed_from_u64(seed ^ 0xABCD_EF01);
        let p = pool.params();
        let (a, b, c) = (
            pool.random_state(&mut rng),
            pool.random_state(&mut rng),
            pool.random_state(&mut rng),
        );
        check_laws(&p, &a, &b, &c, &mut stats, &format!("seed {seed}"));
        // Edge shapes: an empty state (meta only) and a state against itself.
        let empty = GroupState {
            meta: a.meta.clone(),
            members: BTreeMap::new(),
            proposals: BTreeMap::new(),
            delegations: BTreeMap::new(),
            votes: BTreeMap::new(),
        };
        check_laws(
            &p,
            &empty,
            &a,
            &b,
            &mut stats,
            &format!("seed {seed} (empty)"),
        );
        check_laws(
            &p,
            &a,
            &a.clone(),
            &c,
            &mut stats,
            &format!("seed {seed} (duplicate)"),
        );
    }
    eprintln!(
        "merge law fuzzer: {cases} cases, cap path hit {} times, {} votes dropped through the cap/cascade, {} non-trivial merges",
        stats.cap_hit, stats.votes_dropped_by_cap, stats.non_trivial_merges
    );
    assert!(
        stats.cap_hit > 0,
        "the per-author cap path was never exercised"
    );
    assert!(
        stats.non_trivial_merges > 0,
        "no merge ever combined two different states"
    );
}

// ---------------------------------------------------------------------------
// Fork convergence through summary/delta rounds only.
// ---------------------------------------------------------------------------

fn random_ops(
    rng: &mut StdRng,
    g: &Group,
    names: &[String],
    st: &mut GroupState,
    heavy: Option<usize>,
    title_salt: u64,
) {
    let n_ops = rng.gen_range(4..14);
    let mut title_no = 0u64;
    for _ in 0..n_ops {
        let who = rng.gen_range(0..names.len());
        let sk = g.sk(&names[who]).clone();
        // A small clock, so concurrent writes on different replicas often collide on `seq`.
        let now = rng.gen_range(0..4u64);
        match rng.gen_range(0..10) {
            0..=4 => {
                let pids: Vec<ProposalId> = st.proposals.keys().copied().collect();
                if let Some(pid) = pids.choose(rng) {
                    let c = match rng.gen_range(0..3) {
                        0 => None,
                        1 => Some(Choice::Yes),
                        _ => Some(Choice::No),
                    };
                    do_vote(&g.params, &sk, st, *pid, now, c);
                }
            }
            5..=6 => {
                let target = if rng.gen_bool(0.2) {
                    None
                } else {
                    Some(g.vk(&names[rng.gen_range(0..names.len())]))
                };
                do_delegate(&g.params, &sk, st, now, target);
            }
            _ => {
                title_no += 1;
                let author = heavy.filter(|_| rng.gen_bool(0.6)).unwrap_or(who);
                let sk = g.sk(&names[author]).clone();
                do_propose(
                    &g.params,
                    &sk,
                    st,
                    rng.gen_range(0..60),
                    &format!("t{title_salt}-{title_no}"),
                );
            }
        }
    }
    // A cap-busting burst by one author on this replica.
    if let Some(h) = heavy {
        let sk = g.sk(&names[h]).clone();
        for _ in 0..rng.gen_range(0..22) {
            title_no += 1;
            do_propose(
                &g.params,
                &sk,
                st,
                rng.gen_range(0..60),
                &format!("b{title_salt}-{title_no}"),
            );
        }
    }
}

fn fork_case(seed: u64, replicas: usize) -> usize {
    let mut rng = StdRng::seed_from_u64(seed.wrapping_mul(0x1234_5677) ^ replicas as u64);
    let n = rng.gen_range(3..=6usize);
    let names: Vec<String> = (0..n).map(|i| format!("m{i}")).collect();
    let mut g = Group::from_rng(&mut rng, &names);
    // Common ancestor: a few proposals, votes, a delegation.
    for i in 0..rng.gen_range(2..5) {
        g.propose(
            &names[rng.gen_range(0..n)],
            rng.gen_range(0..60),
            &format!("base{i}"),
        );
    }
    let heavy = if rng.gen_bool(0.5) {
        Some(rng.gen_range(0..n))
    } else {
        None
    };
    let mut s0 = g.state.clone();
    random_ops(&mut rng, &g, &names, &mut s0, None, 0);
    let p = g.params;
    GroupState::validate(&p, &s0.to_bytes()).unwrap();

    let mut states: Vec<Vec<u8>> = Vec::new();
    for r in 0..replicas {
        let mut st = s0.clone();
        random_ops(&mut rng, &g, &names, &mut st, heavy, r as u64 + 1);
        GroupState::validate(&p, &st.to_bytes()).unwrap();
        states.push(st.to_bytes());
    }
    // What a full merge of everything would be.
    let mut expected = states[0].clone();
    for s in &states[1..] {
        expected = merge(&p, &expected, s);
    }

    let mut rounds = 0;
    loop {
        let snaps = states.clone();
        let mut any = false;
        for i in 0..replicas {
            let si = GroupState::decode(&snaps[i]).unwrap().summary();
            for j in 0..replicas {
                if i == j {
                    continue;
                }
                let d = GroupState::decode(&snaps[j])
                    .unwrap()
                    .delta_for(&si)
                    .unwrap();
                if !d.is_empty() {
                    any = true;
                    states[i] = update(&p, &states[i], &[], &[&d.to_bytes()]).unwrap();
                    GroupState::validate(&p, &states[i])
                        .expect("a delta round emitted an invalid state");
                }
            }
        }
        if !any {
            break;
        }
        rounds += 1;
        assert!(
            rounds <= 3,
            "seed {seed}, {replicas} replicas: still exchanging deltas after 3 rounds"
        );
    }
    for (i, s) in states.iter().enumerate() {
        assert_eq!(s, &states[0], "seed {seed}: replica {i} diverged");
    }
    assert_eq!(
        states[0], expected,
        "seed {seed}: converged state differs from the full merge"
    );
    // Converged peers hold fixpoints and send each other nothing.
    assert_eq!(merge(&p, &states[0], &states[0]), states[0]);
    rounds
}

#[test]
fn two_replicas_converge_through_summary_and_delta_rounds() {
    let mut max = 0;
    for seed in 0..fuzz_cases() {
        max = max.max(fork_case(seed, 2));
    }
    eprintln!("two-replica fork convergence: worst case {max} round(s) with changes");
}

#[test]
fn three_replicas_converge_through_summary_and_delta_rounds() {
    let mut max = 0;
    for seed in 0..fuzz_cases() {
        max = max.max(fork_case(seed, 3));
    }
    eprintln!("three-replica fork convergence: worst case {max} round(s) with changes");
}

#[test]
fn concurrent_votes_by_the_same_member_on_two_replicas_converge() {
    let mut g = Group::new(&["alice", "bob", "carol"]);
    let pid = g.propose("alice", 1, "p");
    let p = g.params;
    let bob = g.sk("bob").clone();
    // Same member, same clock reading (so same seq), opposite choices on each replica.
    let mut r1 = g.state.clone();
    let mut r2 = g.state.clone();
    do_vote(&p, &bob, &mut r1, pid, 5, Some(Choice::Yes));
    do_vote(&p, &bob, &mut r2, pid, 5, Some(Choice::No));
    assert_eq!(
        r1.vote_seq(&g.vk("bob"), &pid),
        r2.vote_seq(&g.vk("bob"), &pid)
    );
    let d12 = r2.delta_for(&r1.summary()).unwrap();
    let d21 = r1.delta_for(&r2.summary()).unwrap();
    assert!(!d12.is_empty() && !d21.is_empty());
    let a = update(&p, &r1.to_bytes(), &[], &[&d12.to_bytes()]).unwrap();
    let b = update(&p, &r2.to_bytes(), &[], &[&d21.to_bytes()]).unwrap();
    assert_eq!(a, b);
    let winner = r1.votes[&(g.vk("bob"), pid)]
        .clone()
        .max_by_sig(&r2.votes[&(g.vk("bob"), pid)]);
    assert_eq!(
        GroupState::decode(&a).unwrap().votes[&(g.vk("bob"), pid)],
        winner
    );
}

trait MaxBySig {
    fn max_by_sig(self, other: &Self) -> Self;
}
impl MaxBySig for Vote {
    fn max_by_sig(self, other: &Vote) -> Vote {
        if other.sig > self.sig {
            other.clone()
        } else {
            self
        }
    }
}

// ---------------------------------------------------------------------------
// Summary and delta size.
// ---------------------------------------------------------------------------

fn populated() -> Group {
    let names: Vec<String> = (0..8).map(|i| format!("m{i}")).collect();
    let mut g = Group::seeded(7, &names);
    let mut pids = Vec::new();
    for i in 0..6 {
        pids.push(g.propose(
            &names[i],
            i as u64,
            &format!("Proposal number {i}, with a realistic title"),
        ));
    }
    for i in 0..8 {
        g.delegate(&names[i], Some(&names[(i + 1) % 8]));
    }
    for (i, nm) in names.iter().enumerate() {
        for pid in pids.iter().take(1 + i % 4) {
            g.vote(
                nm,
                *pid,
                Some(if i % 2 == 0 { Choice::Yes } else { Choice::No }),
            );
        }
    }
    g.assert_valid();
    g
}

#[test]
fn an_up_to_date_peer_gets_a_zero_byte_delta() {
    let g = populated();
    let s = &g.state;
    let d = s.delta_for(&s.summary()).unwrap();
    assert!(d.is_empty());
    assert_eq!(d.to_bytes().len(), 0, "an empty delta must be zero bytes");
    // Zero bytes is a valid delta that changes nothing.
    assert_eq!(
        update(&g.params, &s.to_bytes(), &[], &[&[]]).unwrap(),
        s.to_bytes()
    );
    // An equal state built by a different route has an equal summary.
    let rebuilt = GroupState::decode(&s.to_bytes()).unwrap();
    assert!(s.delta_for(&rebuilt.summary()).unwrap().is_empty());
    // A peer that holds a superset of records gets nothing either.
    let mut ahead = s.clone();
    let mut g2 = Group {
        params: g.params,
        keys: g.keys.clone(),
        state: ahead.clone(),
    };
    let first = *g2.state.proposals.keys().next().unwrap();
    g2.vote("m3", first, Some(Choice::No));
    ahead = g2.state.clone();
    assert!(s.delta_for(&ahead.summary()).unwrap().len_records() <= 1);
    assert!(ahead.delta_for(&s.summary()).unwrap().len_records() >= 1);
}

trait LenRecords {
    fn len_records(&self) -> usize;
}
impl LenRecords for GroupDelta {
    fn len_records(&self) -> usize {
        self.meta.iter().count()
            + self.members.len()
            + self.proposals.len()
            + self.delegations.len()
            + self.votes.len()
    }
}

#[test]
fn the_summary_is_much_smaller_than_the_state_and_a_small_change_gives_a_small_delta() {
    let g = populated();
    let s = &g.state;
    let records = 1 + s.members.len() + s.proposals.len() + s.delegations.len() + s.votes.len();
    let summary = s.summary();
    assert_eq!(summary.len(), 16 * records, "16 bytes per record");
    let state = s.to_bytes();
    assert!(
        summary.len() * 8 < state.len(),
        "summary {} bytes vs state {} bytes: expected at least 8x smaller",
        summary.len(),
        state.len()
    );

    // One new vote: the delta is one record (plus nothing the peer already has).
    let mut after = g.state.clone();
    let pid = *after.proposals.keys().next().unwrap();
    let sk = g.sk("m5").clone();
    do_vote(&g.params, &sk, &mut after, pid, 99, Some(Choice::Yes));
    let d = after.delta_for(&summary).unwrap();
    assert_eq!(d.len_records(), 1);
    assert!(d.to_bytes().len() * 10 < after.to_bytes().len());

    // A peer with nothing gets everything.
    let all = s.delta_for(&[]).unwrap();
    assert_eq!(all.len_records(), records);
    let mut empty = GroupState {
        meta: s.meta.clone(),
        members: BTreeMap::new(),
        proposals: BTreeMap::new(),
        delegations: BTreeMap::new(),
        votes: BTreeMap::new(),
    };
    assert_eq!(empty.apply_delta(&g.params, &all), 0);
    assert_eq!(&empty, s);
}

// ---------------------------------------------------------------------------
// The per-author proposal cap.
// ---------------------------------------------------------------------------

fn expected_kept(all: &[(u64, ProposalId)]) -> BTreeSet<ProposalId> {
    let mut v = all.to_vec();
    v.sort();
    v.dedup();
    v.into_iter()
        .take(MAX_PROPOSALS_PER_AUTHOR)
        .map(|(_, id)| id)
        .collect()
}

#[test]
fn the_per_author_cap_keeps_exactly_the_32_smallest_and_drops_their_votes() {
    let mut g = Group::new(&["alice", "bob", "carol", "dave"]);
    let params = g.params;
    // Carol's proposals have the largest `created` of all, and carry votes: they must be untouched.
    let carols: Vec<ProposalId> = (0..5)
        .map(|i| g.propose("carol", 10_000 + i, &format!("c{i}")))
        .collect();
    for (i, c) in carols.iter().enumerate() {
        g.vote("alice", *c, Some(Choice::Yes));
        g.vote("dave", *c, if i % 2 == 0 { Some(Choice::No) } else { None });
    }

    // Bob fills exactly the cap with created = 100..132.
    let mut bobs: Vec<(u64, ProposalId)> = Vec::new();
    for i in 0..MAX_PROPOSALS_PER_AUTHOR as u64 {
        let created = 100 + i;
        let id = g.propose("bob", created, &format!("b{i}"));
        bobs.push((created, id));
    }
    assert_eq!(
        g.state
            .proposals
            .values()
            .filter(|p| p.author == g.vk("bob"))
            .count(),
        32
    );
    let newest_bob = bobs.last().unwrap().1; // created 131: the first to be evicted
    let oldest_bob = bobs[0].1;
    g.vote("carol", newest_bob, Some(Choice::Yes));
    g.vote("carol", oldest_bob, Some(Choice::No));
    g.vote("bob", newest_bob, Some(Choice::No));
    let carol_votes_before: Vec<_> = g
        .state
        .votes
        .values()
        .filter(|v| carols.contains(&v.proposal))
        .cloned()
        .collect();
    assert_eq!(carol_votes_before.len(), 10);

    // The 33rd proposal, larger than all kept ones, is dropped at once.
    let late = g.propose("bob", 5_000, "too late");
    assert!(!g.state.proposals.contains_key(&late));
    assert_eq!(
        g.state
            .proposals
            .values()
            .filter(|p| p.author == g.vk("bob"))
            .count(),
        32
    );
    g.assert_valid();

    // Now eight smaller ones push eight old ones out, newest first.
    let before_early = g.state.clone();
    for i in 0..8u64 {
        let id = g.propose("bob", i, &format!("early{i}"));
        bobs.push((i, id));
    }
    let kept = expected_kept(&bobs);
    let bob_now: BTreeSet<ProposalId> = g
        .state
        .proposals
        .iter()
        .filter(|(_, p)| p.author == g.vk("bob"))
        .map(|(id, _)| *id)
        .collect();
    assert_eq!(bob_now, kept, "exactly the 32 smallest (created, id)");
    assert!(!g.state.proposals.contains_key(&newest_bob));
    assert!(g.state.proposals.contains_key(&oldest_bob));
    // Votes on evicted proposals are gone; the others survive.
    assert!(!g.state.votes.contains_key(&(g.vk("carol"), newest_bob)));
    assert!(!g.state.votes.contains_key(&(g.vk("bob"), newest_bob)));
    assert!(g.state.votes.contains_key(&(g.vk("carol"), oldest_bob)));
    assert!(g
        .state
        .votes
        .values()
        .all(|v| g.state.proposals.contains_key(&v.proposal)));
    // Other authors untouched.
    for c in &carols {
        assert!(g.state.proposals.contains_key(c));
    }
    let carol_votes_after: Vec<_> = g
        .state
        .votes
        .values()
        .filter(|v| carols.contains(&v.proposal))
        .cloned()
        .collect();
    assert_eq!(carol_votes_after, carol_votes_before);
    g.assert_valid();

    // The same outcome through whole-state merges, in either order.
    let mut members_only = g.state.clone();
    members_only.proposals.clear();
    members_only.votes.clear();
    members_only.delegations.clear();
    let mut newer = Group {
        params,
        keys: g.keys.clone(),
        state: members_only,
    };
    for i in 0..8u64 {
        newer.propose("bob", i, &format!("early{i}"));
    }
    let (x, y) = (before_early.to_bytes(), newer.state.to_bytes());
    let want = g.state.to_bytes();
    assert_eq!(merge(&params, &x, &y), want);
    assert_eq!(merge(&params, &y, &x), want);
}

#[test]
fn cap_outcome_is_independent_of_arrival_order_and_ties() {
    // Forty proposals by one author with many equal `created` values, in several shuffled orders.
    let g = Group::new(&["alice", "bob"]);
    let params = g.params;
    let bob = g.sk("bob").clone();
    let props: Vec<Proposal> = (0..40u64)
        .map(|i| Proposal::create(&params, &bob, i % 7, &format!("tie{i}"), "b"))
        .collect();
    let all: Vec<(u64, ProposalId)> = props.iter().map(|p| (p.created, p.id(&params))).collect();
    let kept = expected_kept(&all);
    assert_eq!(kept.len(), 32);

    let base = g.state.clone();
    let mut results = BTreeSet::new();
    for seed in 0..12u64 {
        let mut order = props.clone();
        order.shuffle(&mut StdRng::seed_from_u64(seed));

        // One big delta.
        let mut s = base.clone();
        let d = GroupDelta {
            proposals: order.clone(),
            ..Default::default()
        };
        assert_eq!(s.apply_delta(&params, &d), 0);
        // One proposal at a time.
        let mut t = base.clone();
        for p in &order {
            t.apply_delta(
                &params,
                &GroupDelta {
                    proposals: vec![p.clone()],
                    ..Default::default()
                },
            );
        }
        // Two halves merged as whole states.
        let (h1, h2) = order.split_at(20);
        let mut a = base.clone();
        a.apply_delta(
            &params,
            &GroupDelta {
                proposals: h1.to_vec(),
                ..Default::default()
            },
        );
        let mut b = base.clone();
        b.apply_delta(
            &params,
            &GroupDelta {
                proposals: h2.to_vec(),
                ..Default::default()
            },
        );
        let m = merge(&params, &a.to_bytes(), &b.to_bytes());

        for bytes in [s.to_bytes(), t.to_bytes(), m] {
            let st = GroupState::validate(&params, &bytes).unwrap();
            let got: BTreeSet<ProposalId> = st.proposals.keys().copied().collect();
            assert_eq!(got, kept);
            results.insert(bytes);
        }
    }
    assert_eq!(results.len(), 1, "every route must produce identical bytes");
    g.assert_valid();
}
