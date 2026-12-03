//! The page: global state, the event loop that applies node messages, the
//! actions (each ends in a signed record sent as an UPDATE delta), and the
//! components. Browser only.
//!
//! Vote logic is never computed here: results, weights, chains and the
//! picture all come from `ld_common` (via `explain` and `layout`) over the
//! in-memory `GroupState`.

use crate::{api, explain, layout};
use dioxus::prelude::*;
use freenet_stdlib::client_api::{ContractResponse, HostResponse};
use freenet_stdlib::prelude::UpdateData;
use futures::StreamExt;
use ld_common::resolve::{delegate_of, direct_vote};
use ld_common::{
    next_seq, tally, valid_line, valid_text, Choice, Delegation, GroupDelta, GroupParams, GroupState,
    JoinCode, MemberCert, Proposal, ProposalId, Sig, SignedMeta, Vk, Vote, MAX_BODY, MAX_GROUP_NAME,
    MAX_MEMBER_NAME, MAX_PROPOSALS_PER_AUTHOR, MAX_TITLE,
};
use ld_identity_api::{Request, Response};
use std::collections::BTreeMap;
use std::future::Future;
use std::time::Duration;

const APP_CSS: Asset = asset!("/assets/app.css");
const TOKENS_CSS: Asset = asset!("/assets/vendor/design-language/tokens.css");
const COMPONENTS_CSS: Asset = asset!("/assets/vendor/design-language/components.css");

#[derive(Clone, PartialEq)]
enum Conn {
    Connecting,
    Ready,
    Lost(String),
    Unsupported(String),
}

/// What this page knows about one group.
#[derive(Clone, Default, PartialEq)]
struct GroupView {
    /// This device's key for the group, if it has one.
    me: Option<Vk>,
    state: Option<GroupState>,
    error: Option<String>,
    loading: bool,
}

static CONN: GlobalSignal<Conn> = Signal::global(|| Conn::Connecting);
static VIEWS: GlobalSignal<BTreeMap<GroupParams, GroupView>> = Signal::global(BTreeMap::new);
/// Groups this device has an identity in, from the delegate.
static MINE: GlobalSignal<Vec<GroupParams>> = Signal::global(Vec::new);
static CURRENT: GlobalSignal<Option<GroupParams>> = Signal::global(|| None);
static NOTICE: GlobalSignal<Option<String>> = Signal::global(|| None);
/// The name typed when joining, kept in memory to rebuild the join code.
static JOIN_NAMES: GlobalSignal<BTreeMap<GroupParams, String>> = Signal::global(BTreeMap::new);
/// A group link that arrived in the address, to prefill "Join a group".
static LINK_PREFILL: GlobalSignal<Option<String>> = Signal::global(|| None);

fn notice(msg: impl Into<String>) {
    *NOTICE.write() = Some(msg.into());
}

fn with_view<R>(p: &GroupParams, f: impl FnOnce(&mut GroupView) -> R) -> R {
    let mut views = VIEWS.write();
    f(views.entry(*p).or_default())
}

fn view_of(p: &GroupParams) -> GroupView {
    VIEWS.read().get(p).cloned().unwrap_or_default()
}

// ---------------------------------------------------------------- events

fn handle_event(ev: api::Event) {
    match ev {
        api::Event::Open => {
            spawn(async {
                if let Err(e) = startup().await {
                    *CONN.write() = Conn::Lost(e);
                }
            });
        }
        api::Event::Closed(m) => {
            *CONN.write() = Conn::Lost(format!("The connection to your Freenet node closed ({m}). Reload the page to reconnect."));
        }
        api::Event::Failed(m) => {
            api::route_failure(&m);
            notice(format!("Your Freenet node reported a problem: {m}"));
        }
        api::Event::Response(resp) => {
            if api::route_response(&resp) {
                return;
            }
            if let HostResponse::ContractResponse(cr) = resp {
                handle_contract(cr);
            }
        }
    }
}

fn params_for(id: &freenet_stdlib::prelude::ContractInstanceId) -> Option<GroupParams> {
    let known: Vec<GroupParams> = VIEWS.read().keys().copied().collect();
    known.into_iter().find(|p| api::contract_key(p).id() == id)
}

fn handle_contract(cr: ContractResponse) {
    match cr {
        ContractResponse::GetResponse { key, state, .. } => {
            if let Some(p) = params_for(key.id()) {
                apply_state_bytes(&p, state.as_ref());
            }
        }
        ContractResponse::UpdateNotification { key, update } => {
            let Some(p) = params_for(key.id()) else { return };
            match update {
                UpdateData::State(s) => apply_state_bytes(&p, s.as_ref()),
                UpdateData::StateAndDelta { state, .. } => apply_state_bytes(&p, state.as_ref()),
                UpdateData::Delta(d) => apply_delta_bytes(&p, d.as_ref()),
                _ => {}
            }
        }
        _ => {}
    }
}

fn apply_state_bytes(p: &GroupParams, bytes: &[u8]) {
    match GroupState::validate(p, bytes) {
        Ok(incoming) => with_view(p, |v| {
            match &mut v.state {
                Some(cur) => cur.merge_state(&incoming),
                None => v.state = Some(incoming),
            }
            v.error = None;
        }),
        Err(e) => with_view(p, |v| {
            v.error = Some(format!("This group's data failed verification, so it is not shown: {e}"));
        }),
    }
}

