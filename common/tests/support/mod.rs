//! Shared test fixtures: a group with named members (the first name is the
//! owner) and helpers that build records the way a real client does,
//! delivering them through the real `apply_delta` path.
#![allow(dead_code)]

use ed25519_dalek::SigningKey;
use ld_common::resolve::Tally;
use ld_common::state::{GroupDelta, GroupState};
use ld_common::{
    next_seq, tally, Choice, Delegation, GroupParams, MemberCert, Proposal, ProposalId, Vk, Vote,
};
use rand::rngs::{OsRng, StdRng};
use rand::{CryptoRng, RngCore, SeedableRng};
use std::collections::BTreeMap;

pub const NAMES: [&str; 8] = [
    "alice", "bob", "carol", "dave", "erin", "frank", "grace", "heidi",
];

pub fn assert_applied(skipped: usize, what: &str) {
    assert_eq!(skipped, 0, "setup delta was skipped: {what}");
}

/// Build and deliver a proposal. Returns its id (even if the cap evicted it).
pub fn do_propose(
    params: &GroupParams,
    sk: &SigningKey,
    st: &mut GroupState,
    created: u64,
    title: &str,
) -> ProposalId {
    let p = Proposal::create(params, sk, created, title, "body text");
    let id = p.id(params);
    let d = st.delta_with_proposal(p);
    assert_applied(st.apply_delta(params, &d), "proposal");
    id
}

pub fn do_vote(
    params: &GroupParams,
    sk: &SigningKey,
    st: &mut GroupState,
    pid: ProposalId,
    now: u64,
    choice: Option<Choice>,
) {
    let me = Vk::from_signing_key(sk);
    let seq = next_seq(st.vote_seq(&me, &pid), now);
    let v = Vote::create(params, sk, pid, seq, choice);
    let d = st.delta_with_vote(v);
    assert_applied(st.apply_delta(params, &d), "vote");
}

pub fn do_delegate(
    params: &GroupParams,
    sk: &SigningKey,
    st: &mut GroupState,
    now: u64,
    target: Option<Vk>,
) {
    let me = Vk::from_signing_key(sk);
    let seq = next_seq(st.delegation_seq(&me), now);
    let d = Delegation::create(params, sk, seq, target);
    let d = st.delta_with_delegation(d);
    assert_applied(st.apply_delta(params, &d), "delegation");
}

pub struct Group {
    pub params: GroupParams,
    pub keys: BTreeMap<String, SigningKey>,
    pub state: GroupState,
}

impl Group {
    /// Random keys. The first name is the owner; everyone listed is admitted.
    pub fn new<S: AsRef<str>>(names: &[S]) -> Group {
        Self::from_rng(&mut OsRng, names)
    }

    pub fn seeded<S: AsRef<str>>(seed: u64, names: &[S]) -> Group {
        Self::from_rng(&mut StdRng::seed_from_u64(seed), names)
    }

    pub fn from_rng<R: RngCore + CryptoRng, S: AsRef<str>>(rng: &mut R, names: &[S]) -> Group {
        assert!(!names.is_empty());
        let mut keys = BTreeMap::new();
        for n in names {
            keys.insert(n.as_ref().to_string(), SigningKey::generate(rng));
        }
        let owner = &keys[names[0].as_ref()];
        let mut nonce = [0u8; 16];
        rng.fill_bytes(&mut nonce);
        let params = GroupParams {
            owner: Vk::from_signing_key(owner),
            nonce,
        };
        let state = GroupState::create(&params, owner, "The Group", names[0].as_ref());
        let mut g = Group {
            params,
            keys,
            state,
        };
        for n in &names[1..] {
            g.admit(n.as_ref());
        }
        g
    }

    pub fn sk(&self, name: &str) -> &SigningKey {
        self.keys
            .get(name)
            .unwrap_or_else(|| panic!("no key for {name}"))
    }

    pub fn vk(&self, name: &str) -> Vk {
        Vk::from_signing_key(self.sk(name))
    }

    pub fn owner_sk(&self) -> &SigningKey {
        self.keys
            .values()
            .find(|k| Vk::from_signing_key(k) == self.params.owner)
            .expect("owner key")
    }

    /// A key that is never admitted.
    pub fn outsider(&mut self, name: &str) -> Vk {
        let sk = SigningKey::generate(&mut OsRng);
        let vk = Vk::from_signing_key(&sk);
        self.keys.insert(name.to_string(), sk);
        vk
    }

    pub fn admit(&mut self, name: &str) {
        let cert = MemberCert::create(&self.params, self.owner_sk(), self.vk(name), name);
        let d = GroupState::delta_with_member(cert);
        assert_applied(self.state.apply_delta(&self.params, &d), "member cert");
    }

    pub fn propose(&mut self, who: &str, created: u64, title: &str) -> ProposalId {
        let sk = self.sk(who).clone();
        do_propose(&self.params, &sk, &mut self.state, created, title)
    }

    pub fn vote(&mut self, who: &str, pid: ProposalId, choice: Option<Choice>) {
        let sk = self.sk(who).clone();
        do_vote(&self.params, &sk, &mut self.state, pid, 0, choice)
    }

    pub fn delegate(&mut self, who: &str, target: Option<&str>) {
        let sk = self.sk(who).clone();
        let t = target.map(|n| self.vk(n));
        do_delegate(&self.params, &sk, &mut self.state, 0, t)
    }

    pub fn tally(&self, pid: &ProposalId) -> Tally {
        tally(&self.state, pid)
    }

    /// (yes, no, unresolved)
    pub fn counts(&self, pid: &ProposalId) -> (u32, u32, u32) {
        let t = self.tally(pid);
        (t.yes, t.no, t.unresolved)
    }

    pub fn assert_valid(&self) {
        GroupState::validate(&self.params, &self.state.to_bytes())
            .expect("group state must be valid");
    }
}

pub fn delta_of_members(m: Vec<MemberCert>) -> GroupDelta {
    GroupDelta {
        members: m,
        ..Default::default()
    }
}

pub fn fuzz_cases() -> u64 {
    std::env::var("LD_FUZZ_CASES")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(200)
}
