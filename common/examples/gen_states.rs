#![allow(
    clippy::type_complexity,
    clippy::needless_range_loop,
    clippy::inconsistent_digit_grouping
)]
//! Emits `params.bin` and three valid, divergent group states (`s1.bin`,
//! `s2.bin`, `s3.bin`) for `fdev verify-merge`. Deterministic.
//!
//! Usage: cargo run -p ld-common --example gen_states -- <output dir>
//!
//! The three states fork from one ancestor. s2 and s3 both hold many
//! proposals by the same author, so merging them exercises the per-author cap
//! and the vote cascade; s2 holds a delegation cycle and a withdrawn vote.

#[path = "../tests/support/mod.rs"]
mod support;

use ld_common::state::GroupState;
use ld_common::Choice::{No, Yes};
use std::path::PathBuf;
use support::*;

fn main() {
    let out: PathBuf = std::env::args()
        .nth(1)
        .expect("usage: gen_states <output dir>")
        .into();
    std::fs::create_dir_all(&out).expect("create output dir");

    let names = ["alice", "bob", "carol", "dave", "erin", "frank"];
    let mut g = Group::seeded(2026_12_02, &names);

    // Common ancestor.
    let p0 = g.propose("alice", 1_000, "Adopt the budget");
    let p1 = g.propose("bob", 2_000, "Change the meeting day");
    g.delegate("alice", Some("bob"));
    g.delegate("bob", Some("carol"));
    g.vote("carol", p0, Some(Yes));
    g.vote("dave", p0, Some(No));
    let base = g.state.clone();

    // s1: more votes, a re-delegation.
    let mut s1 = Group {
        params: g.params,
        keys: g.keys.clone(),
        state: base.clone(),
    };
    s1.vote("erin", p1, Some(Yes));
    s1.vote("carol", p0, Some(No)); // changes her mind (higher seq)
    s1.delegate("dave", Some("erin"));
    let s1 = s1.state;

    // s2: a cycle, a withdrawn vote, and 20 proposals by frank.
    let mut s2 = Group {
        params: g.params,
        keys: g.keys.clone(),
        state: base.clone(),
    };
    s2.delegate("carol", Some("alice")); // alice -> bob -> carol -> alice
    s2.vote("frank", p0, Some(Yes));
    s2.vote("frank", p0, None); // withdrawn
    let mut frank_s2 = Vec::new();
    for i in 0..20u64 {
        frank_s2.push(s2.propose("frank", 10_000 + i * 2, &format!("frank s2 #{i}")));
    }
    s2.vote("erin", frank_s2[3], Some(Yes));
    s2.vote("dave", frank_s2[19], Some(No));
    let s2 = s2.state;

    // s3: 36 proposals by frank (the cap trims it to 32), interleaved in `created` with s2's.
    let mut s3 = Group {
        params: g.params,
        keys: g.keys.clone(),
        state: base.clone(),
    };
    let mut frank_s3 = Vec::new();
    for i in 0..36u64 {
        frank_s3.push(s3.propose("frank", 10_001 + i * 2, &format!("frank s3 #{i}")));
    }
    s3.vote("carol", frank_s3[0], Some(Yes));
    s3.vote("bob", p1, Some(No));
    let s3 = s3.state;

    for (name, s) in [("s1", &s1), ("s2", &s2), ("s3", &s3)] {
        GroupState::validate(&g.params, &s.to_bytes())
            .unwrap_or_else(|e| panic!("{name} is invalid: {e}"));
        std::fs::write(out.join(format!("{name}.bin")), s.to_bytes()).unwrap();
        eprintln!(
            "{name}: {} bytes, {} members, {} proposals, {} delegations, {} votes",
            s.to_bytes().len(),
            s.members.len(),
            s.proposals.len(),
            s.delegations.len(),
            s.votes.len()
        );
    }
    std::fs::write(out.join("params.bin"), g.params.to_bytes()).unwrap();
}
