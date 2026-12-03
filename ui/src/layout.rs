//! The delegation picture: pure geometry and styling, computed from a group's
//! state. No DOM, no signals, so it is covered by native unit tests.
//!
//! Members sit evenly on a circle (the Freenet ring motif), ordered by name,
//! so a node's position depends only on who the members are. Votes and
//! delegations change styles and sizes, never positions. The view box depends
//! only on the members' names and the density, so it does not jump either.
//!
//! Every vote fact comes from `ld_common` (`tally`, `resolve_member`,
//! `delegate_of`); nothing here decides who counts.

use ld_common::resolve::{delegate_of, direct_vote, resolve_member};
use ld_common::{tally, Choice, GroupState, Outcome, ProposalId, Vk};
use std::f32::consts::PI;

/// Radius of a node with weight 1.
pub const BASE_R: f32 = 14.0;
/// The largest radius a node can grow to (weight is capped for sizing only).
pub const MAX_R: f32 = BASE_R * 2.2;
const NAME_MAX_CHARS: usize = 12;
const NAME_MAX_CHARS_NARROW: usize = 7;
const VIA_MAX_CHARS: usize = 8;
const ARROW_HEAD_LEN: f32 = 9.0;
const ARROW_HEAD_HALF_WIDTH: f32 = 4.5;
/// Gap between an arrow and the node it touches.
const ARROW_GAP: f32 = 3.0;
/// Free space kept between two neighbouring nodes at their largest.
const NODE_GAP: f32 = 4.0;
/// Average glyph width as a fraction of the font size (slightly over for sans text).
const GLYPH_W: f32 = 0.56;

/// How much room the picture has. `Narrow` is for phones: larger type in the
/// view box, shorter names and shorter second lines, so the labels stay readable
/// when the whole picture is scaled down to the screen.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Density {
    Wide,
    Narrow,
}