fn apply_delta_bytes(p: &GroupParams, bytes: &[u8]) {
    if let Ok(d) = GroupDelta::from_bytes(bytes) {
        with_view(p, |v| {
            if let Some(s) = &mut v.state {
                s.apply_delta(p, &d);
            }
        });
    }
}

// ---------------------------------------------------------------- actions

async fn startup() -> Result<(), String> {
    api::register_delegate().await?;
    match api::delegate(Request::ListGroups).await? {
        Response::Groups(list) => {
            for (g, vk) in list {
                if let Ok(p) = GroupParams::from_bytes(&g) {
                    with_view(&p, |v| v.me = Some(vk));
                    MINE.write().push(p);
                    load_group(p);
                }
            }
        }
        Response::Error(e) => return Err(format!("Your identity delegate refused to list your groups: {e}")),
        _ => return Err("Your identity delegate gave an unexpected answer.".to_string()),
    }
    *CONN.write() = Conn::Ready;
    if let Some(h) = api::location_hash() {
        open_link(&h);
    }
    Ok(())
}

/// A link from the address bar: open the group if this device is in it, else prefill "Join a group".
fn open_link(link: &str) {
    match GroupParams::from_link(link) {
        Ok(p) => {
            if MINE.read().contains(&p) {
                *CURRENT.write() = Some(p);
            } else {
                *LINK_PREFILL.write() = Some(link.to_string());
                load_group(p);
            }
        }
        Err(e) => notice(format!("The group link in the address is not valid: {e}")),
    }
}

/// GET the group and keep asking until the network answers.
fn load_group(p: GroupParams) {
    let already = with_view(&p, |v| {
        let skip = v.loading || v.state.is_some();
        if !skip {
            v.loading = true;
        }
        skip
    });
    if already {
        return;
    }
    spawn(async move {
        'attempts: for _ in 0..30 {
            if let Err(e) = api::get_group(&p).await {
                with_view(&p, |v| v.error = Some(e));
                break;
            }
            for _ in 0..30 {
                api::sleep(Duration::from_millis(300)).await;
                if view_of(&p).state.is_some() {
                    break 'attempts;
                }
            }
        }
        with_view(&p, |v| {
            v.loading = false;
            if v.state.is_none() && v.error.is_none() {
                v.error = Some("The network could not find this group. Check the link, or try again in a moment.".to_string());
            }
        });
    });
}

async fn sign(p: &GroupParams, payload: Vec<u8>) -> Result<Sig, String> {
    match api::delegate(Request::Sign { group: p.to_bytes().to_vec(), payload }).await? {
        Response::Signature { signature, .. } => Ok(signature),
        Response::Error(e) => Err(format!("Your identity delegate would not sign: {e}")),
        _ => Err("Your identity delegate gave an unexpected answer.".to_string()),
    }
}

fn identity_of(resp: Response) -> Result<(Vec<u8>, Vk), String> {
    match resp {
        Response::Identity { group, public_key } => Ok((group, public_key)),
        Response::Error(e) => Err(format!("Your identity delegate refused: {e}")),
        _ => Err("Your identity delegate gave an unexpected answer.".to_string()),
    }
}

fn remember_identity(p: GroupParams, vk: Vk) {
    with_view(&p, |v| v.me = Some(vk));
    let mut mine = MINE.write();
    if !mine.contains(&p) {
        mine.push(p);
    }
}

async fn create_group(group_name: String, my_name: String) -> Result<(), String> {
    let (group, me) = identity_of(api::delegate(Request::CreateGroup).await?)?;
    let p = GroupParams::from_bytes(&group)?;
    let meta = SignedMeta { sig: sign(&p, SignedMeta::signing_bytes(&p, &group_name)).await?, name: group_name };
    let cert = MemberCert {
        sig: sign(&p, MemberCert::signing_bytes(&p, &me, &my_name)).await?,
        member: me,
        name: my_name,
    };
    let state = GroupState {
        meta,
        members: BTreeMap::from([(me, cert)]),
        proposals: BTreeMap::new(),
        delegations: BTreeMap::new(),
        votes: BTreeMap::new(),
    };
    let bytes = state.to_bytes();
    GroupState::validate(&p, &bytes).map_err(|e| format!("The new group did not pass its own check: {e}"))?;
    remember_identity(p, me);
    with_view(&p, |v| v.state = Some(state));
    api::put_group(&p, bytes).await?;
    *CURRENT.write() = Some(p);
    Ok(())
}

async fn join_group(link: String, name: String) -> Result<(), String> {
    let p = GroupParams::from_link(&link)?;
    let (_, me) = identity_of(api::delegate(Request::CreateIdentity { group: p.to_bytes().to_vec() }).await?)?;
    remember_identity(p, me);
    JOIN_NAMES.write().insert(p, name);
    *LINK_PREFILL.write() = None;
    load_group(p);
    *CURRENT.write() = Some(p);
    Ok(())
}

/// Send a signed change to the network as an UPDATE delta, and show it only
/// once the node has accepted it.
async fn submit(p: &GroupParams, delta: GroupDelta) -> Result<(), String> {
    let (mut trial, _) = state_and_me(p)?;
    if trial.apply_delta(p, &delta) > 0 {
        return Err("The change did not verify, so it was not sent.".to_string());
    }
    api::update_group(p, delta.to_bytes()).await?;
    with_view(p, |v| {
        if let Some(s) = &mut v.state {
            s.apply_delta(p, &delta);
        }
    });
    Ok(())
}

