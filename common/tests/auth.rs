#![allow(
    clippy::type_complexity,
    clippy::needless_range_loop,
    clippy::inconsistent_digit_grouping
)]
//! Authorization and tampering: every signed field is covered, nobody can
//! write another identity's records, records are bound to one group, and
//! anything the merge would rewrite is rejected by `validate`.

mod support;

use ed25519_dalek::SigningKey;
use ld_common::state::{update, GroupDelta, GroupState};
use ld_common::{
    sign, Choice, Delegation, GroupParams, MemberCert, Proposal, ProposalId, Sig, SignedMeta, Vk,
    Vote, MAX_BODY, MAX_GROUP_NAME, MAX_MEMBER_NAME, MAX_TITLE,
};
use rand::rngs::OsRng;
use support::*;

use Choice::{No, Yes};

struct Fx {
    g: Group,
    p1: ProposalId,
    p2: ProposalId,
    zed: Vk,
}

/// alice (owner), bob, carol; p1 by bob, p2 by carol; bob -> carol;
/// carol votes Yes on p1, bob votes No on p2. All valid.
fn fx() -> Fx {
    let mut g = Group::new(&["alice", "bob", "carol"]);
    let zed = g.outsider("zed");
    let p1 = g.propose("bob", 10, "first");
    let p2 = g.propose("carol", 20, "second");
    g.delegate("bob", Some("carol"));
    g.vote("carol", p1, Some(Yes));
    g.vote("bob", p2, Some(No));
    g.assert_valid();
    Fx { g, p1, p2, zed }
}

fn flip(sig: &Sig) -> Sig {
    let mut s = *sig;
    s.0[10] ^= 0x01;
    s
}

/// The mutated state must fail `validate` because of a signature, and `update`
/// must refuse it as an incoming state.
fn assert_state_rejected(g: &Group, mutated: &GroupState, what: &str) {
    let bytes = mutated.to_bytes();
    let err = GroupState::validate(&g.params, &bytes)
        .expect_err(&format!("{what}: validate accepted a tampered state"));
    assert!(
        err.contains("invalid"),
        "{what}: rejected for the wrong reason: {err}"
    );
    let cur = g.state.to_bytes();
    assert!(
        update(&g.params, &cur, &[&bytes], &[]).is_err(),
        "{what}: update accepted a tampered state"
    );
}

/// A delta carrying the tampered record is skipped and changes nothing.
fn assert_delta_skipped(g: &Group, d: GroupDelta, what: &str) {
    let mut s = g.state.clone();
    let skipped = s.apply_delta(&g.params, &d);
    assert!(
        skipped >= 1,
        "{what}: apply_delta did not skip the tampered record"
    );
    assert_eq!(s, g.state, "{what}: a skipped record changed the state");
    // And through the contract entry point.
    let out = update(&g.params, &g.state.to_bytes(), &[], &[&d.to_bytes()]).unwrap();
    assert_eq!(
        out,
        g.state.to_bytes(),
        "{what}: update applied a tampered record"
    );
}

#[test]
fn fixture_is_valid_and_untampered_records_verify() {
    let f = fx();
    assert!(f.g.state.meta.verify(&f.g.params));
    assert!(f.g.state.members.values().all(|c| c.verify(&f.g.params)));
    assert!(f.g.state.proposals.values().all(|p| p.verify(&f.g.params)));
    assert!(f
        .g
        .state
        .delegations
        .values()
        .all(|d| d.verify(&f.g.params)));
    assert!(f.g.state.votes.values().all(|v| v.verify(&f.g.params)));
}

#[test]
fn tampering_with_every_signed_field_of_the_meta_is_rejected() {
    let f = fx();
    let orig = f.g.state.meta.clone();
    let cases: Vec<(&str, Box<dyn Fn(&mut SignedMeta)>)> = vec![
        ("meta.name", Box::new(|m| m.name = "Other name".into())),
        ("meta.sig", Box::new(|m| m.sig = flip(&m.sig))),
    ];
    for (what, mutate) in cases {
        let mut m = orig.clone();
        mutate(&mut m);
        assert!(!m.verify(&f.g.params), "{what}: verify() passed");
        let mut s = f.g.state.clone();
        s.meta = m.clone();
        assert_state_rejected(&f.g, &s, what);
        assert_delta_skipped(
            &f.g,
            GroupDelta {
                meta: Some(m),
                ..Default::default()
            },
            what,
        );
    }
}