impl Density {
    fn name_px(self) -> f32 {
        match self {
            Density::Wide => 13.0,
            Density::Narrow => 22.0,
        }
    }
    fn sub_px(self) -> f32 {
        match self {
            Density::Wide => 12.0,
            Density::Narrow => 19.0,
        }
    }
    fn name_chars(self) -> usize {
        match self {
            Density::Wide => NAME_MAX_CHARS,
            Density::Narrow => NAME_MAX_CHARS_NARROW,
        }
    }
    /// The longest second line the layout reserves room for.
    fn sub_reserve_chars(self) -> usize {
        match self {
            Density::Wide => 16,
            Density::Narrow => 8,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NodeKind {
    /// No proposal selected.
    Plain,
    /// Voted Yes directly.
    DirectYes,
    /// Voted No directly.
    DirectNo,
    /// Did not vote; the vote is counted through a delegation chain.
    CountedYes,
    CountedNo,
    /// The member's vote is not counted (chain ends with nobody voting, or loops).
    NotCounted,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ArrowStyle {
    /// No proposal selected.
    Neutral,
    /// Part of a counted chain: solid, in the colour of the vote it carries.
    Counted(Choice),
    /// The delegator voted directly, so this delegation is not used here.
    Overridden,
    /// The delegator's chain loops: grey.
    Cycle,
    /// The delegator's chain ends with nobody voting: muted, dotted.
    Unresolved,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Anchor {
    Start,
    Middle,
    End,
}

#[derive(Clone, PartialEq, Debug)]
pub struct NodeLayout {
    pub id: Vk,
    pub name: String,
    /// Name shortened for the picture.
    pub label: String,
    pub cx: f32,
    pub cy: f32,
    pub r: f32,
    pub kind: NodeKind,
    pub weight: u32,
    pub is_me: bool,
    pub label_x: f32,
    pub name_y: f32,
    pub anchor: Anchor,
    /// Second label line: the vote and where it comes from. `None` with no proposal.
    pub sub_label: Option<String>,
    pub sub_y: f32,
    /// Hover text with the full story for this member.
    pub title: String,
}

#[derive(Clone, PartialEq, Debug)]
pub struct ArrowLayout {
    pub from: Vk,
    pub to: Vk,
    /// SVG path data for the line (stops where the arrowhead starts).
    pub path: String,
    /// SVG polygon points for the arrowhead.
    pub head: String,
    pub style: ArrowStyle,
    pub title: String,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Layout {
    /// (min-x, min-y, width, height) for the SVG viewBox, fitted to the real
    /// extents of the nodes and their labels.
    pub view_box: (f32, f32, f32, f32),
    pub ring_r: f32,
    /// Font sizes, in view-box units.
    pub name_px: f32,
    pub sub_px: f32,
    pub nodes: Vec<NodeLayout>,
    pub arrows: Vec<ArrowLayout>,
}

/// Centre distance between neighbouring nodes on a ring of radius `ring_r`.
fn spacing(ring_r: f32, n: usize) -> f32 {
    if n < 2 {
        return f32::INFINITY;
    }
    2.0 * ring_r * (PI / n as f32).sin()
}

/// Ring radius: grows with the member count, and is never so small that two
/// neighbouring weight-1 nodes cannot sit apart.
fn ring_radius(n: usize, density: Density) -> f32 {
    let nice = (70.0 + 10.0 * n as f32).clamp(110.0, 180.0);
    // On a phone the labels are what limits the scale, so the ring is drawn tighter.
    let nice = if density == Density::Narrow {
        nice * 0.8
    } else {
        nice
    };
    if n < 2 {
        return nice;
    }
    let least = (2.0 * BASE_R + 2.0 * NODE_GAP) / (2.0 * (PI / n as f32).sin());
    nice.max(least)
}

/// The largest radius a node may have so it cannot touch its neighbours,
/// whatever the neighbours' weights.
fn node_r_limit(ring_r: f32, n: usize) -> f32 {
    ((spacing(ring_r, n) - NODE_GAP) / 2.0).clamp(BASE_R, MAX_R)
}

fn shorten(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
        out.push('\u{2026}');
        out
    }
}

fn r_for_weight(w: u32) -> f32 {
    (BASE_R * (w.max(1) as f32).sqrt()).min(MAX_R)
}

fn choice_word(c: Choice) -> &'static str {
    match c {
        Choice::Yes => "Yes",
        Choice::No => "No",
    }
}

fn pt(x: f32, y: f32) -> String {
    format!("{:.1} {:.1}", x, y)
}

fn text_w(chars: usize, px: f32) -> f32 {
    chars as f32 * px * GLYPH_W
}

/// Members in picture order: by name (case-insensitive), then key.
pub fn ordered_members(state: &GroupState) -> Vec<Vk> {
    let mut v: Vec<(String, Vk)> = state
        .members
        .values()
        .map(|c| (c.name.to_lowercase(), c.member))
        .collect();
    v.sort();
    v.into_iter().map(|(_, vk)| vk).collect()
}

fn name_of(state: &GroupState, vk: &Vk) -> String {
    state
        .members
        .get(vk)
        .map(|c| c.name.clone())
        .unwrap_or_else(|| vk.short())
}

/// The name drawn beside a node.
fn label_for(name: &str, is_me: bool, density: Density) -> String {
    match (density, is_me) {
        (Density::Narrow, true) => "You".to_string(),
        (_, true) => format!("{} (you)", shorten(name, density.name_chars())),
        (_, false) => shorten(name, density.name_chars()),
    }
}

/// Compute the picture. `selected` is the proposal being shown, if any; `me`
/// is this user's key, if known.
pub fn compute(
    state: &GroupState,
    selected: Option<&ProposalId>,
    me: Option<&Vk>,
    density: Density,
) -> Layout {
    let order = ordered_members(state);
    let n = order.len();
    let ring_r = ring_radius(n, density);
    let r_limit = node_r_limit(ring_r, n);
    let selected = selected.filter(|p| state.proposals.contains_key(*p));
    let t = selected.map(|p| tally(state, p));
    let narrow = density == Density::Narrow;

    let mut nodes = Vec::with_capacity(n);
    for (i, vk) in order.iter().enumerate() {
        let theta = -PI / 2.0 + 2.0 * PI * (i as f32) / (n.max(1) as f32);
        let (cos, sin) = (theta.cos(), theta.sin());
        let cx = ring_r * cos;
        let cy = ring_r * sin;
        let name = name_of(state, vk);

        let mut weight = 1u32;
        let mut kind = NodeKind::Plain;
        let mut sub_label = None;
        let mut title = name.clone();
        if let (Some(_), Some(t)) = (selected, t.as_ref()) {
            let res = &t.per_member[vk];
            match &res.outcome {
                Outcome::Counted { choice, voter } => {
                    if voter == vk {
                        weight = t.weight.get(vk).copied().unwrap_or(1);
                        kind = match choice {
                            Choice::Yes => NodeKind::DirectYes,
                            Choice::No => NodeKind::DirectNo,
                        };
                        let mark = match choice {
                            Choice::Yes => "\u{2713} Yes",
                            Choice::No => "\u{2717} No",
                        };
                        // Their delegation exists but is not used: say so without hover.
                        let overridden = delegate_of(state, vk).is_some_and(|d| d != *vk);
                        sub_label = Some(match (overridden, narrow) {
                            (false, _) => mark.to_string(),
                            (true, false) => format!("{mark} (own vote)"),
                            (true, true) => format!("{mark} (own)"),
                        });
                        title = format!(
                            "{name} voted {} directly. Their vote counts {} time{}.",
                            choice_word(*choice),
                            weight,
                            if weight == 1 { "" } else { "s" }
                        );
                    } else {
                        kind = match choice {
                            Choice::Yes => NodeKind::CountedYes,
                            Choice::No => NodeKind::CountedNo,
                        };
                        let via = name_of(state, voter);
                        sub_label = Some(if narrow {
                            choice_word(*choice).to_string()
                        } else {
                            format!(
                                "{} via {}",
                                choice_word(*choice),
                                shorten(&via, VIA_MAX_CHARS)
                            )
                        });
                        title = format!(
                            "{name} did not vote. Their vote goes to {via}, who voted {}.",
                            choice_word(*choice)
                        );
                    }
                }
                Outcome::NoVote => {
                    kind = NodeKind::NotCounted;
                    sub_label = Some(if narrow { "no vote" } else { "no vote yet" }.to_string());
                    title = format!("{name}: not counted (nobody in their chain has voted yet).");
                }
                Outcome::Cycle => {
                    kind = NodeKind::NotCounted;
                    sub_label = Some("loop".to_string());
                    title = format!("{name}: not counted (their delegations loop back).");
                }
            }
        }

        // Never wider than the room between neighbours: no two nodes touch.
        let r = r_for_weight(weight).min(r_limit);
        let is_me = me == Some(vk);
        let label = label_for(&name, is_me, density);

        // Labels sit outside the ring, pushed out by the node's own radius.
        let off = r + 12.0;
        let label_x = cx + cos * off;
        let ly = cy + sin * off;
        let anchor = if cos > 0.3 {
            Anchor::Start
        } else if cos < -0.3 {
            Anchor::End
        } else {
            Anchor::Middle
        };
        let has_sub = sub_label.is_some();
        let (np, sp) = (density.name_px(), density.sub_px());
        let (name_y, sub_y) = if sin < -0.3 && anchor == Anchor::Middle {
            // Above the node: the name sits over the second line.
            if has_sub {
                (ly - sp - 2.0, ly)
            } else {
                (ly, ly)
            }
        } else if sin > 0.3 && anchor == Anchor::Middle {
            (ly + np * 0.8, ly + np * 0.8 + sp + 2.0)
        } else if has_sub {
            (ly + 1.0, ly + sp + 3.0)
        } else {
            (ly + 5.0, ly + 5.0)
        };

        nodes.push(NodeLayout {
            id: *vk,
            name,
            label,
            cx,
            cy,
            r,
            kind,
            weight,
            is_me,
            label_x,
            name_y,
            anchor,
            sub_label,
            sub_y,
            title,
        });
    }

    let view_box = fit_view_box(&nodes, ring_r, r_limit, density);

    let mut arrows = Vec::new();
    for from in &order {
        let Some(to) = delegate_of(state, from) else {
            continue;
        };
        let a = nodes.iter().find(|n| n.id == *from).expect("member node");
        let b = nodes
            .iter()
            .find(|n| n.id == to)
            .expect("delegate is a member");
        let from_name = &a.name;
        let to_name = &b.name;

        let (style, title) = match selected {
            None => (
                ArrowStyle::Neutral,
                format!("{from_name} lets {to_name} vote for them"),
            ),
            Some(p) => {
                if direct_vote(state, from, p).is_some() {
                    (
                        ArrowStyle::Overridden,
                        format!(
                            "{from_name} voted directly, so the delegation to {to_name} is not used for this proposal."
                        ),
                    )
                } else {
                    match resolve_member(state, p, from).outcome {
                        Outcome::Counted { choice, .. } => (
                            ArrowStyle::Counted(choice),
                            format!(
                                "{from_name}'s vote passes to {to_name} and counts as {}.",
                                choice_word(choice)
                            ),
                        ),
                        Outcome::Cycle => (
                            ArrowStyle::Cycle,
                            format!("{from_name}'s delegations loop back, so their vote is not counted."),
                        ),
                        Outcome::NoVote => (
                            ArrowStyle::Unresolved,
                            format!("{from_name}'s vote passes to {to_name}, but nobody in the chain voted."),
                        ),
                    }
                }
            }
        };

        let (path, head) = if from == &to {
            self_loop(a)
        } else {
            chord(a, b)
        };
        arrows.push(ArrowLayout {
            from: *from,
            to,
            path,
            head,
            style,
            title,
        });
    }

    Layout {
        view_box,
        ring_r,
        name_px: density.name_px(),
        sub_px: density.sub_px(),
        nodes,
        arrows,
    }
}

/// The smallest box holding every node and the room reserved for its labels.
/// Uses the largest node radius and the longest second line, never the
/// current ones, so it does not change with votes.
fn fit_view_box(
    nodes: &[NodeLayout],
    ring_r: f32,
    r_limit: f32,
    density: Density,
) -> (f32, f32, f32, f32) {
    let (np, sp) = (density.name_px(), density.sub_px());
    let sub_w = text_w(density.sub_reserve_chars(), sp);
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    let mut grow = |x: f32, y: f32| {
        x0 = x0.min(x);
        y0 = y0.min(y);
        x1 = x1.max(x);
        y1 = y1.max(y);
    };
    // The ring is drawn too, so a lone member does not blow the picture up.
    grow(-ring_r, -ring_r);
    grow(ring_r, ring_r);
    for nd in nodes {
        let r = r_limit.max(nd.r);
        grow(nd.cx - r, nd.cy - r);
        grow(nd.cx + r, nd.cy + r);
        let (cos, sin) = (nd.cx / ring_r, nd.cy / ring_r);
        // Room for a self-delegation loop outside the node.
        grow(nd.cx + cos * (r + 46.0), nd.cy + sin * (r + 46.0));
        let w = text_w(nd.label.chars().count(), np).max(sub_w);
        let (lx, ly) = (nd.cx + cos * (r + 12.0), nd.cy + sin * (r + 12.0));
        let (left, right) = match nd.anchor {
            Anchor::Start => (lx, lx + w),
            Anchor::End => (lx - w, lx),
            Anchor::Middle => (lx - w / 2.0, lx + w / 2.0),
        };
        let (top, bottom) = if sin < -0.3 && nd.anchor == Anchor::Middle {
            (ly - sp - np - 4.0, ly + 4.0)
        } else if sin > 0.3 && nd.anchor == Anchor::Middle {
            (ly, ly + np * 0.8 + sp + 8.0)
        } else {
            (ly - np, ly + sp + 8.0)
        };
        grow(left, top);
        grow(right, bottom);
    }
    if x0 > x1 {
        return (-60.0, -60.0, 120.0, 120.0);
    }
    let pad = 6.0;
    (x0 - pad, y0 - pad, x1 - x0 + 2.0 * pad, y1 - y0 + 2.0 * pad)
}

/// What a small drawn swatch in the legend shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Swatch {
    ArrowNeutral,
    ArrowYes,
    ArrowNo,
    ArrowOverridden,
    ArrowCycle,
    ArrowUnresolved,
    NodeOne,
    NodeDirectYes,
    NodeDirectNo,
    NodeCountedYes,
    NodeCountedNo,
    NodeNotCounted,
    NodeWeight,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct LegendItem {
    pub swatch: Swatch,
    pub text: String,
}

/// The legend for this picture: only what is drawn in it.
pub fn legend(l: &Layout, proposal_shown: bool) -> Vec<LegendItem> {
    let item = |swatch, text: &str| LegendItem {
        swatch,
        text: text.to_string(),
    };
    let mut out = Vec::new();
    if !proposal_shown {
        if !l.arrows.is_empty() {
            out.push(item(
                Swatch::ArrowNeutral,
                "Arrow: lets that person vote for them",
            ));
        }
        return out;
    }
    let has_kind = |k: NodeKind| l.nodes.iter().any(|n| n.kind == k);
    let has_arrow = |s: ArrowStyle| l.arrows.iter().any(|a| a.style == s);
    if has_kind(NodeKind::DirectYes) {
        out.push(item(Swatch::NodeDirectYes, "\u{2713} Voted Yes"));
    }
    if has_kind(NodeKind::DirectNo) {
        out.push(item(Swatch::NodeDirectNo, "\u{2717} Voted No"));
    }
    if has_kind(NodeKind::CountedYes) {
        out.push(item(
            Swatch::NodeCountedYes,
            "Didn't vote; counted as Yes through someone else",
        ));
    }
    if has_kind(NodeKind::CountedNo) {
        out.push(item(
            Swatch::NodeCountedNo,
            "Didn't vote; counted as No through someone else",
        ));
    }
    if has_kind(NodeKind::NotCounted) {
        out.push(item(
            Swatch::NodeNotCounted,
            "Not counted: no vote yet, or a loop",
        ));
    }
    out.push(item(Swatch::NodeOne, "No number: 1 vote"));
    let max_w = l.nodes.iter().map(|n| n.weight).max().unwrap_or(1);
    if max_w > 1 {
        out.push(LegendItem {
            swatch: Swatch::NodeWeight,
            text: format!("\u{d7}{max_w}: that many votes (their own and those passed to them)"),
        });
    }
    if has_arrow(ArrowStyle::Counted(Choice::Yes)) {
        out.push(item(Swatch::ArrowYes, "Passes a vote on to a Yes"));
    }
    if has_arrow(ArrowStyle::Counted(Choice::No)) {
        out.push(item(Swatch::ArrowNo, "Passes a vote on to a No"));
    }
    if has_arrow(ArrowStyle::Overridden) {
        out.push(item(
            Swatch::ArrowOverridden,
            "Not used: they voted themselves",
        ));
    }
    if has_arrow(ArrowStyle::Unresolved) {
        out.push(item(
            Swatch::ArrowUnresolved,
            "Leads to someone who hasn't voted",
        ));
    }
    if has_arrow(ArrowStyle::Cycle) {
        out.push(item(Swatch::ArrowCycle, "Part of a loop: not counted"));
    }
    out
}

fn norm(x: f32, y: f32) -> (f32, f32) {
    let l = (x * x + y * y).sqrt();
    if l < 1e-6 {
        (0.0, -1.0)
    } else {
        (x / l, y / l)
    }
}

/// A slightly curved arrow between the edges of two nodes, arrowhead at `b`.
fn chord(a: &NodeLayout, b: &NodeLayout) -> (String, String) {
    let (dx, dy) = (b.cx - a.cx, b.cy - a.cy);
    let len = (dx * dx + dy * dy).sqrt();
    let (ux, uy) = norm(dx, dy);
    // Bow to the left of the direction of travel; a pair of opposite arrows
    // therefore separates instead of overlapping.
    let bow = 0.16 * len;
    let (cx, cy) = (a.cx + dx / 2.0 - uy * bow, a.cy + dy / 2.0 + ux * bow);

    let (sx, sy) = norm(cx - a.cx, cy - a.cy);
    let start = (a.cx + sx * (a.r + ARROW_GAP), a.cy + sy * (a.r + ARROW_GAP));
    let (ex, ey) = norm(cx - b.cx, cy - b.cy);
    let tip = (b.cx + ex * (b.r + ARROW_GAP), b.cy + ey * (b.r + ARROW_GAP));
    // Tangent at the tip points from the control point to the tip.
    let (tx, ty) = (-ex, -ey);
    let base = (tip.0 - tx * ARROW_HEAD_LEN, tip.1 - ty * ARROW_HEAD_LEN);
    let path = format!(
        "M {} Q {} {}",
        pt(start.0, start.1),
        pt(cx, cy),
        pt(base.0, base.1)
    );
    let head = head_polygon(tip, base, (tx, ty));
    (path, head)
}

fn head_polygon(tip: (f32, f32), base: (f32, f32), t: (f32, f32)) -> String {
    let (px, py) = (-t.1, t.0);
    let l = (
        base.0 + px * ARROW_HEAD_HALF_WIDTH,
        base.1 + py * ARROW_HEAD_HALF_WIDTH,
    );
    let r = (
        base.0 - px * ARROW_HEAD_HALF_WIDTH,
        base.1 - py * ARROW_HEAD_HALF_WIDTH,
    );
    format!("{} {} {}", pt(tip.0, tip.1), pt(l.0, l.1), pt(r.0, r.1))
}

/// A small loop outside the ring for a member who delegates to themselves.
fn self_loop(a: &NodeLayout) -> (String, String) {
    let (ox, oy) = norm(a.cx, a.cy);
    let (tx, ty) = (-oy, ox);
    let p1 = (
        a.cx + (ox * 0.85 - tx * 0.5) * (a.r + ARROW_GAP),
        a.cy + (oy * 0.85 - ty * 0.5) * (a.r + ARROW_GAP),
    );
    let tip = (
        a.cx + (ox * 0.85 + tx * 0.5) * (a.r + ARROW_GAP),
        a.cy + (oy * 0.85 + ty * 0.5) * (a.r + ARROW_GAP),
    );
    let reach = a.r + 34.0;
    let c1 = (a.cx + ox * reach - tx * 26.0, a.cy + oy * reach - ty * 26.0);
    let c2 = (a.cx + ox * reach + tx * 26.0, a.cy + oy * reach + ty * 26.0);
    let (hx, hy) = norm(tip.0 - c2.0, tip.1 - c2.1);
    let base = (tip.0 - hx * ARROW_HEAD_LEN, tip.1 - hy * ARROW_HEAD_LEN);
    let path = format!(
        "M {} C {} {} {}",
        pt(p1.0, p1.1),
        pt(c1.0, c1.1),
        pt(c2.0, c2.1),
        pt(base.0, base.1)
    );
    (path, head_polygon(tip, base, (hx, hy)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;
    use ld_common::{Delegation, GroupParams, MemberCert, Proposal, Vote};

    struct Fixture {
        params: GroupParams,
        state: GroupState,
        keys: Vec<SigningKey>,
    }

    fn sk(i: u8) -> SigningKey {
        SigningKey::from_bytes(&[i; 32])
    }

    /// Group owned by the first name; later names are admitted members.
    fn group(names: &[&str]) -> Fixture {
        let owner = sk(1);
        let params = GroupParams {
            owner: Vk::from_signing_key(&owner),
            nonce: [9; 16],
        };
        let mut state = GroupState::create(&params, &owner, "Test group", names[0]);
        let mut keys = vec![owner.clone()];
        for (i, name) in names.iter().enumerate().skip(1) {
            let k = sk(1 + i as u8);
            let cert = MemberCert::create(&params, &owner, Vk::from_signing_key(&k), name);
            assert_eq!(
                state.apply_delta(&params, &GroupState::delta_with_member(cert)),
                0
            );
            keys.push(k);
        }
        Fixture {
            params,
            state,
            keys,
        }
    }

    impl Fixture {
        fn vk(&self, i: usize) -> Vk {
            Vk::from_signing_key(&self.keys[i])
        }
        fn propose(&mut self, author: usize) -> ProposalId {
            let p = Proposal::create(&self.params, &self.keys[author], 1, "Build the bridge", "");
            let id = p.id(&self.params);
            let d = self.state.delta_with_proposal(p);
            assert_eq!(self.state.apply_delta(&self.params, &d), 0);
            id
        }
        fn delegate(&mut self, from: usize, to: Option<usize>, seq: u64) {
            let target = to.map(|t| self.vk(t));
            let d = Delegation::create(&self.params, &self.keys[from], seq, target);
            let delta = self.state.delta_with_delegation(d);
            assert_eq!(self.state.apply_delta(&self.params, &delta), 0);
        }
        fn vote(&mut self, who: usize, p: ProposalId, c: Option<Choice>, seq: u64) {
            let v = Vote::create(&self.params, &self.keys[who], p, seq, c);
            let delta = self.state.delta_with_vote(v);
            assert_eq!(self.state.apply_delta(&self.params, &delta), 0);
        }
    }

    fn node<'a>(l: &'a Layout, name: &str) -> &'a NodeLayout {
        l.nodes.iter().find(|n| n.name == name).unwrap()
    }
    fn arrow(l: &Layout, from: Vk, to: Vk) -> &ArrowLayout {
        l.arrows
            .iter()
            .find(|a| a.from == from && a.to == to)
            .unwrap()
    }

    /// Alice(0) -> Bob(1) -> Carol(2); Carol votes Yes, Dave(3) votes No.
    fn spec_scenario() -> (Fixture, ProposalId) {
        let mut f = group(&["Alice", "Bob", "Carol", "Dave"]);
        let p = f.propose(2);
        f.delegate(0, Some(1), 1);
        f.delegate(1, Some(2), 1);
        f.vote(2, p, Some(Choice::Yes), 1);
        f.vote(3, p, Some(Choice::No), 1);
        (f, p)
    }

    #[test]
    fn members_are_evenly_spaced_on_a_circle_ordered_by_name() {
        let f = group(&["Dave", "alice", "Carol", "Bob"]);
        let l = compute(&f.state, None, None, Density::Wide);
        let names: Vec<_> = l.nodes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, ["alice", "Bob", "Carol", "Dave"]);
        for n in &l.nodes {
            let d = (n.cx * n.cx + n.cy * n.cy).sqrt();
            assert!((d - l.ring_r).abs() < 0.01);
        }
        // First member at the top, then clockwise.
        assert!(l.nodes[0].cx.abs() < 0.01 && l.nodes[0].cy < 0.0);
        assert!(l.nodes[1].cx > 0.0);
        let chord01 = ((l.nodes[0].cx - l.nodes[1].cx).powi(2)
            + (l.nodes[0].cy - l.nodes[1].cy).powi(2))
        .sqrt();
        let chord12 = ((l.nodes[1].cx - l.nodes[2].cx).powi(2)
            + (l.nodes[1].cy - l.nodes[2].cy).powi(2))
        .sqrt();
        assert!((chord01 - chord12).abs() < 0.01);
    }

    #[test]
    fn positions_do_not_move_when_votes_delegations_or_selection_change() {
        let (mut f, p) = spec_scenario();
        let positions = |l: &Layout| {
            l.nodes
                .iter()
                .map(|n| (n.id, n.cx, n.cy))
                .collect::<Vec<_>>()
        };
        let before = compute(&f.state, Some(&p), None, Density::Wide);
        assert_eq!(
            positions(&before),
            positions(&compute(&f.state, None, None, Density::Wide))
        );
        f.vote(0, p, Some(Choice::No), 2);
        f.delegate(3, Some(0), 1);
        f.delegate(1, None, 2);
        let after = compute(&f.state, Some(&p), Some(&f.vk(0)), Density::Wide);
        assert_eq!(positions(&before), positions(&after));
        assert_eq!(before.view_box, after.view_box);
        assert_eq!(before.ring_r, after.ring_r);
    }

    #[test]
    fn no_proposal_gives_a_neutral_network() {
        let (f, _) = spec_scenario();
        let l = compute(&f.state, None, None, Density::Wide);
        assert_eq!(l.arrows.len(), 2);
        assert!(l.arrows.iter().all(|a| a.style == ArrowStyle::Neutral));
        assert!(l
            .nodes
            .iter()
            .all(|n| n.kind == NodeKind::Plain && n.sub_label.is_none() && n.r == BASE_R));
    }

    #[test]
    fn a_counted_chain_is_solid_in_the_colour_of_its_vote() {
        let (f, p) = spec_scenario();
        let l = compute(&f.state, Some(&p), None, Density::Wide);
        assert_eq!(
            arrow(&l, f.vk(0), f.vk(1)).style,
            ArrowStyle::Counted(Choice::Yes)
        );
        assert_eq!(
            arrow(&l, f.vk(1), f.vk(2)).style,
            ArrowStyle::Counted(Choice::Yes)
        );
        assert_eq!(node(&l, "Carol").kind, NodeKind::DirectYes);
        assert_eq!(node(&l, "Dave").kind, NodeKind::DirectNo);
        assert_eq!(node(&l, "Alice").kind, NodeKind::CountedYes);
        assert_eq!(node(&l, "Bob").kind, NodeKind::CountedYes);
        assert_eq!(node(&l, "Carol").sub_label.as_deref(), Some("\u{2713} Yes"));
        assert_eq!(node(&l, "Dave").sub_label.as_deref(), Some("\u{2717} No"));
        assert_eq!(
            node(&l, "Alice").sub_label.as_deref(),
            Some("Yes via Carol")
        );
    }

    #[test]
    fn weight_grows_the_node_and_matches_the_tally() {
        let (f, p) = spec_scenario();
        let l = compute(&f.state, Some(&p), None, Density::Wide);
        let t = tally(&f.state, &p);
        assert_eq!((t.yes, t.no), (3, 1));
        let carol = node(&l, "Carol");
        assert_eq!(carol.weight, 3);
        assert!(carol.r > BASE_R && carol.r <= MAX_R);
        assert_eq!(node(&l, "Dave").weight, 1);
        assert_eq!(node(&l, "Dave").r, BASE_R);
        // Members whose vote is counted through someone else stay at base size.
        assert_eq!(node(&l, "Alice").r, BASE_R);
    }

    #[test]
    fn a_direct_vote_overrides_the_delegation_arrow() {
        let (mut f, p) = spec_scenario();
        f.vote(0, p, Some(Choice::No), 5);
        let l = compute(&f.state, Some(&p), None, Density::Wide);
        let a = arrow(&l, f.vk(0), f.vk(1));
        assert_eq!(a.style, ArrowStyle::Overridden);
        assert!(a.title.contains("Alice voted directly"));
        // The rest of the chain still carries Bob's (Yes) vote.
        assert_eq!(
            arrow(&l, f.vk(1), f.vk(2)).style,
            ArrowStyle::Counted(Choice::Yes)
        );
        assert_eq!(node(&l, "Alice").kind, NodeKind::DirectNo);
        let t = tally(&f.state, &p);
        assert_eq!((t.yes, t.no), (2, 2));
    }

    #[test]
    fn withdrawing_a_direct_vote_restores_the_delegation() {
        let (mut f, p) = spec_scenario();
        f.vote(0, p, Some(Choice::No), 5);
        f.vote(0, p, None, 6);
        let l = compute(&f.state, Some(&p), None, Density::Wide);
        assert_eq!(
            arrow(&l, f.vk(0), f.vk(1)).style,
            ArrowStyle::Counted(Choice::Yes)
        );
    }

    #[test]
    fn a_cycle_is_grey_and_not_counted() {
        let mut f = group(&["Alice", "Bob", "Carol"]);
        let p = f.propose(2);
        f.delegate(0, Some(1), 1);
        f.delegate(1, Some(0), 1);
        let l = compute(&f.state, Some(&p), None, Density::Wide);
        assert_eq!(arrow(&l, f.vk(0), f.vk(1)).style, ArrowStyle::Cycle);
        assert_eq!(arrow(&l, f.vk(1), f.vk(0)).style, ArrowStyle::Cycle);
        assert_eq!(node(&l, "Alice").kind, NodeKind::NotCounted);
        assert_eq!(node(&l, "Alice").sub_label.as_deref(), Some("loop"));
        // The two arrows of a pair do not lie on top of each other.
        assert_ne!(
            arrow(&l, f.vk(0), f.vk(1)).path,
            arrow(&l, f.vk(1), f.vk(0)).path
        );
    }

    #[test]
    fn a_self_delegation_is_a_cycle_loop() {
        let mut f = group(&["Alice", "Bob"]);
        let p = f.propose(0);
        f.delegate(1, Some(1), 1);
        let l = compute(&f.state, Some(&p), None, Density::Wide);
        let a = arrow(&l, f.vk(1), f.vk(1));
        assert_eq!(a.style, ArrowStyle::Cycle);
        assert!(a.path.contains(" C "));
    }

    #[test]
    fn a_chain_ending_without_a_vote_is_unresolved() {
        let mut f = group(&["Alice", "Bob", "Carol"]);
        let p = f.propose(2);
        f.delegate(0, Some(1), 1);
        let l = compute(&f.state, Some(&p), None, Density::Wide);
        assert_eq!(arrow(&l, f.vk(0), f.vk(1)).style, ArrowStyle::Unresolved);
        assert_eq!(node(&l, "Alice").kind, NodeKind::NotCounted);
        assert_eq!(node(&l, "Bob").kind, NodeKind::NotCounted);
        assert_eq!(node(&l, "Carol").kind, NodeKind::NotCounted);
    }

    #[test]
    fn my_node_is_marked() {
        let (f, p) = spec_scenario();
        let me = f.vk(1);
        let l = compute(&f.state, Some(&p), Some(&me), Density::Wide);
        assert!(node(&l, "Bob").is_me && node(&l, "Bob").label.ends_with("(you)"));
        assert!(!node(&l, "Alice").is_me);
    }

    #[test]
    fn long_names_are_shortened_but_kept_in_full_for_hover() {
        let f = group(&["A very long member name indeed"]);
        let l = compute(&f.state, None, None, Density::Wide);
        assert!(l.nodes[0].label.chars().count() <= NAME_MAX_CHARS);
        assert_eq!(l.nodes[0].name, "A very long member name indeed");
    }

    #[test]
    fn handles_one_and_twenty_members_without_panicking_or_overlap() {
        let one = group(&["Solo"]);
        let l = compute(&one.state, None, None, Density::Wide);
        assert_eq!(l.nodes.len(), 1);
        // The whole ring is in the view box, so one member is not drawn enormous.
        assert!(l.view_box.2 >= 2.0 * l.ring_r && l.view_box.3 >= 2.0 * l.ring_r);
        let names: Vec<String> = (0..20).map(|i| format!("M{i:02}")).collect();
        let refs: Vec<&str> = names.iter().map(|s| s.as_str()).collect();
        let mut f = group(&refs);
        let p = f.propose(0);
        for i in 1..20 {
            f.delegate(i, Some(i - 1), 1);
        }
        let l = compute(&f.state, Some(&p), None, Density::Wide);
        assert_eq!(l.nodes.len(), 20);
        assert_eq!(l.arrows.len(), 19);
        // Neighbouring nodes at the largest size still do not touch.
        let n0 = &l.nodes[0];
        let n1 = &l.nodes[1];
        let gap = ((n0.cx - n1.cx).powi(2) + (n0.cy - n1.cy).powi(2)).sqrt();
        assert!(gap > 2.0 * MAX_R * 0.5 + BASE_R);
        // Everything fits in the view box.
        let (x0, y0, w, h) = l.view_box;
        for n in &l.nodes {
            assert!(n.cx - n.r >= x0 && n.cx + n.r <= x0 + w);
            assert!(n.cy - n.r >= y0 && n.cy + n.r <= y0 + h);
        }
    }

    fn overlaps(l: &Layout) -> Vec<(String, String)> {
        let mut bad = Vec::new();
        for (i, a) in l.nodes.iter().enumerate() {
            for b in &l.nodes[i + 1..] {
                let d = ((a.cx - b.cx).powi(2) + (a.cy - b.cy).powi(2)).sqrt();
                if d < a.r + b.r {
                    bad.push((a.name.clone(), b.name.clone()));
                }
            }
        }
        bad
    }

    /// 20 members; 10 delegate to the first, 8 to its neighbour: the two heaviest nodes sit side by side.
    fn heavy_pair(n: usize) -> (Fixture, ProposalId) {
        let names: Vec<String> = (0..n).map(|i| format!("M{i:02}")).collect();
        let refs: Vec<&str> = names.iter().map(|s| s.as_str()).collect();
        let mut f = group(&refs);
        let p = f.propose(0);
        f.vote(0, p, Some(Choice::Yes), 1);
        f.vote(1, p, Some(Choice::No), 1);
        for i in 2..n.min(12) {
            f.delegate(i, Some(0), 1);
        }
        for i in 12..n.min(20) {
            f.delegate(i, Some(1), 1);
        }
        (f, p)
    }

    #[test]
    fn heavy_neighbours_never_overlap_at_twenty_members() {
        let (f, p) = heavy_pair(20);
        for density in [Density::Wide, Density::Narrow] {
            let l = compute(&f.state, Some(&p), None, density);
            assert_eq!(node(&l, "M00").weight, 11);
            assert_eq!(node(&l, "M01").weight, 9);
            // The two heavy nodes were large enough to collide before the cap.
            assert!(node(&l, "M00").r > BASE_R);
            assert!(overlaps(&l).is_empty(), "{:?}", overlaps(&l));
        }
    }

    #[test]
    fn no_node_overlaps_for_any_group_size_or_weights() {
        for n in 2..=60 {
            let (f, p) = heavy_pair(n);
            for density in [Density::Wide, Density::Narrow] {
                let l = compute(&f.state, Some(&p), None, density);
                assert!(overlaps(&l).is_empty(), "n={n}: {:?}", overlaps(&l));
                assert!(l.nodes.iter().all(|nd| nd.r >= BASE_R * 0.99));
            }
        }
    }

    #[test]
    fn the_view_box_holds_every_node_and_label_and_ignores_votes() {
        let (mut f, p) = spec_scenario();
        let none = compute(&f.state, None, Some(&f.vk(0)), Density::Wide);
        let shown = compute(&f.state, Some(&p), Some(&f.vk(0)), Density::Wide);
        assert_eq!(none.view_box, shown.view_box);
        f.vote(0, p, Some(Choice::No), 5);
        assert_eq!(
            shown.view_box,
            compute(&f.state, Some(&p), Some(&f.vk(0)), Density::Wide).view_box
        );
        // Labels stay inside: a left-anchored label ends within the box.
        let (x0, y0, w, h) = shown.view_box;
        for nd in &shown.nodes {
            assert!(nd.cx - nd.r >= x0 && nd.cx + nd.r <= x0 + w);
            assert!(nd.cy - nd.r >= y0 && nd.cy + nd.r <= y0 + h);
            let est = nd.label.chars().count() as f32 * shown.name_px * 0.6;
            match nd.anchor {
                Anchor::Start => assert!(nd.label_x + est <= x0 + w),
                Anchor::End => assert!(nd.label_x - est >= x0),
                Anchor::Middle => {
                    assert!(nd.label_x - est / 2.0 >= x0 && nd.label_x + est / 2.0 <= x0 + w)
                }
            }
        }
    }

    #[test]
    fn narrow_labels_are_short_and_type_is_larger() {
        let f = group(&["A very long member name indeed", "Bob"]);
        let wide = compute(&f.state, None, Some(&f.vk(1)), Density::Wide);
        let narrow = compute(&f.state, None, Some(&f.vk(1)), Density::Narrow);
        assert!(narrow.name_px > wide.name_px);
        assert!(narrow
            .nodes
            .iter()
            .all(|n| n.label.chars().count() <= NAME_MAX_CHARS_NARROW));
        assert_eq!(node(&narrow, "Bob").label, "You");
        assert_eq!(node(&wide, "Bob").label, "Bob (you)");
    }

    #[test]
    fn an_overridden_direct_voter_says_so_and_unresolved_members_say_why() {
        let (mut f, p) = spec_scenario();
        f.vote(0, p, Some(Choice::No), 5);
        let l = compute(&f.state, Some(&p), None, Density::Wide);
        assert_eq!(
            node(&l, "Alice").sub_label.as_deref(),
            Some("\u{2717} No (own vote)")
        );
        // Dave voted without a delegation: no note.
        assert_eq!(node(&l, "Dave").sub_label.as_deref(), Some("\u{2717} No"));
        let narrow = compute(&f.state, Some(&p), None, Density::Narrow);
        assert_eq!(
            node(&narrow, "Alice").sub_label.as_deref(),
            Some("\u{2717} No (own)")
        );

        let mut g = group(&["Alice", "Bob", "Carol"]);
        let q = g.propose(2);
        g.delegate(0, Some(1), 1);
        g.delegate(1, Some(0), 1);
        let l = compute(&g.state, Some(&q), None, Density::Wide);
        assert_eq!(node(&l, "Alice").sub_label.as_deref(), Some("loop"));
        assert_eq!(node(&l, "Carol").sub_label.as_deref(), Some("no vote yet"));
    }

    #[test]
    fn the_legend_lists_only_what_is_drawn() {
        let kinds = |l: &Layout, shown: bool| {
            legend(l, shown)
                .into_iter()
                .map(|i| i.swatch)
                .collect::<Vec<_>>()
        };
        let (f, p) = spec_scenario();
        // Without a proposal: just the arrow.
        let none = compute(&f.state, None, None, Density::Wide);
        assert_eq!(kinds(&none, false), [Swatch::ArrowNeutral]);
        // The spec scenario: weight 3, Yes and No direct voters, pale circles, no loop, nothing overridden.
        let l = compute(&f.state, Some(&p), None, Density::Wide);
        let items = legend(&l, true);
        let k = kinds(&l, true);
        assert!(k.contains(&Swatch::NodeCountedYes) && k.contains(&Swatch::NodeOne));
        assert!(k.contains(&Swatch::ArrowYes));
        assert!(!k.contains(&Swatch::ArrowCycle) && !k.contains(&Swatch::ArrowOverridden));
        assert!(!k.contains(&Swatch::NodeNotCounted) && !k.contains(&Swatch::ArrowNo));
        assert!(items.iter().any(|i| i.text.starts_with("\u{d7}3")));
        // A heaviest node of 2 never mentions a x3.
        let mut g = group(&["Alice", "Bob", "Carol"]);
        let q = g.propose(2);
        g.vote(1, q, Some(Choice::Yes), 1);
        g.delegate(0, Some(1), 1);
        let l = compute(&g.state, Some(&q), None, Density::Wide);
        let items = legend(&l, true);
        assert!(items.iter().any(|i| i.text.starts_with("\u{d7}2")));
        assert!(!items.iter().any(|i| i.text.contains("\u{d7}3")));
        // No delegations at all: no weight and no arrows in the legend.
        let h = group(&["Alice", "Bob"]);
        let l = compute(&h.state, None, None, Density::Wide);
        assert!(legend(&l, false).is_empty());
    }

    #[test]
    fn the_legend_shows_loops_and_overrides_when_present() {
        let (mut f, p) = spec_scenario();
        f.vote(0, p, Some(Choice::No), 5);
        let l = compute(&f.state, Some(&p), None, Density::Wide);
        assert!(legend(&l, true)
            .iter()
            .any(|i| i.swatch == Swatch::ArrowOverridden));
        let mut g = group(&["Alice", "Bob", "Carol"]);
        let q = g.propose(2);
        g.delegate(0, Some(1), 1);
        g.delegate(1, Some(0), 1);
        let l = compute(&g.state, Some(&q), None, Density::Wide);
        let k: Vec<_> = legend(&l, true).into_iter().map(|i| i.swatch).collect();
        assert!(k.contains(&Swatch::ArrowCycle) && k.contains(&Swatch::NodeNotCounted));
    }

    #[test]
    fn arrowheads_touch_the_delegate_and_lines_start_at_the_delegator() {
        let (f, p) = spec_scenario();
        let l = compute(&f.state, Some(&p), None, Density::Wide);
        let a = arrow(&l, f.vk(0), f.vk(1));
        let from = node(&l, "Alice");
        let to = node(&l, "Bob");
        let nums: Vec<f32> = a
            .path
            .split(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-'))
            .filter(|s| !s.is_empty())
            .map(|s| s.parse().unwrap())
            .collect();
        let (sx, sy) = (nums[0], nums[1]);
        let d_start = ((sx - from.cx).powi(2) + (sy - from.cy).powi(2)).sqrt();
        assert!((d_start - (from.r + ARROW_GAP)).abs() < 0.2);
        let head: Vec<f32> = a
            .head
            .split(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-'))
            .filter(|s| !s.is_empty())
            .map(|s| s.parse().unwrap())
            .collect();
        let d_tip = ((head[0] - to.cx).powi(2) + (head[1] - to.cy).powi(2)).sqrt();
        assert!((d_tip - (to.r + ARROW_GAP)).abs() < 0.2);
    }
}
