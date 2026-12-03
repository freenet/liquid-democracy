//! Output formatting for `show` and `watch`. Pure: state in, text or JSON out.
//! All counts come from `ld_common::tally`; nothing is computed here.

use ld_common::{tally, Choice, GroupParams, GroupState, Vk};
use serde_json::{json, Value};

pub fn choice_name(c: Choice) -> &'static str {
    match c {
        Choice::Yes => "Yes",
        Choice::No => "No",
    }
}

fn member_name(state: &GroupState, vk: &Vk) -> String {
    match state.members.get(vk) {
        Some(c) => c.name.clone(),
        None => format!("{} (not a member)", vk.short()),
    }
}

/// Where a member's delegation points, if it points anywhere.
fn delegation_target(state: &GroupState, vk: &Vk) -> Option<Vk> {
    state.delegations.get(vk).and_then(|d| d.target)
}

pub fn tally_line(state: &GroupState, id: &ld_common::ProposalId) -> String {
    let t = tally(state, id);
    format!(
        "{}: Yes {} / No {} / Not counted {} (eligible {})",
        state.proposals[id].title, t.yes, t.no, t.unresolved, t.eligible
    )
}

pub fn show_json(params: &GroupParams, state: &GroupState) -> Value {
    let members: Vec<Value> = state
        .members
        .iter()
        .map(|(vk, cert)| {
            let target = delegation_target(state, vk);
            json!({
                "name": cert.name,
                "key": vk.to_base58(),
                "delegates_to": target.map(|t| json!({
                    "name": state.members.get(&t).map(|c| c.name.clone()),
                    "key": t.to_base58(),
                })),
            })
        })
        .collect();
    let proposals: Vec<Value> = state
        .proposals
        .iter()
        .map(|(id, p)| {
            let t = tally(state, id);
            let direct: Vec<Value> = t
                .weight
                .iter()
                .map(|(vk, w)| {
                    let choice = state.votes.get(&(*vk, *id)).and_then(|v| v.choice);
                    json!({
                        "name": member_name(state, vk),
                        "key": vk.to_base58(),
                        "choice": choice.map(choice_name),
                        "weight": w,
                    })
                })
                .collect();
            json!({
                "id": id.to_base58(),
                "title": p.title,
                "body": p.body,
                "author": member_name(state, &p.author),
                "created": p.created,
                "yes": t.yes,
                "no": t.no,
                "not_counted": t.unresolved,
                "eligible": t.eligible,
                "direct_voters": direct,
            })
        })
        .collect();
    json!({
        "group_link": params.to_link(),
        "name": state.meta.name,
        "owner": member_name(state, &params.owner),
        "members": members,
        "proposals": proposals,
    })
}

pub fn show_text(params: &GroupParams, state: &GroupState) -> String {
    let mut out = String::new();
    out.push_str(&format!("Group: {}\n", state.meta.name));
    out.push_str(&format!("Owner: {}\n", member_name(state, &params.owner)));
    out.push_str(&format!("\nMembers ({}):\n", state.members.len()));
    let width = state
        .members
        .values()
        .map(|c| c.name.chars().count())
        .max()
        .unwrap_or(0);
    for (vk, cert) in &state.members {
        let deleg = match delegation_target(state, vk) {
            Some(t) => format!("delegates to {}", member_name(state, &t)),
            None => "no delegation".to_string(),
        };
        out.push_str(&format!(
            "  {:<width$}  [{}]  {}\n",
            cert.name,
            vk.short(),
            deleg,
            width = width
        ));
    }
    out.push_str(&format!("\nProposals ({}):\n", state.proposals.len()));
    for (id, p) in &state.proposals {
        let t = tally(state, id);
        out.push_str(&format!("  {}\n", p.title));
        out.push_str(&format!("    id: {}\n", id.to_base58()));
        out.push_str(&format!("    by {}\n", member_name(state, &p.author)));
        if !p.body.is_empty() {
            out.push_str(&format!("    {}\n", p.body));
        }
        out.push_str(&format!(
            "    Yes {}   No {}   Not counted {}   (eligible {})\n",
            t.yes, t.no, t.unresolved, t.eligible
        ));
        if t.weight.is_empty() {
            out.push_str("    direct voters: none\n");
        } else {
            out.push_str("    direct voters:\n");
            for (vk, w) in &t.weight {
                let choice = state
                    .votes
                    .get(&(*vk, *id))
                    .and_then(|v| v.choice)
                    .map(choice_name)
                    .unwrap_or("?");
                out.push_str(&format!(
                    "      {} voted {}, weight {}\n",
                    member_name(state, vk),
                    choice,
                    w
                ));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lookup::testutil::*;
    use ld_common::{Delegation, Vote};

    /// Carol(1) owner, Alice(2) author, Bob(3). Alice delegates to Bob, Bob votes Yes.
    fn scenario() -> (GroupParams, GroupState, ld_common::ProposalId) {
        let p = params();
        let mut s = state(false);
        let id = *s.proposals.keys().next().unwrap();
        let d = Delegation::create(&p, &sk(2), 5, Some(Vk::from_signing_key(&sk(3))));
        s.delegations.insert(d.delegator, d);
        let v = Vote::create(&p, &sk(3), id, 6, Some(Choice::Yes));
        s.votes.insert((v.voter, id), v);
        (p, s, id)
    }

    #[test]
    fn json_counts_and_weights() {
        let (p, s, id) = scenario();
        let j = show_json(&p, &s);
        let prop = j["proposals"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["id"] == id.to_base58())
            .unwrap();
        assert_eq!(prop["yes"], 2);
        assert_eq!(prop["no"], 0);
        assert_eq!(prop["not_counted"], 1);
        assert_eq!(prop["eligible"], 3);
        assert_eq!(prop["direct_voters"][0]["name"], "Bob");
        assert_eq!(prop["direct_voters"][0]["weight"], 2);
        let alice = j["members"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["name"] == "Alice")
            .unwrap();
        assert_eq!(alice["delegates_to"]["name"], "Bob");
        assert_eq!(j["name"], "Garden");
    }

    #[test]
    fn text_mentions_everything_asked_for() {
        let (p, s, id) = scenario();
        let t = show_text(&p, &s);
        assert!(t.contains("Group: Garden"));
        assert!(t.contains("delegates to Bob"));
        assert!(
            t.contains("Yes 2   No 0   Not counted 1   (eligible 3)"),
            "{t}"
        );
        assert!(t.contains("Bob voted Yes, weight 2"), "{t}");
        assert!(t.contains(&id.to_base58()));
    }

    #[test]
    fn tally_line_is_one_line() {
        let (_, s, id) = scenario();
        let l = tally_line(&s, &id);
        assert!(!l.contains('\n'));
        assert!(l.contains("Yes 2 / No 0 / Not counted 1 (eligible 3)"));
    }
}