#[test]
fn tampering_with_every_signed_field_of_a_member_cert_is_rejected() {
    let f = fx();
    let orig = f.g.state.members[&f.g.vk("bob")].clone();
    let zed = f.zed;
    let cases: Vec<(&str, Box<dyn Fn(&mut MemberCert)>)> = vec![
        ("cert.member", Box::new(move |c| c.member = zed)),
        ("cert.name", Box::new(|c| c.name = "Robert".into())),
        ("cert.sig", Box::new(|c| c.sig = flip(&c.sig))),
    ];
    for (what, mutate) in cases {
        let mut c = orig.clone();
        mutate(&mut c);
        assert!(!c.verify(&f.g.params), "{what}: verify() passed");
        let mut s = f.g.state.clone();
        s.members.insert(c.member, c.clone()); // keyed consistently, so only the signature can stop it
        assert_state_rejected(&f.g, &s, what);
        assert_delta_skipped(
            &f.g,
            GroupDelta {
                members: vec![c],
                ..Default::default()
            },
            what,
        );
    }
}

#[test]
fn tampering_with_every_signed_field_of_a_proposal_is_rejected() {
    let f = fx();
    let orig = f.g.state.proposals[&f.p1].clone();
    let carol = f.g.vk("carol");
    let cases: Vec<(&str, Box<dyn Fn(&mut Proposal)>)> = vec![
        ("proposal.author", Box::new(move |p| p.author = carol)),
        ("proposal.created", Box::new(|p| p.created += 1)),
        ("proposal.title", Box::new(|p| p.title.push('!'))),
        ("proposal.body", Box::new(|p| p.body.push('!'))),
        ("proposal.sig", Box::new(|p| p.sig = flip(&p.sig))),
    ];
    for (what, mutate) in cases {
        let mut p = orig.clone();
        mutate(&mut p);
        assert!(!p.verify(&f.g.params), "{what}: verify() passed");
        let mut s = f.g.state.clone();
        s.proposals.insert(p.id(&f.g.params), p.clone()); // id recomputed, so only the signature can stop it
        assert_state_rejected(&f.g, &s, what);
        assert_delta_skipped(&f.g, f.g.state.delta_with_proposal(p), what);
    }
}

#[test]
fn tampering_with_every_signed_field_of_a_delegation_is_rejected() {
    let f = fx();
    let orig = f.g.state.delegations[&f.g.vk("bob")].clone();
    let (carol, alice) = (f.g.vk("carol"), f.g.vk("alice"));
    let cases: Vec<(&str, Box<dyn Fn(&mut Delegation)>)> = vec![
        (
            "delegation.delegator",
            Box::new(move |d| d.delegator = carol),
        ),
        ("delegation.seq", Box::new(|d| d.seq += 1)),
        (
            "delegation.target->other",
            Box::new(move |d| d.target = Some(alice)),
        ),
        ("delegation.target->none", Box::new(|d| d.target = None)),
        ("delegation.sig", Box::new(|d| d.sig = flip(&d.sig))),
    ];
    for (what, mutate) in cases {
        let mut d = orig.clone();
        mutate(&mut d);
        assert!(!d.verify(&f.g.params), "{what}: verify() passed");
        let mut s = f.g.state.clone();
        s.delegations.insert(d.delegator, d.clone());
        assert_state_rejected(&f.g, &s, what);
        assert_delta_skipped(&f.g, f.g.state.delta_with_delegation(d), what);
    }
}