fn state_and_me(p: &GroupParams) -> Result<(GroupState, Vk), String> {
    let v = view_of(p);
    match (v.state, v.me) {
        (Some(s), Some(me)) => Ok((s, me)),
        _ => Err("The group has not loaded yet.".to_string()),
    }
}

async fn add_member(p: GroupParams, code: JoinCode) -> Result<(), String> {
    let (state, me) = state_and_me(&p)?;
    if me != p.owner {
        return Err("Only the person who started the group can add members.".to_string());
    }
    if state.members.contains_key(&code.member) {
        return Err("That key is already a member of this group.".to_string());
    }
    let sig = sign(&p, MemberCert::signing_bytes(&p, &code.member, &code.name)).await?;
    let cert = MemberCert { member: code.member, name: code.name, sig };
    submit(&p, GroupState::delta_with_member(cert)).await
}

async fn set_delegation(p: GroupParams, target: Option<Vk>) -> Result<(), String> {
    let (state, me) = state_and_me(&p)?;
    let seq = next_seq(state.delegation_seq(&me), api::now_ms());
    let sig = sign(&p, Delegation::signing_bytes(&p, &me, seq, target.as_ref())).await?;
    let d = Delegation { delegator: me, seq, target, sig };
    let delta = state.delta_with_delegation(d);
    submit(&p, delta).await
}

async fn cast_vote(p: GroupParams, proposal: ProposalId, choice: Option<Choice>) -> Result<(), String> {
    let (state, me) = state_and_me(&p)?;
    let seq = next_seq(state.vote_seq(&me, &proposal), api::now_ms());
    let sig = sign(&p, Vote::signing_bytes(&p, &me, &proposal, seq, choice)).await?;
    let v = Vote { voter: me, proposal, seq, choice, sig };
    let delta = state.delta_with_vote(v);
    submit(&p, delta).await
}

async fn propose(p: GroupParams, title: String, body: String) -> Result<ProposalId, String> {
    let (state, me) = state_and_me(&p)?;
    let created = api::now_ms();
    let sig = sign(&p, Proposal::signing_bytes(&p, &me, created, &title, &body)).await?;
    let prop = Proposal { author: me, created, title, body, sig };
    let id = prop.id(&p);
    let delta = state.delta_with_proposal(prop);
    submit(&p, delta).await?;
    Ok(id)
}

/// Run an action; show its error, if any, and keep `busy` true meanwhile.
fn run<T: 'static>(mut busy: Signal<bool>, f: impl Future<Output = Result<T, String>> + 'static, then: impl FnOnce(T) + 'static) {
    spawn(async move {
        busy.set(true);
        match f.await {
            Ok(v) => then(v),
            Err(e) => notice(e),
        }
        busy.set(false);
    });
}

// ---------------------------------------------------------------- components

pub fn app() -> Element {
    use_hook(|| {
        match api::app_id_from_location().and_then(api::connect) {
            Ok(mut rx) => {
                spawn(async move {
                    while let Some(ev) = rx.next().await {
                        handle_event(ev);
                    }
                });
            }
            Err(e) => *CONN.write() = Conn::Unsupported(e),
        }
    });

    let conn = CONN();
    let current = CURRENT();
    rsx! {
        document::Stylesheet { href: TOKENS_CSS }
        document::Stylesheet { href: COMPONENTS_CSS }
        document::Stylesheet { href: APP_CSS }
        div { class: "fn-app ld-app",
            header { class: "ld-header",
                div { class: "ld-brand",
                    span { class: "ld-brand-mark", aria_hidden: "true",
                        svg { view_box: "-12 -12 24 24", width: "26", height: "26",
                            circle { cx: "0", cy: "0", r: "9", class: "ld-brand-ring" }
                            circle { cx: "0", cy: "-9", r: "2.4", class: "ld-brand-dot" }
                            circle { cx: "7.8", cy: "4.5", r: "2.4", class: "ld-brand-dot" }
                            circle { cx: "-7.8", cy: "4.5", r: "2.4", class: "ld-brand-dot" }
                        }
                    }
                    span { class: "ld-brand-name", "Liquid democracy" }
                }
            }
            Notice {}
            main { class: "ld-page",
                match conn {
                    Conn::Unsupported(msg) => rsx! { div { class: "fn-card ld-stack",
                        h1 { "Open this app through Freenet" }
                        p { "{msg}" }
                    } },
                    Conn::Lost(msg) => rsx! { div { class: "fn-card ld-stack", "data-testid": "conn-lost",
                        h1 { "Not connected" }
                        p { "{msg}" }
                    } },
                    Conn::Connecting => rsx! { div { class: "fn-card ld-stack", "data-testid": "connecting",
                        p { class: "fn-muted", "Connecting to your Freenet node\u{2026}" }
                    } },
                    Conn::Ready => match current {
                        None => rsx! { Home {} },
                        Some(params) => rsx! { GroupScreen { key: "{params.to_link()}", params } },
                    },
                }
            }
            footer { class: "ld-footer",
                p { "Runs on Freenet. Votes and delegations are public to anyone with the group link." }
                // TODO(author): replace with the real source repository and contact details.
                p { class: "ld-todo", "data-testid": "footer-todo", "TODO: source code and contact details (the author decides)." }
            }
        }
    }
}