#[test]
fn tampering_with_every_signed_field_of_a_vote_is_rejected() {
    let f = fx();
    let orig = f.g.state.votes[&(f.g.vk("carol"), f.p1)].clone();
    let (bob, p2) = (f.g.vk("bob"), f.p2);
    let cases: Vec<(&str, Box<dyn Fn(&mut Vote)>)> = vec![
        ("vote.voter", Box::new(move |v| v.voter = bob)),
        ("vote.proposal", Box::new(move |v| v.proposal = p2)),
        ("vote.seq", Box::new(|v| v.seq += 1)),
        ("vote.choice yes->no", Box::new(|v| v.choice = Some(No))),
        ("vote.choice yes->none", Box::new(|v| v.choice = None)),
        ("vote.sig", Box::new(|v| v.sig = flip(&v.sig))),
    ];
    for (what, mutate) in cases {
        let mut v = orig.clone();
        mutate(&mut v);
        assert!(!v.verify(&f.g.params), "{what}: verify() passed");
        let mut s = f.g.state.clone();
        s.votes.insert((v.voter, v.proposal), v.clone());
        assert_state_rejected(&f.g, &s, what);
        assert_delta_skipped(&f.g, f.g.state.delta_with_vote(v), what);
    }
}

#[test]
fn a_member_cannot_forge_another_members_vote_or_delegation() {
    let f = fx();
    let g = &f.g;
    let (bob_sk, carol) = (g.sk("bob"), g.vk("carol"));

    // Bob signs a vote that names Carol as the voter.
    let msg = Vote::signing_bytes(&g.params, &carol, &f.p2, 99, Some(No));
    let forged_vote = Vote {
        voter: carol,
        proposal: f.p2,
        seq: 99,
        choice: Some(No),
        sig: sign(bob_sk, &msg),
    };
    assert!(!forged_vote.verify(&g.params));
    let mut s = g.state.clone();
    s.votes.insert((carol, f.p2), forged_vote.clone());
    assert_state_rejected(g, &s, "forged vote");
    assert_delta_skipped(g, g.state.delta_with_vote(forged_vote), "forged vote");

    // Bob signs a delegation that names Carol as the delegator.
    let msg = Delegation::signing_bytes(&g.params, &carol, 99, Some(&g.vk("alice")));
    let forged = Delegation {
        delegator: carol,
        seq: 99,
        target: Some(g.vk("alice")),
        sig: sign(bob_sk, &msg),
    };
    assert!(!forged.verify(&g.params));
    let mut s = g.state.clone();
    s.delegations.insert(carol, forged.clone());
    assert_state_rejected(g, &s, "forged delegation");
    assert_delta_skipped(
        g,
        g.state.delta_with_delegation(forged),
        "forged delegation",
    );

    // Bob signs a proposal that names Carol as the author.
    let msg = Proposal::signing_bytes(&g.params, &carol, 5, "t", "b");
    let forged = Proposal {
        author: carol,
        created: 5,
        title: "t".into(),
        body: "b".into(),
        sig: sign(bob_sk, &msg),
    };
    assert!(!forged.verify(&g.params));
    assert_delta_skipped(g, g.state.delta_with_proposal(forged), "forged proposal");
}

#[test]
fn a_non_owner_cannot_admit_members_or_change_meta() {
    let mut f = fx();
    let eve = f.g.outsider("eve");
    let bob_sk = f.g.sk("bob").clone();
    let g = &f.g;

    // Bob (a member, not the owner) admits Eve.
    let cert = MemberCert::create(&g.params, &bob_sk, eve, "eve");
    assert!(!cert.verify(&g.params));
    let mut s = g.state.clone();
    s.members.insert(eve, cert.clone());
    assert_state_rejected(g, &s, "non-owner cert");
    assert_delta_skipped(
        g,
        GroupDelta {
            members: vec![cert],
            ..Default::default()
        },
        "non-owner cert",
    );

    // Eve self-admits with her own key.
    let eve_sk = g.sk("eve").clone();
    let cert = MemberCert::create(&g.params, &eve_sk, eve, "eve");
    assert!(!cert.verify(&g.params));
    assert_delta_skipped(
        g,
        GroupDelta {
            members: vec![cert],
            ..Default::default()
        },
        "self-admission",
    );

    // Bob rewrites the group name.
    let meta = SignedMeta::create(&g.params, &bob_sk, "Bob's group now");
    assert!(!meta.verify(&g.params));
    let mut s = g.state.clone();
    s.meta = meta.clone();
    assert_state_rejected(g, &s, "non-owner meta");
    assert_delta_skipped(
        g,
        GroupDelta {
            meta: Some(meta),
            ..Default::default()
        },
        "non-owner meta",
    );
}

#[test]
fn a_record_signed_for_group_a_is_rejected_in_group_b() {
    let f = fx();
    let a = &f.g;
    // Group B: same owner and members, different nonce.
    let params_b = GroupParams {
        owner: a.params.owner,
        nonce: [0xB0; 16],
    };
    assert_ne!(a.params, params_b);
    let owner_sk = a.owner_sk().clone();
    let mut b = GroupState::create(&params_b, &owner_sk, "The Group", "alice");
    for n in ["bob", "carol"] {
        let c = MemberCert::create(&params_b, &owner_sk, a.vk(n), n);
        assert_eq!(
            b.apply_delta(&params_b, &GroupState::delta_with_member(c)),
            0
        );
    }
    let base_b = b.clone();

    // Each of A's records, offered to B.
    assert!(!a.state.meta.verify(&params_b));
    assert!(a.state.members.values().all(|c| !c.verify(&params_b)));
    assert!(a.state.proposals.values().all(|p| !p.verify(&params_b)));
    assert!(a.state.delegations.values().all(|d| !d.verify(&params_b)));
    assert!(a.state.votes.values().all(|v| !v.verify(&params_b)));

    let whole = GroupDelta {
        meta: Some(a.state.meta.clone()),
        members: a.state.members.values().cloned().collect(),
        proposals: a.state.proposals.values().cloned().collect(),
        delegations: a.state.delegations.values().cloned().collect(),
        votes: a.state.votes.values().cloned().collect(),
    };
    let skipped = b.apply_delta(&params_b, &whole);
    assert_eq!(
        skipped,
        1 + 3 + 2 + 1 + 2,
        "every record of A must be skipped in B"
    );
    assert_eq!(b, base_b);

    // Whole-state replay is rejected too, in both directions.
    assert!(GroupState::validate(&params_b, &a.state.to_bytes()).is_err());
    assert!(update(&params_b, &base_b.to_bytes(), &[&a.state.to_bytes()], &[]).is_err());
    assert!(GroupState::validate(&a.params, &base_b.to_bytes()).is_err());

    // Different owner entirely.
    let other_owner = SigningKey::generate(&mut OsRng);
    let params_c = GroupParams {
        owner: Vk::from_signing_key(&other_owner),
        nonce: a.params.nonce,
    };
    assert!(GroupState::validate(&params_c, &a.state.to_bytes()).is_err());
}

#[test]
fn votes_by_non_members_and_for_absent_proposals_are_skipped_and_invalid() {
    let mut f = fx();
    let stranger = f.g.outsider("stranger");
    let g = &f.g;
    let stranger_sk = g.sk("stranger").clone();

    // Stranger (validly signed, but not a member) votes on an existing proposal.
    let v = Vote::create(&g.params, &stranger_sk, f.p1, 1, Some(Yes));
    assert!(v.verify(&g.params));
    let d = GroupDelta {
        votes: vec![v.clone()],
        ..Default::default()
    };
    let mut s = g.state.clone();
    assert_eq!(s.apply_delta(&g.params, &d), 1);
    assert_eq!(s, g.state);
    let mut bad = g.state.clone();
    bad.votes.insert((stranger, f.p1), v);
    assert!(GroupState::validate(&g.params, &bad.to_bytes()).is_err());

    // A member votes for a proposal that is not in the state.
    let ghost = ProposalId([7; 32]);
    let v = Vote::create(&g.params, g.sk("bob"), ghost, 1, Some(No));
    assert!(v.verify(&g.params));
    let d = GroupDelta {
        votes: vec![v.clone()],
        ..Default::default()
    };
    let mut s = g.state.clone();
    assert_eq!(s.apply_delta(&g.params, &d), 1);
    assert_eq!(s, g.state);
    let mut bad = g.state.clone();
    bad.votes.insert((g.vk("bob"), ghost), v);
    assert!(GroupState::validate(&g.params, &bad.to_bytes()).is_err());

    // Non-members cannot delegate or propose either.
    let del = Delegation::create(&g.params, &stranger_sk, 1, Some(g.vk("bob")));
    let prop = Proposal::create(&g.params, &stranger_sk, 1, "t", "b");
    let d = GroupDelta {
        delegations: vec![del.clone()],
        proposals: vec![prop.clone()],
        ..Default::default()
    };
    let mut s = g.state.clone();
    assert_eq!(s.apply_delta(&g.params, &d), 2);
    assert_eq!(s, g.state);
    let mut bad = g.state.clone();
    bad.delegations.insert(stranger, del);
    assert!(GroupState::validate(&g.params, &bad.to_bytes()).is_err());
    let mut bad = g.state.clone();
    bad.proposals.insert(prop.id(&g.params), prop);
    assert!(GroupState::validate(&g.params, &bad.to_bytes()).is_err());
}