#[component]
fn Notice() -> Element {
    let n = NOTICE();
    match n {
        None => rsx! {},
        Some(msg) => rsx! {
            div { class: "ld-notice", role: "alert", "data-testid": "notice",
                span { "{msg}" }
                button { class: "fn-button fn-button--secondary ld-small", onclick: move |_| *NOTICE.write() = None, "Dismiss" }
            }
        },
    }
}

#[component]
fn CopyButton(text: String, label: String, testid: String) -> Element {
    let mut done = use_signal(|| false);
    rsx! {
        button {
            class: "fn-button fn-button--secondary",
            r#type: "button",
            "data-testid": "{testid}",
            onclick: move |_| {
                let t = text.clone();
                spawn(async move {
                    if api::copy_to_clipboard(&t).await {
                        done.set(true);
                        api::sleep(Duration::from_secs(2)).await;
                        done.set(false);
                    } else {
                        notice("Copying did not work here. Select the text and copy it by hand.");
                    }
                });
            },
            if done() { "Copied" } else { "{label}" }
        }
    }
}

fn group_name(p: &GroupParams) -> Option<String> {
    view_of(p).state.map(|s| s.meta.name)
}

#[component]
fn Home() -> Element {
    let mut group_in = use_signal(String::new);
    let mut my_name = use_signal(String::new);
    let mut link_in = use_signal(|| LINK_PREFILL().unwrap_or_default());
    let mut join_name = use_signal(String::new);
    let busy_create = use_signal(|| false);
    let busy_join = use_signal(|| false);
    let mine = MINE();
    // The prefilled link can arrive after this component first renders.
    if let Some(l) = LINK_PREFILL() {
        if link_in().is_empty() {
            link_in.set(l);
        }
    }

    let create_ok = valid_line(&group_in(), MAX_GROUP_NAME) && valid_line(&my_name(), MAX_MEMBER_NAME);
    let parsed = GroupParams::from_link(&link_in());
    let join_ok = parsed.is_ok() && valid_line(&join_name(), MAX_MEMBER_NAME);
    let preview = parsed.as_ref().ok().and_then(group_name);
    let link_err = match (&parsed, link_in().trim().is_empty()) {
        (Err(e), false) => Some(e.clone()),
        _ => None,
    };

    rsx! {
        div { class: "ld-stack ld-home",
            section { class: "ld-intro",
                h1 { class: "ld-title", "Vote yourself, or let someone you trust vote for you" }
                p { class: "ld-lede",
                    "If they let someone else vote for them too, your vote travels on. "
                    "You can take it back on any question, any time, just by voting yourself."
                }
            }
            div { class: "ld-two",
                form { class: "fn-card ld-stack", "data-testid": "start-form",
                    onsubmit: move |e| {
                        e.prevent_default();
                        if !create_ok { return; }
                        run(busy_create, create_group(group_in().trim().to_string(), my_name().trim().to_string()), |_| {});
                    },
                    h2 { "Start a group" }
                    label { class: "ld-label-text", "Group name"
                        input { class: "fn-field", name: "group-name", "data-testid": "group-name", value: "{group_in}", maxlength: "{MAX_GROUP_NAME}",
                            oninput: move |e| group_in.set(e.value()) }
                    }
                    label { class: "ld-label-text", "Your name"
                        input { class: "fn-field", name: "your-name", "data-testid": "owner-name", value: "{my_name}", maxlength: "{MAX_MEMBER_NAME}",
                            oninput: move |e| my_name.set(e.value()) }
                    }
                    button { class: "fn-button", r#type: "submit", "data-testid": "start-group", disabled: !create_ok || busy_create(),
                        if busy_create() { "Starting\u{2026}" } else { "Start group" }
                    }
                }
                form { class: "fn-card ld-stack", "data-testid": "join-form",
                    onsubmit: move |e| {
                        e.prevent_default();
                        if !join_ok { return; }
                        run(busy_join, join_group(link_in().trim().to_string(), join_name().trim().to_string()), |_| {});
                    },
                    h2 { "Join a group" }
                    label { class: "ld-label-text", "Group link"
                        input { class: "fn-field fn-mono", name: "group-link", "data-testid": "join-link", value: "{link_in}",
                            placeholder: "Paste the link you were sent",
                            oninput: move |e| { link_in.set(e.value()); let l = e.value(); if let Ok(p) = GroupParams::from_link(&l) { load_group(p); } } }
                    }
                    if let Some(e) = link_err { p { class: "ld-error", "{e}" } }
                    if let Some(n) = preview { p { class: "ld-hint", "data-testid": "join-preview", "You are joining \u{201c}{n}\u{201d}." } }
                    label { class: "ld-label-text", "Your name"
                        input { class: "fn-field", name: "join-name", "data-testid": "join-name", value: "{join_name}", maxlength: "{MAX_MEMBER_NAME}",
                            oninput: move |e| join_name.set(e.value()) }
                    }
                    button { class: "fn-button", r#type: "submit", "data-testid": "join-group", disabled: !join_ok || busy_join(),
                        if busy_join() { "Joining\u{2026}" } else { "Join group" }
                    }
                }
            }
            if !mine.is_empty() {
                section { class: "fn-card ld-stack", "data-testid": "your-groups",
                    h2 { "Your groups" }
                    ul { class: "ld-list",
                        for p in mine.iter().copied() {
                            li { key: "{p.to_link()}",
                                button { class: "fn-nav-item ld-group-item", r#type: "button",
                                    onclick: move |_| { load_group(p); *CURRENT.write() = Some(p); },
                                    match group_name(&p) {
                                        Some(n) => rsx! { span { "{n}" } },
                                        None => rsx! { span { class: "fn-muted", "Loading\u{2026}" } },
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn GroupScreen(params: GroupParams) -> Element {
    let selected = use_signal(|| None::<ProposalId>);
    let view = VIEWS.read().get(&params).cloned().unwrap_or_default();
    let back = rsx! {
        button { class: "fn-button fn-button--secondary ld-back", r#type: "button", "data-testid": "back",
            onclick: move |_| *CURRENT.write() = None, "\u{2190} All groups" }
    };
    let Some(state) = view.state else {
        return rsx! { div { class: "fn-card ld-stack",
            {back}
            match view.error {
                Some(e) => rsx! { p { class: "ld-error", "{e}" } },
                None => rsx! { p { class: "fn-muted", "Looking for this group on the network\u{2026}" } },
            }
            if !view.loading {
                button { class: "fn-button", r#type: "button", onclick: move |_| load_group(params), "Try again" }
            }
        } };
    };
    let Some(me) = view.me else {
        return rsx! { div { class: "fn-card ld-stack", {back}
            p { "You are not in this group yet. Use \u{201c}Join a group\u{201d} with its link." } } };
    };
    if !state.is_member(&me) {
        return rsx! { Waiting { params, me, state, back } };
    }
    rsx! { MemberView { params, me, state, selected, back } }
}

#[component]
fn Waiting(params: GroupParams, me: Vk, state: GroupState, back: Element) -> Element {
    let owner_name = explain::member_name(&state, &params.owner);
    let stored = JOIN_NAMES().get(&params).cloned();
    let mut name_in = use_signal(String::new);
    // The code is shown only after the name is confirmed, so it is never built
    // from a half-typed name.
    let mut confirmed = use_signal(|| None::<String>);
    let typed_ok = valid_line(&name_in(), MAX_MEMBER_NAME);
    let name = stored.or(confirmed());
    let code = name.map(|n| JoinCode::for_group(&params, me, &n).encode());
    rsx! {
        div { class: "ld-stack",
            {back}
            div { class: "fn-card ld-stack", "data-testid": "waiting",
                h1 { "{state.meta.name}" }
                match code {
                    Some(c) => rsx! {
                        p { "Send this code to {owner_name} so they can add you." }
                        code { class: "ld-code fn-mono", "data-testid": "join-code", "{c}" }
                        div { CopyButton { text: c.clone(), label: "Copy code".to_string(), testid: "copy-join-code".to_string() } }
                    },
                    None => rsx! {
                        p { "To rebuild your join code, type the name you want to appear in this group." }
                        input { class: "fn-field", "data-testid": "rejoin-name", value: "{name_in}", maxlength: "{MAX_MEMBER_NAME}",
                            oninput: move |e| name_in.set(e.value()) }
                        div {
                            button { class: "fn-button", "data-testid": "rejoin-confirm", disabled: !typed_ok,
                                onclick: move |_| confirmed.set(Some(name_in().trim().to_string())),
                                "Show my join code"
                            }
                        }
                    },
                }
                p { class: "ld-waiting", role: "status", "Waiting for {owner_name} to add you\u{2026} This page switches to the group by itself when they do." }
            }
            div { class: "fn-card ld-stack",
                h2 { "Members so far" }
                ul { class: "ld-list",
                    for c in state.members.values() { li { key: "{c.member.to_base58()}", "{c.name}" } }
                }
            }
        }
    }
}

fn bar_widths(yes: u32, no: u32, un: u32) -> (f32, f32, f32) {
    let total = (yes + no + un).max(1) as f32;
    (yes as f32 * 100.0 / total, no as f32 * 100.0 / total, un as f32 * 100.0 / total)
}

#[component]
fn ResultBar(yes: u32, no: u32, un: u32) -> Element {
    let (y, n, u) = bar_widths(yes, no, un);
    rsx! {
        div { class: "ld-bar", role: "img", aria_label: "Yes {yes}, No {no}, Not counted {un}",
            div { class: "ld-bar-yes", style: "width:{y}%" }
            div { class: "ld-bar-no", style: "width:{n}%" }
            div { class: "ld-bar-un", style: "width:{u}%" }
        }
    }
}

#[component]
fn MemberView(params: GroupParams, me: Vk, state: GroupState, selected: Signal<Option<ProposalId>>, back: Element) -> Element {
    let link = params.to_link();
    let is_owner = me == params.owner;
    let sel = selected().filter(|p| state.proposals.contains_key(p));

    rsx! {
        div { class: "ld-stack",
            div { class: "ld-grouphead",
                {back}
                h1 { class: "ld-group-title", "data-testid": "group-title", "{state.meta.name}" }
                div { class: "ld-invite",
                    CopyButton { text: link.clone(), label: "Invite someone: copy group link".to_string(), testid: "copy-group-link".to_string() }
                }
            }
            div { class: "ld-grid",
                div { class: "ld-side ld-stack",
                    Representative { params, me, state: state.clone() }
                    Proposals { params, me, state: state.clone(), selected }
                }
                div { class: "ld-main ld-stack",
                    if let Some(pid) = sel {
                        SelectedProposal { params, me, state: state.clone(), pid }
                    }
                    Picture { state: state.clone(), selected: sel, me, selected_sig: selected }
                }
                div { class: "ld-side2 ld-stack",
                    Members { me, state: state.clone(), sel }
                    if is_owner { AddMember { params, state: state.clone() } }
                }
            }
        }
    }
}

#[component]
fn Representative(params: GroupParams, me: Vk, state: GroupState) -> Element {
    let mut choosing = use_signal(|| false);
    let busy = use_signal(|| false);
    let current = delegate_of(&state, &me);
    let others: Vec<(Vk, String)> = {
        let mut v: Vec<_> = state.members.values().filter(|c| c.member != me).map(|c| (c.member, c.name.clone())).collect();
        v.sort_by_key(|(_, n)| n.to_lowercase());
        v
    };
    let sentence = explain::representative_sentence(&state, &me);
    rsx! {
        section { class: "fn-card ld-stack", "data-testid": "representative",
            h2 { "Your representative" }
            p { "data-testid": "representative-text", "{sentence}" }
            button { class: "fn-button fn-button--secondary", r#type: "button", "data-testid": "change-rep", onclick: move |_| choosing.toggle(),
                if choosing() { "Close" } else { "Change" }
            }
            if choosing() {
                ul { class: "ld-list", "data-testid": "rep-choices",
                    for (vk, name) in others {
                        li { key: "{vk.to_base58()}",
                            button { class: "fn-nav-item ld-group-item", r#type: "button", disabled: busy(),
                                "aria-selected": if current == Some(vk) { "true" } else { "false" },
                                "data-testid": "rep-{name}",
                                onclick: move |_| { choosing.set(false); run(busy, set_delegation(params, Some(vk)), |_| {}); },
                                "{name}"
                            }
                        }
                    }
                    li {
                        button { class: "fn-nav-item ld-group-item", r#type: "button", disabled: busy(),
                            "aria-selected": if current.is_none() { "true" } else { "false" },
                            "data-testid": "rep-nobody",
                            onclick: move |_| { choosing.set(false); run(busy, set_delegation(params, None), |_| {}); },
                            "Nobody: only my own votes count"
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn Proposals(params: GroupParams, me: Vk, state: GroupState, selected: Signal<Option<ProposalId>>) -> Element {
    let mut adding = use_signal(|| false);
    let mut title = use_signal(String::new);
    let mut body = use_signal(String::new);
    let busy = use_signal(|| false);
    let mine_count = state.proposals.values().filter(|p| p.author == me).count();
    let at_limit = mine_count >= MAX_PROPOSALS_PER_AUTHOR;
    let mut list: Vec<(ProposalId, &Proposal)> = state.proposals.iter().map(|(id, p)| (*id, p)).collect();
    list.sort_by(|a, b| b.1.created.cmp(&a.1.created).then(a.0.cmp(&b.0)));
    let form_ok = valid_line(&title(), MAX_TITLE) && valid_text(&body(), MAX_BODY);
    let cur = selected();

    rsx! {
        section { class: "fn-card ld-stack", "data-testid": "proposals",
            h2 { "Proposals" }
            if list.is_empty() { p { class: "fn-muted", "No proposals yet." } }
            ul { class: "ld-list",
                for (id, p) in list {
                    {
                        let t = tally(&state, &id);
                        let is_sel = cur == Some(id);
                        rsx! {
                            li { key: "{id.to_base58()}",
                                button { class: "fn-nav-item ld-proposal", r#type: "button", "data-testid": "proposal-item",
                                    "aria-selected": if is_sel { "true" } else { "false" },
                                    onclick: move |_| { let mut s = selected; s.set(if is_sel { None } else { Some(id) }); },
                                    span { class: "ld-proposal-title", "{p.title}" }
                                    span { class: "ld-proposal-nums fn-muted", "Yes {t.yes} \u{b7} No {t.no} \u{b7} Not counted {t.unresolved}" }
                                    ResultBar { yes: t.yes, no: t.no, un: t.unresolved }
                                }
                            }
                        }
                    }
                }
            }
            if at_limit {
                p { class: "ld-hint", "data-testid": "proposal-limit", "You already have {MAX_PROPOSALS_PER_AUTHOR} proposals, the most one person can have in a group." }
            }
            button { class: "fn-button", r#type: "button", "data-testid": "new-proposal", disabled: at_limit,
                onclick: move |_| adding.toggle(),
                if adding() { "Cancel" } else { "New proposal" }
            }
            if adding() && !at_limit {
                form { class: "ld-stack", "data-testid": "proposal-form",
                    onsubmit: move |e| {
                        e.prevent_default();
                        if !form_ok { return; }
                        let (t, b) = (title().trim().to_string(), body().trim().to_string());
                        run(busy, propose(params, t, b), move |id| {
                            let mut s = selected;
                            s.set(Some(id));
                            adding.set(false);
                            title.set(String::new());
                            body.set(String::new());
                        });
                    },
                    label { class: "ld-label-text", "Title"
                        input { class: "fn-field", "data-testid": "proposal-title", value: "{title}", maxlength: "{MAX_TITLE}", oninput: move |e| title.set(e.value()) }
                    }
                    label { class: "ld-label-text", "Description (optional)"
                        textarea { class: "fn-field", "data-testid": "proposal-body", rows: "3", value: "{body}", oninput: move |e| body.set(e.value()) }
                    }
                    button { class: "fn-button", r#type: "submit", "data-testid": "submit-proposal", disabled: !form_ok || busy(), "Add proposal" }
                }
            }
        }
    }
}

#[component]
fn SelectedProposal(params: GroupParams, me: Vk, state: GroupState, pid: ProposalId) -> Element {
    let busy = use_signal(|| false);
    let Some(p) = state.proposals.get(&pid) else { return rsx! {} };
    let t = tally(&state, &pid);
    let line = explain::result_line(&t);
    let sentence = explain::vote_sentence(&state, &pid, &me);
    let mine = direct_vote(&state, &me, &pid);
    let author = explain::member_name(&state, &p.author);
    let btn = |c: Choice| {
        let pressed = mine == Some(c);
        let word = explain::choice_word(c);
        let (cls, mark) = match c {
            Choice::Yes => ("ld-vote-yes", "\u{2713} "),
            Choice::No => ("ld-vote-no", "\u{2717} "),
        };
        rsx! {
            button { class: "fn-button fn-button--secondary {cls}", r#type: "button", "data-testid": "vote-{word}",
                "aria-pressed": if pressed { "true" } else { "false" }, disabled: busy(),
                onclick: move |_| { run(busy, cast_vote(params, pid, Some(c)), |_| {}); },
                "{mark}{word}"
            }
        }
    };
    rsx! {
        section { class: "fn-card ld-stack", "data-testid": "selected-proposal",
            h2 { class: "ld-proposal-heading", "{p.title}" }
            p { class: "fn-muted ld-byline", "Proposed by {author}" }
            if !p.body.is_empty() { p { class: "ld-desc", "{p.body}" } }
            p { class: "ld-result", "data-testid": "result-line", "{line}" }
            ResultBar { yes: t.yes, no: t.no, un: t.unresolved }
            div { class: "ld-votes",
                {btn(Choice::Yes)}
                {btn(Choice::No)}
                button { class: "fn-button fn-button--secondary", r#type: "button", "data-testid": "vote-withdraw",
                    disabled: mine.is_none() || busy(),
                    onclick: move |_| { run(busy, cast_vote(params, pid, None), |_| {}); },
                    "Let my representative decide"
                }
            }
            p { "data-testid": "vote-sentence", "{sentence}" }
        }
    }
}

fn node_class(k: layout::NodeKind) -> &'static str {
    use layout::NodeKind::*;
    match k {
        Plain => "plain",
        DirectYes => "direct-yes",
        DirectNo => "direct-no",
        CountedYes => "counted-yes",
        CountedNo => "counted-no",
        NotCounted => "not-counted",
    }
}

fn arrow_class(s: layout::ArrowStyle) -> &'static str {
    use layout::ArrowStyle::*;
    match s {
        Neutral => "neutral",
        Counted(Choice::Yes) => "yes",
        Counted(Choice::No) => "no",
        Overridden => "overridden",
        Cycle => "cycle",
        Unresolved => "unresolved",
    }
}

#[component]
fn Picture(state: GroupState, selected: Option<ProposalId>, me: Vk, selected_sig: Signal<Option<ProposalId>>) -> Element {
    let l = layout::compute(&state, selected.as_ref(), Some(&me));
    let (x, y, w, h) = l.view_box;
    let mut hover = use_signal(String::new);
    let summary = match selected {
        Some(p) => format!("Delegation picture for the selected proposal: {}", explain::result_line(&tally(&state, &p))),
        None => "Delegation picture: who lets whom vote for them".to_string(),
    };
    rsx! {
        section { class: "fn-card ld-stack", "data-testid": "picture-card",
            div { class: "ld-picture-head",
                h2 { "Who votes for whom" }
                if selected.is_some() {
                    button { class: "fn-button fn-button--secondary ld-small", r#type: "button", onclick: move |_| selected_sig.set(None), "Show delegations only" }
                }
            }
            svg { class: "ld-picture", "data-testid": "picture", view_box: "{x} {y} {w} {h}", role: "img", "aria-label": "{summary}",
                circle { class: "ld-ring", cx: "0", cy: "0", r: "{l.ring_r}" }
                for a in l.arrows.iter() {
                    {
                        let (t1, t2) = (a.title.clone(), a.title.clone());
                        rsx! {
                            g { key: "{a.from.to_base58()}", class: "ld-arrow ld-arrow--{arrow_class(a.style)}", tabindex: "0",
                                "data-testid": "arrow", "data-style": "{arrow_class(a.style)}",
                                onmouseenter: move |_| hover.set(t1.clone()),
                                onfocus: move |_| hover.set(t2.clone()),
                                onmouseleave: move |_| hover.set(String::new()),
                                path { class: "ld-arrow-line", d: "{a.path}", fill: "none" }
                                polygon { class: "ld-arrow-head", points: "{a.head}" }
                            }
                        }
                    }
                }
                for n in l.nodes.iter() {
                    {
                        let (t1, t2) = (n.title.clone(), n.title.clone());
                        let anchor = match n.anchor { layout::Anchor::Start => "start", layout::Anchor::Middle => "middle", layout::Anchor::End => "end" };
                        rsx! {
                            g { key: "{n.id.to_base58()}", class: "ld-node ld-node--{node_class(n.kind)}", class: if n.is_me { "ld-node--me" }, tabindex: "0",
                                "data-testid": "node", "data-name": "{n.name}", "data-kind": "{node_class(n.kind)}", "data-weight": "{n.weight}",
                                onmouseenter: move |_| hover.set(t1.clone()),
                                onfocus: move |_| hover.set(t2.clone()),
                                onmouseleave: move |_| hover.set(String::new()),
                                circle { class: "ld-node-circle", cx: "{n.cx}", cy: "{n.cy}", r: "{n.r}", style: "r:{n.r}px" }
                                if n.weight > 1 {
                                    text { class: "ld-weight", x: "{n.cx}", y: "{n.cy}", text_anchor: "middle", dominant_baseline: "central", "\u{d7}{n.weight}" }
                                }
                                text { class: "ld-name", x: "{n.label_x}", y: "{n.name_y}", text_anchor: "{anchor}", "{n.label}" }
                                if let Some(s) = &n.sub_label {
                                    text { class: "ld-sub", x: "{n.label_x}", y: "{n.sub_y}", text_anchor: "{anchor}", "{s}" }
                                }
                            }
                        }
                    }
                }
            }
            p { class: "ld-caption", role: "status", "data-testid": "picture-caption",
                if hover().is_empty() { "Point at a person or an arrow for details." } else { "{hover}" }
            }
            ul { class: "ld-legend",
                li { "Arrow: this person lets that person vote for them." }
                if selected.is_some() {
                    li { "\u{2713} Yes and \u{2717} No: the person voted directly (filled circle). A solid arrow carries a vote to someone who voted, drawn in the colour of that vote." }
                    li { "Dashed, faded arrow: the person voted directly, so their delegation is not used on this proposal." }
                    li { "Hollow dotted circle, \u{201c}not counted\u{201d}: nobody in their chain voted, or the delegations loop. Grey arrows loop; dotted arrows lead nowhere." }
                    li { "A bigger circle with \u{d7}3: that person's vote counts three times, once for each person whose vote ends with them." }
                }
            }
        }
    }
}

#[component]
fn Members(me: Vk, state: GroupState, sel: Option<ProposalId>) -> Element {
    let order = layout::ordered_members(&state);
    let t = sel.map(|p| tally(&state, &p));
    rsx! {
        section { class: "fn-card ld-stack", "data-testid": "members",
            h2 { "Members" }
            ul { class: "ld-list ld-members",
                for vk in order {
                    {
                        let name = explain::member_name(&state, &vk);
                        let you = if vk == me { " (you)" } else { "" };
                        let rep = delegate_of(&state, &vk).map(|d| format!("lets {} vote for them", explain::member_name(&state, &d)));
                        let detail = t.as_ref().map(|t| {
                            use ld_common::Outcome;
                            match &t.per_member[&vk].outcome {
                                Outcome::Counted { choice, voter } if *voter == vk => format!(
                                    "Voted {}. Weight {} (own vote{}).",
                                    explain::choice_word(*choice),
                                    t.weight.get(&vk).copied().unwrap_or(1),
                                    if t.weight.get(&vk).copied().unwrap_or(1) > 1 { " plus delegated votes" } else { "" }
                                ),
                                Outcome::Counted { choice, voter } => format!("Weight 0 here: their vote counts as {} via {}.", explain::choice_word(*choice), explain::member_name(&state, voter)),
                                _ => "Not counted on this proposal.".to_string(),
                            }
                        });
                        rsx! {
                            li { key: "{vk.to_base58()}", "data-testid": "member-row", "data-name": "{name}",
                                span { class: "ld-member-name", "{name}{you}" }
                                if let Some(r) = rep { span { class: "fn-muted ld-member-sub", "{r}" } }
                                if let Some(d) = detail { span { class: "fn-muted ld-member-sub", "{d}" } }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn AddMember(params: GroupParams, state: GroupState) -> Element {
    let mut code_in = use_signal(String::new);
    let busy = use_signal(|| false);
    let text = code_in();
    let decoded = if text.trim().is_empty() { None } else { Some(JoinCode::decode(&text)) };
    let (preview, problem, ok_code) = match &decoded {
        None => (None, None, None),
        Some(Err(e)) => (None, Some(e.clone()), None),
        Some(Ok(c)) if state.members.contains_key(&c.member) => {
            (None, Some(format!("{} (key {}) is already a member of this group.", c.name, c.member.short())), None)
        }
        Some(Ok(c)) => (Some(format!("Add {} (key {}) to the group?", c.name, c.member.short())), None, Some(c.clone())),
    };
    let can_add = ok_code.is_some();
    rsx! {
        section { class: "fn-card ld-stack", "data-testid": "add-member",
            h2 { "Add a member" }
            p { class: "fn-muted", "Paste the join code the person sent you." }
            form { class: "ld-stack",
                onsubmit: move |e| {
                    e.prevent_default();
                    if let Some(c) = ok_code.clone() {
                        run(busy, add_member(params, c), move |_| code_in.set(String::new()));
                    }
                },
                textarea { class: "fn-field fn-mono", "data-testid": "join-code-input", rows: "2", value: "{code_in}", placeholder: "ldjoin1-\u{2026}",
                    oninput: move |e| code_in.set(e.value()) }
                if let Some(p) = preview { p { class: "ld-hint", "data-testid": "add-preview", "{p}" } }
                if let Some(p) = problem { p { class: "ld-error", "data-testid": "add-problem", "{p}" } }
                button { class: "fn-button", r#type: "submit", "data-testid": "add-member-submit", disabled: !can_add || busy(), "Add" }
            }
        }
    }
}