#[test]
fn a_delta_may_carry_a_proposal_together_with_a_vote_on_it() {
    // Proposals are applied before votes inside a delta, so one holding both is accepted whole.
    let mut f = fx();
    let g = &mut f.g;
    let p = Proposal::create(&g.params, g.sk("carol"), 77, "new", "b");
    let pid = p.id(&g.params);
    let v = Vote::create(&g.params, g.sk("bob"), pid, 1, Some(Yes));
    let d = GroupDelta {
        members: vec![],
        proposals: vec![p],
        votes: vec![v],
        ..Default::default()
    };
    let params = g.params;
    assert_eq!(g.state.apply_delta(&params, &d), 0);
    g.assert_valid();
}

#[test]
fn oversize_text_is_rejected() {
    let f = fx();
    let g = &f.g;
    let owner = g.owner_sk().clone();
    let bob = g.sk("bob").clone();

    // Boundaries: exactly the maximum is accepted.
    let ok_title = "t".repeat(MAX_TITLE);
    let ok_body = "b".repeat(MAX_BODY);
    assert!(Proposal::create(&g.params, &bob, 1, &ok_title, &ok_body).verify(&g.params));
    assert!(SignedMeta::create(&g.params, &owner, &"n".repeat(MAX_GROUP_NAME)).verify(&g.params));
    assert!(
        MemberCert::create(&g.params, &owner, g.vk("bob"), &"n".repeat(MAX_MEMBER_NAME))
            .verify(&g.params)
    );

    // One byte over is rejected, though validly signed. Multi-byte text counts in bytes.
    let long_title = "t".repeat(MAX_TITLE + 1);
    let long_body = "b".repeat(MAX_BODY + 1);
    let wide_title = "é".repeat(MAX_TITLE / 2 + 1); // 61 chars, 122 bytes
    assert!(wide_title.chars().count() <= MAX_TITLE && wide_title.len() > MAX_TITLE);
    let proposals = [
        Proposal::create(&g.params, &bob, 1, &long_title, "b"),
        Proposal::create(&g.params, &bob, 1, "t", &long_body),
        Proposal::create(&g.params, &bob, 1, &wide_title, "b"),
    ];
    for (i, p) in proposals.into_iter().enumerate() {
        assert!(!p.verify(&g.params), "proposal {i}");
        let mut s = g.state.clone();
        s.proposals.insert(p.id(&g.params), p.clone());
        assert!(
            GroupState::validate(&g.params, &s.to_bytes()).is_err(),
            "proposal {i}"
        );
        assert_delta_skipped(g, g.state.delta_with_proposal(p), "oversize proposal");
    }

    let cert = MemberCert::create(
        &g.params,
        &owner,
        g.vk("bob"),
        &"n".repeat(MAX_MEMBER_NAME + 1),
    );
    assert!(!cert.verify(&g.params));
    let mut s = g.state.clone();
    s.members.insert(cert.member, cert.clone());
    assert!(GroupState::validate(&g.params, &s.to_bytes()).is_err());
    assert_delta_skipped(
        g,
        GroupDelta {
            members: vec![cert],
            ..Default::default()
        },
        "oversize member name",
    );

    let meta = SignedMeta::create(&g.params, &owner, &"n".repeat(MAX_GROUP_NAME + 1));
    assert!(!meta.verify(&g.params));
    let mut s = g.state.clone();
    s.meta = meta.clone();
    assert!(GroupState::validate(&g.params, &s.to_bytes()).is_err());
    assert_delta_skipped(
        g,
        GroupDelta {
            meta: Some(meta),
            ..Default::default()
        },
        "oversize group name",
    );
}

#[test]
fn non_canonical_encodings_are_rejected() {
    let f = fx();
    let g = &f.g;
    let good = g.state.to_bytes();
    assert!(GroupState::validate(&g.params, &good).is_ok());

    // Trailing bytes.
    let mut trailing = good.clone();
    trailing.push(0);
    assert!(
        GroupState::validate(&g.params, &trailing).is_err(),
        "trailing byte accepted"
    );
    assert!(update(&g.params, &good, &[&trailing], &[]).is_err());

    // Truncated and empty.
    assert!(GroupState::validate(&g.params, &good[..good.len() - 1]).is_err());
    assert!(GroupState::validate(&g.params, &[]).is_err());

    // Same content, map entries in a different order.
    let mut value: ciborium::value::Value = ciborium::from_reader(good.as_slice()).unwrap();
    let mut reordered = 0;
    if let ciborium::value::Value::Map(top) = &mut value {
        for (k, v) in top.iter_mut() {
            if matches!(k, ciborium::value::Value::Text(t) if t == "members" || t == "votes" || t == "proposals")
            {
                if let ciborium::value::Value::Map(entries) = v {
                    assert!(entries.len() >= 2);
                    entries.reverse();
                    reordered += 1;
                }
            }
        }
    } else {
        panic!("state is not a CBOR map");
    }
    assert_eq!(reordered, 3);
    let mut reencoded = Vec::new();
    ciborium::into_writer(&value, &mut reencoded).unwrap();
    assert_ne!(reencoded, good);
    // It still decodes to the very same state...
    assert_eq!(GroupState::decode(&reencoded).unwrap(), g.state);
    // ... and is still refused.
    let err = GroupState::validate(&g.params, &reencoded).unwrap_err();
    assert!(err.contains("canonical"), "{err}");

    // A map entry whose key does not match its record.
    let mut s = g.state.clone();
    let d = s.delegations.remove(&g.vk("bob")).unwrap();
    s.delegations.insert(g.vk("alice"), d);
    assert!(GroupState::validate(&g.params, &s.to_bytes()).is_err());

    let mut s = g.state.clone();
    let c = s.members.remove(&g.vk("bob")).unwrap();
    s.members.insert(g.vk("carol"), c);
    assert!(GroupState::validate(&g.params, &s.to_bytes()).is_err());

    let mut s = g.state.clone();
    let v = s.votes.remove(&(g.vk("carol"), f.p1)).unwrap();
    s.votes.insert((g.vk("carol"), f.p2), v);
    assert!(GroupState::validate(&g.params, &s.to_bytes()).is_err());

    let mut s = g.state.clone();
    let p = s.proposals.remove(&f.p1).unwrap();
    s.proposals.insert(ProposalId([1; 32]), p);
    assert!(GroupState::validate(&g.params, &s.to_bytes()).is_err());
}

#[test]
fn proposals_over_the_author_cap_are_not_a_valid_state() {
    let mut g = Group::new(&["alice", "bob"]);
    let bob = g.sk("bob").clone();
    let mut raw = g.state.clone();
    for i in 0..33u64 {
        let p = Proposal::create(&g.params, &bob, i, &format!("p{i}"), "b");
        raw.proposals.insert(p.id(&g.params), p);
    }
    let err = GroupState::validate(&g.params, &raw.to_bytes()).unwrap_err();
    assert!(err.contains("cap"), "{err}");
    // The same records through apply_delta are accepted and capped.
    let _ = g.propose("bob", 0, "x");
    let d = GroupDelta {
        proposals: raw.proposals.values().cloned().collect(),
        ..Default::default()
    };
    let params = g.params;
    assert_eq!(g.state.apply_delta(&params, &d), 0);
    assert_eq!(g.state.proposals.len(), 32);
    g.assert_valid();
}

#[test]
fn malformed_delta_and_summary_bytes_are_errors_not_panics() {
    let f = fx();
    let g = &f.g;
    assert!(GroupDelta::from_bytes(&[0xFF, 0x00, 0x13]).is_err());
    assert!(update(&g.params, &g.state.to_bytes(), &[], &[&[0xFF, 0x00]]).is_err());
    assert!(g.state.delta_for(&[1, 2, 3]).is_err());
    assert!(update(&g.params, b"not cbor", &[], &[]).is_err());
}
