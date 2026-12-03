//! The page: global state, the event loop that applies node messages, the
//! actions (each ends in a signed record sent as an UPDATE delta), and the
//! components. Browser only.
//!
//! Vote logic is never computed here: results, weights, chains and the
//! picture all come from `ld_common` (via `explain` and `layout`) over the
//! in-memory `GroupState`.
//!
//! Actions and group loads run with `spawn_forever`, in the root scope, so they
//! finish even if the component that started them goes away (the user navigates
//! mid-sign). Anything they set on a component's own signals goes through
//! `put`, which does nothing if that component is gone.

use crate::{api, explain, layout};
use dioxus::dioxus_core::spawn_forever;
use dioxus::prelude::*;
use freenet_stdlib::client_api::{ContractResponse, HostResponse};
use freenet_stdlib::prelude::UpdateData;
use futures::StreamExt;
use ld_common::resolve::{delegate_of, direct_vote};
use ld_common::{
    next_seq, tally, valid_line, valid_text, Choice, Delegation, GroupDelta, GroupParams,
    GroupState, JoinCode, MemberCert, Proposal, ProposalId, Sig, SignedMeta, Vk, Vote, MAX_BODY,
    MAX_GROUP_NAME, MAX_MEMBER_NAME, MAX_PROPOSALS_PER_AUTHOR, MAX_TITLE,
};
use ld_identity_api::{Request, Response};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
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

/// A message for the user. `detail` (the node's own words) is tucked away.
#[derive(Clone, PartialEq)]
struct Message {
    text: String,
    detail: Option<String>,
}

/// A new group whose PUT failed: kept so "Try again" can send it again.
#[derive(Clone, PartialEq)]
struct PendingCreate {
    params: GroupParams,
    me: Vk,
    state: GroupState,
}

/// Which proposal the group view shows.
#[derive(Clone, Copy, PartialEq)]
enum Selection {
    /// The newest one (the default, and it follows new proposals).
    Newest,
    /// None: the picture shows delegations only.
    Nothing,
    One(ProposalId),
}

static CONN: GlobalSignal<Conn> = Signal::global(|| Conn::Connecting);
static VIEWS: GlobalSignal<BTreeMap<GroupParams, GroupView>> = Signal::global(BTreeMap::new);
/// Groups this device has an identity in, from the delegate.
static MINE: GlobalSignal<Vec<GroupParams>> = Signal::global(Vec::new);
static CURRENT: GlobalSignal<Option<GroupParams>> = Signal::global(|| None);
static NOTICE: GlobalSignal<Option<Message>> = Signal::global(|| None);
/// The name typed when joining, kept in memory to rebuild the join code.
static JOIN_NAMES: GlobalSignal<BTreeMap<GroupParams, String>> = Signal::global(BTreeMap::new);
static PENDING_CREATE: GlobalSignal<Option<PendingCreate>> = Signal::global(|| None);
/// Phone width: the picture uses its narrow layout.
static NARROW: GlobalSignal<bool> = Signal::global(api::is_narrow);

thread_local! {
    static REFETCHING: RefCell<BTreeSet<GroupParams>> = const { RefCell::new(BTreeSet::new()) };
}

/// Split "what happened\nthe node's words" into the plain part and the detail.
fn split_message(s: &str) -> Message {
    match s.split_once('\n') {
        Some((a, b)) if !b.trim().is_empty() => Message {
            text: a.trim().to_string(),
            detail: Some(b.trim().to_string()),
        },
        Some((a, _)) => Message {
            text: a.trim().to_string(),
            detail: None,
        },
        None => Message {
            text: s.trim().to_string(),
            detail: None,
        },
    }
}

/// Show a message. An identical one already showing is not repeated.
fn notice(msg: impl AsRef<str>) {
    let m = split_message(msg.as_ref());
    if NOTICE.peek().as_ref() != Some(&m) {
        *NOTICE.write() = Some(m);
    }
}

/// Set a component's signal from a task that may outlive the component.
fn put<T: 'static>(mut s: Signal<T>, v: T) {
    if let Ok(mut w) = s.try_write() {
        *w = v;
    }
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
            spawn_forever(async {
                if let Err(e) = startup().await {
                    *CONN.write() = Conn::Lost(e);
                }
            });
        }
        api::Event::Closed(m) => {
            *CONN.write() = Conn::Lost(format!(
                "The connection to your Freenet node closed. Reload the page to reconnect.\n{m}"
            ));
        }
        api::Event::Failed(m) => {
            // A group that is still being looked for fails a few times before it is found: that is shown
            // on the group's own screen, not as a notice per attempt.
            if !api::route_failure(&m) && !VIEWS.read().values().any(|v| v.loading) {
                notice(format!("Your Freenet node reported a problem.\n{m}"));
            }
        }
        api::Event::Response(resp) => {
            if api::route_response(&resp) {
                return;
            }
            if let HostResponse::ContractResponse(cr) = resp {
                handle_contract(cr);
            }
        }
        api::Event::HashChanged(h) => {
            if *CONN.peek() == Conn::Ready && !h.is_empty() {
                open_link(&h);
            }
        }
        api::Event::Narrow(n) => *NARROW.write() = n,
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
            let Some(p) = params_for(key.id()) else {
                return;
            };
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
            v.error = Some(format!(
                "This group's data failed verification, so it is not shown.\n{e}"
            ));
        }),
    }
}

/// A delta that cannot be read, or has entries that do not apply (or arrives
/// before the group is loaded), may mean this page missed something: ask for
/// the full state again.
fn apply_delta_bytes(p: &GroupParams, bytes: &[u8]) {
    let fits = match GroupDelta::from_bytes(bytes) {
        Err(_) => false,
        Ok(d) => with_view(p, |v| match &mut v.state {
            Some(s) => s.apply_delta(p, &d) == 0,
            None => false,
        }),
    };
    if !fits {
        refetch(*p);
    }
}

/// Fetch a group's full state again, at most once every few seconds.
fn refetch(p: GroupParams) {
    if !REFETCHING.with(|r| r.borrow_mut().insert(p)) {
        return;
    }
    spawn_forever(async move {
        let _ = api::get_group(&p).await;
        api::sleep(Duration::from_secs(3)).await;
        REFETCHING.with(|r| r.borrow_mut().remove(&p));
    });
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
        Response::Error(e) => {
            return Err(format!(
                "Your Freenet identity could not list your groups.\n{e}"
            ))
        }
        _ => return Err("Your Freenet identity gave an unexpected answer.".to_string()),
    }
    *CONN.write() = Conn::Ready;
    if let Some(h) = api::location_hash() {
        open_link(&h);
    }
    Ok(())
}

/// A link from the address bar: open the group. If this device is not in it, the
/// group opens read-only.
fn open_link(link: &str) {
    match GroupParams::from_link(link) {
        Ok(p) => {
            load_group(p);
            *CURRENT.write() = Some(p);
        }
        Err(e) => notice(format!("The group link in the address is not valid.\n{e}")),
    }
}

/// Resets a group's `loading` flag however the load ends.
struct LoadGuard(GroupParams);

impl Drop for LoadGuard {
    fn drop(&mut self) {
        with_view(&self.0, |v| {
            v.loading = false;
            if v.state.is_none() && v.error.is_none() {
                v.error = Some("The network could not find this group. Check the link, or try again in a moment.".to_string());
            }
        });
    }
}

/// GET the group and keep asking until the network answers.
fn load_group(p: GroupParams) {
    let already = with_view(&p, |v| {
        let skip = v.loading || v.state.is_some();
        if !skip {
            v.loading = true;
            v.error = None;
        }
        skip
    });
    if already {
        return;
    }
    spawn_forever(async move {
        let _guard = LoadGuard(p);
        for _ in 0..30 {
            if let Err(e) = api::get_group(&p).await {
                with_view(&p, |v| v.error = Some(e));
                return;
            }
            for _ in 0..30 {
                api::sleep(Duration::from_millis(300)).await;
                if view_of(&p).state.is_some() {
                    return;
                }
            }
        }
    });
}

async fn sign(p: &GroupParams, payload: Vec<u8>) -> Result<Sig, String> {
    match api::delegate(Request::Sign {
        group: p.to_bytes().to_vec(),
        payload,
    })
    .await?
    {
        Response::Signature { signature, .. } => Ok(signature),
        Response::Error(e) => Err(format!("Your Freenet identity would not sign that.\n{e}")),
        _ => Err("Your Freenet identity gave an unexpected answer.".to_string()),
    }
}

fn identity_of(resp: Response) -> Result<(Vec<u8>, Vk), String> {
    match resp {
        Response::Identity { group, public_key } => Ok((group, public_key)),
        Response::Error(e) => Err(format!("Your Freenet identity refused.\n{e}")),
        _ => Err("Your Freenet identity gave an unexpected answer.".to_string()),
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
    let meta = SignedMeta {
        sig: sign(&p, SignedMeta::signing_bytes(&p, &group_name)).await?,
        name: group_name,
    };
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
    GroupState::validate(&p, &state.to_bytes())
        .map_err(|e| format!("The new group did not pass its own check.\n{e}"))?;
    put_new_group(PendingCreate {
        params: p,
        me,
        state,
    })
    .await
}

/// Send a new group to the network. If that fails the group is taken off the
/// screen (it exists only on this device) and kept in `PENDING_CREATE` for a retry.
async fn put_new_group(pc: PendingCreate) -> Result<(), String> {
    let p = pc.params;
    remember_identity(p, pc.me);
    with_view(&p, |v| v.state = Some(pc.state.clone()));
    match api::put_group(&p, pc.state.to_bytes()).await {
        Ok(()) => {
            *PENDING_CREATE.write() = None;
            *CURRENT.write() = Some(p);
            Ok(())
        }
        Err(e) => {
            VIEWS.write().remove(&p);
            MINE.write().retain(|m| *m != p);
            *PENDING_CREATE.write() = Some(pc);
            let m = split_message(&e);
            Err(match m.detail {
                Some(d) => format!("The new group was not saved. {}\n{d}", m.text),
                None => format!("The new group was not saved. {}", m.text),
            })
        }
    }
}

async fn join_group(link: String, name: String) -> Result<(), String> {
    let p = GroupParams::from_link(&link)?;
    let (_, me) = identity_of(
        api::delegate(Request::CreateIdentity {
            group: p.to_bytes().to_vec(),
        })
        .await?,
    )?;
    remember_identity(p, me);
    JOIN_NAMES.write().insert(p, name);
    load_group(p);
    *CURRENT.write() = Some(p);
    Ok(())
}

/// Send a signed change to the network as an UPDATE delta, and show it only
/// once the node has accepted it.
async fn submit(p: &GroupParams, delta: GroupDelta) -> Result<(), String> {
    let (mut trial, _) = state_and_me(p)?;
    if trial.apply_delta(p, &delta) > 0 {
        return Err("That change does not fit the group as this page has it, so it was not sent. Reload the page and try again.".to_string());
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
    if !code.fits(&p) {
        return Err("This code was made for another group.".to_string());
    }
    if state.members.contains_key(&code.member) {
        return Err("That person is already a member of this group.".to_string());
    }
    let sig = sign(&p, MemberCert::signing_bytes(&p, &code.member, &code.name)).await?;
    let cert = MemberCert {
        member: code.member,
        name: code.name,
        sig,
    };
    submit(&p, GroupState::delta_with_member(cert)).await
}

async fn set_delegation(p: GroupParams, target: Option<Vk>) -> Result<(), String> {
    let (state, me) = state_and_me(&p)?;
    let seq = next_seq(state.delegation_seq(&me), api::now_ms());
    let sig = sign(&p, Delegation::signing_bytes(&p, &me, seq, target.as_ref())).await?;
    let d = Delegation {
        delegator: me,
        seq,
        target,
        sig,
    };
    let delta = state.delta_with_delegation(d);
    submit(&p, delta).await
}

async fn cast_vote(
    p: GroupParams,
    proposal: ProposalId,
    choice: Option<Choice>,
) -> Result<(), String> {
    let (state, me) = state_and_me(&p)?;
    let seq = next_seq(state.vote_seq(&me, &proposal), api::now_ms());
    let sig = sign(&p, Vote::signing_bytes(&p, &me, &proposal, seq, choice)).await?;
    let v = Vote {
        voter: me,
        proposal,
        seq,
        choice,
        sig,
    };
    let delta = state.delta_with_vote(v);
    submit(&p, delta).await
}

async fn propose(p: GroupParams, title: String, body: String) -> Result<ProposalId, String> {
    let (state, me) = state_and_me(&p)?;
    let created = api::now_ms();
    let sig = sign(&p, Proposal::signing_bytes(&p, &me, created, &title, &body)).await?;
    let prop = Proposal {
        author: me,
        created,
        title,
        body,
        sig,
    };
    let id = prop.id(&p);
    let delta = state.delta_with_proposal(prop);
    submit(&p, delta).await?;
    Ok(id)
}

/// Run an action in the root scope (it finishes even if the clicked component
/// goes away); show its error, if any, and keep `busy` true meanwhile.
fn run<T: 'static>(
    busy: Signal<bool>,
    f: impl Future<Output = Result<T, String>> + 'static,
    then: impl FnOnce(T) + 'static,
) {
    spawn_forever(async move {
        put(busy, true);
        match f.await {
            Ok(v) => then(v),
            Err(e) => notice(e),
        }
        put(busy, false);
    });
}

// ---------------------------------------------------------------- components

pub fn app() -> Element {
    use_hook(
        || match api::app_id_from_location().and_then(api::connect) {
            Ok(mut rx) => {
                spawn_forever(async move {
                    while let Some(ev) = rx.next().await {
                        handle_event(ev);
                    }
                });
            }
            Err(e) => *CONN.write() = Conn::Unsupported(e),
        },
    );

    let conn = CONN();
    let current = CURRENT();
    rsx! {
        document::Stylesheet { href: TOKENS_CSS }
        document::Stylesheet { href: COMPONENTS_CSS }
        document::Stylesheet { href: APP_CSS }
        div { class: "fn-app ld-app",
            header { class: "ld-header",
                div { class: "ld-brand",
                    span { class: "ld-brand-mark", "aria-hidden": "true",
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
                    Conn::Lost(msg) => {
                        let m = split_message(&msg);
                        rsx! { div { class: "fn-card ld-stack", "data-testid": "conn-lost",
                            h1 { "Not connected" }
                            p { "{m.text}" }
                            if let Some(d) = m.detail { p { class: "fn-muted ld-detail", "{d}" } }
                        } }
                    }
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
                p { "One key is one vote: the person who started the group decides who is in." }
                p { "data-testid": "footer-source",
                    "Source code and issues: "
                    a { href: "https://github.com/freenet/liquid-democracy", "github.com/freenet/liquid-democracy" }
                }
            }
        }
    }
}

#[component]
fn Notice() -> Element {
    let n = NOTICE();
    match n {
        None => rsx! {},
        Some(m) => rsx! {
            div { class: "ld-notice", role: "alert", "data-testid": "notice",
                div { class: "ld-stack ld-notice-text",
                    span { "{m.text}" }
                    if let Some(d) = m.detail {
                        details { class: "ld-detail",
                            summary { "Details" }
                            p { class: "fn-mono", "{d}" }
                        }
                    }
                }
                button { class: "fn-button fn-button--secondary ld-small", onclick: move |_| *NOTICE.write() = None, "Dismiss" }
            }
        },
    }
}

#[component]
fn CopyButton(text: String, label: String, testid: String) -> Element {
    let done = use_signal(|| false);
    rsx! {
        button {
            class: "fn-button fn-button--secondary",
            r#type: "button",
            "data-testid": "{testid}",
            onclick: move |_| {
                let t = text.clone();
                spawn_forever(async move {
                    if api::copy_to_clipboard(&t).await {
                        put(done, true);
                        api::sleep(Duration::from_secs(2)).await;
                        put(done, false);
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

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

#[component]
fn Home() -> Element {
    let mut group_in = use_signal(String::new);
    let mut my_name = use_signal(String::new);
    let mut link_in = use_signal(String::new);
    let mut join_name = use_signal(String::new);
    let busy_create = use_signal(|| false);
    let busy_join = use_signal(|| false);
    let busy_retry = use_signal(|| false);
    let mine = MINE();
    let pending = PENDING_CREATE();

    let create_ok =
        valid_line(&group_in(), MAX_GROUP_NAME) && valid_line(&my_name(), MAX_MEMBER_NAME);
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
            if let Some(pc) = pending {
                section { class: "fn-card ld-stack", "data-testid": "pending-create",
                    h2 { "\u{201c}{pc.state.meta.name}\u{201d} was not saved" }
                    p { "The network did not confirm your new group. It exists only on this device so far." }
                    div { class: "ld-votes",
                        button { class: "fn-button", r#type: "button", "data-testid": "retry-create", disabled: busy_retry(),
                            onclick: move |_| { run(busy_retry, put_new_group(pc.clone()), |_| {}); },
                            "Try again"
                        }
                        button { class: "fn-button fn-button--secondary", r#type: "button", disabled: busy_retry(),
                            onclick: move |_| *PENDING_CREATE.write() = None,
                            "Discard it"
                        }
                    }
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
                            {
                                let v = view_of(&p);
                                let sub = v.state.as_ref().map(|s| {
                                    let owner = explain::member_name(s, &p.owner);
                                    let waiting = v.me.is_some_and(|me| !s.is_member(&me));
                                    if waiting {
                                        format!("Waiting for {owner} to add you")
                                    } else {
                                        format!("Started by {owner} \u{b7} {}", plural(s.members.len(), "member", "members"))
                                    }
                                });
                                rsx! {
                                    li { key: "{p.to_link()}",
                                        button { class: "fn-nav-item ld-group-item", r#type: "button",
                                            onclick: move |_| { load_group(p); *CURRENT.write() = Some(p); },
                                            match group_name(&p) {
                                                Some(n) => rsx! { span { class: "ld-group-name", "{n}" } },
                                                None => rsx! { span { class: "fn-muted", "Loading\u{2026}" } },
                                            }
                                            if let Some(s) = sub { span { class: "fn-muted ld-member-sub", "{s}" } }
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
}

fn newest(state: &GroupState) -> Option<ProposalId> {
    state
        .proposals
        .iter()
        .max_by(|a, b| a.1.created.cmp(&b.1.created).then(b.0.cmp(a.0)))
        .map(|(id, _)| *id)
}

fn resolve_selection(sel: Selection, state: &GroupState) -> Option<ProposalId> {
    match sel {
        Selection::Nothing => None,
        Selection::One(id) if state.proposals.contains_key(&id) => Some(id),
        _ => newest(state),
    }
}

#[component]
fn GroupScreen(params: GroupParams) -> Element {
    let selected = use_signal(|| Selection::Newest);
    let view = VIEWS.read().get(&params).cloned().unwrap_or_default();
    let back = rsx! {
        button { class: "fn-button fn-button--secondary ld-back", r#type: "button", "data-testid": "back",
            onclick: move |_| *CURRENT.write() = None, "\u{2190} All groups" }
    };
    let Some(state) = view.state else {
        return rsx! { div { class: "fn-card ld-stack",
            {back}
            match view.error {
                Some(e) => {
                    let m = split_message(&e);
                    rsx! {
                        p { class: "ld-error", "{m.text}" }
                        if let Some(d) = m.detail { p { class: "fn-muted ld-detail", "{d}" } }
                    }
                }
                None => rsx! { p { class: "fn-muted", "data-testid": "looking", "Looking for this group on the network\u{2026} This can take a minute." } },
            }
            if !view.loading {
                button { class: "fn-button", r#type: "button", onclick: move |_| load_group(params), "Try again" }
            }
        } };
    };
    match view.me {
        Some(me) if state.is_member(&me) => {
            rsx! { MemberView { params, me, state, selected, back } }
        }
        Some(me) => rsx! { Waiting { params, me, state, selected, back } },
        None => rsx! { WatchView { params, state, selected, back } },
    }
}

/// A member's group screen.
#[component]
fn MemberView(
    params: GroupParams,
    me: Vk,
    state: GroupState,
    selected: Signal<Selection>,
    back: Element,
) -> Element {
    let link = params.to_link();
    let is_owner = me == params.owner;
    let owner = explain::member_name(&state, &params.owner);
    rsx! {
        div { class: "ld-stack",
            div { class: "ld-grouphead",
                {back}
                h1 { class: "ld-group-title", "data-testid": "group-title", "{state.meta.name}" }
                div { class: "ld-invite",
                    CopyButton { text: link.clone(), label: "Invite someone: copy group link".to_string(), testid: "copy-group-link".to_string() }
                    p { class: "ld-hint ld-invite-note", "data-testid": "invite-note",
                        if is_owner { "They\u{2019}ll send you a code. Paste it under Add a member." } else { "Only {owner} can add people." }
                    }
                }
            }
            if state.members.len() < 2 {
                p { class: "ld-hint", "data-testid": "empty-group", "A group needs at least two people. Copy the group link and send it to someone." }
            }
            GroupBody { params, state, me: Some(me), selected }
        }
    }
}

/// Someone with the link who is not a member (and has not asked to join).
#[component]
fn WatchView(
    params: GroupParams,
    state: GroupState,
    selected: Signal<Selection>,
    back: Element,
) -> Element {
    let mut asking = use_signal(|| false);
    let mut name_in = use_signal(String::new);
    let busy = use_signal(|| false);
    let name_ok = valid_line(&name_in(), MAX_MEMBER_NAME);
    let link = params.to_link();
    rsx! {
        div { class: "ld-stack",
            div { class: "ld-grouphead",
                {back}
                h1 { class: "ld-group-title", "data-testid": "group-title", "{state.meta.name}" }
            }
            section { class: "fn-card ld-stack ld-watch", "data-testid": "watch-banner",
                p { "You are watching this group. Votes and delegations are public to anyone with the link." }
                if asking() {
                    form { class: "ld-stack",
                        onsubmit: move |e| {
                            e.prevent_default();
                            if !name_ok { return; }
                            run(busy, join_group(link.clone(), name_in().trim().to_string()), |_| {});
                        },
                        label { class: "ld-label-text", "Your name in this group"
                            input { class: "fn-field", "data-testid": "watch-join-name", value: "{name_in}", maxlength: "{MAX_MEMBER_NAME}",
                                oninput: move |e| name_in.set(e.value()) }
                        }
                        div { class: "ld-votes",
                            button { class: "fn-button", r#type: "submit", "data-testid": "watch-join-submit", disabled: !name_ok || busy(), "Ask to join" }
                            button { class: "fn-button fn-button--secondary", r#type: "button", onclick: move |_| asking.set(false), "Cancel" }
                        }
                    }
                } else {
                    div {
                        button { class: "fn-button", r#type: "button", "data-testid": "watch-join", onclick: move |_| asking.set(true), "Join this group" }
                    }
                }
            }
            GroupBody { params, state, me: None, selected }
        }
    }
}

#[component]
fn Waiting(
    params: GroupParams,
    me: Vk,
    state: GroupState,
    selected: Signal<Selection>,
    back: Element,
) -> Element {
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
                h1 { "You\u{2019}ve asked to join \u{201c}{state.meta.name}\u{201d}" }
                match code {
                    Some(c) => rsx! {
                        ol { class: "ld-steps",
                            li { "Copy your join code."
                                code { class: "ld-code fn-mono", "data-testid": "join-code", "{c}" }
                                div { CopyButton { text: c.clone(), label: "Copy code".to_string(), testid: "copy-join-code".to_string() } }
                            }
                            li { "Send it to {owner_name} any way you like (a message, an email, in person)." }
                            li { "This page updates by itself when {owner_name} adds you." }
                        }
                    },
                    None => rsx! {
                        p { "Type your name again to get your join code." }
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
                p { class: "ld-waiting", role: "status", "You can close this page. The group stays under Your groups." }
            }
            h2 { class: "ld-below", "While you wait: the group as it stands" }
            GroupBody { params, state, me: None, selected }
        }
    }
}

fn bar_widths(yes: u32, no: u32, un: u32) -> (f32, f32, f32) {
    let total = (yes + no + un).max(1) as f32;
    (
        yes as f32 * 100.0 / total,
        no as f32 * 100.0 / total,
        un as f32 * 100.0 / total,
    )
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

/// The group's content. `me` is `Some` for a member (controls shown) and `None`
/// for someone watching (read-only).
#[component]
fn GroupBody(
    params: GroupParams,
    state: GroupState,
    me: Option<Vk>,
    selected: Signal<Selection>,
) -> Element {
    let sel = resolve_selection(selected(), &state);
    let is_owner = me == Some(params.owner);
    rsx! {
        div { class: "ld-grid",
            div { class: "ld-decision ld-stack",
                match sel {
                    Some(pid) => rsx! { SelectedProposal { params, me, state: state.clone(), pid } },
                    None if state.proposals.is_empty() => rsx! {},
                    None => rsx! { section { class: "fn-card ld-stack", "data-testid": "no-selection",
                        p { class: "fn-muted", "No proposal is selected. Pick one in the list to see its result." }
                    } },
                }
            }
            div { class: "ld-picturecol",
                Picture { state: state.clone(), selected: sel, me, selected_sig: selected }
            }
            div { class: "ld-rest ld-stack",
                Proposals { params, me, state: state.clone(), selected, sel }
                if let Some(me) = me { Representative { params, me, state: state.clone() } }
                Members { me, owner: params.owner, state: state.clone(), sel }
                if is_owner { AddMember { params, state: state.clone() } }
            }
        }
    }
}

#[component]
fn Representative(params: GroupParams, me: Vk, state: GroupState) -> Element {
    let mut choosing = use_signal(|| false);
    let mut confirm = use_signal(|| None::<Vk>);
    let busy = use_signal(|| false);
    let current = explain::representative_of(&state, &me);
    let others: Vec<Vk> = {
        let mut v: Vec<_> = state
            .members
            .values()
            .filter(|c| c.member != me)
            .map(|c| c.member)
            .collect();
        v.sort_by_key(|vk| explain::member_name(&state, vk).to_lowercase());
        v
    };
    let sentence = explain::representative_sentence(&state, &me);
    let confirming = confirm().filter(|c| state.members.contains_key(c));
    let open_label = if choosing() {
        "Close"
    } else if current.is_some() {
        "Change"
    } else {
        "Choose someone"
    };
    rsx! {
        section { class: "fn-card ld-stack", "data-testid": "representative",
            h2 { "Your representative" }
            p { "data-testid": "representative-text", "{sentence}" }
            button { class: "fn-button fn-button--secondary", r#type: "button", "data-testid": "change-rep",
                onclick: move |_| { choosing.toggle(); confirm.set(None); },
                "{open_label}"
            }
            if choosing() {
                ul { class: "ld-list", "data-testid": "rep-choices",
                    for vk in others {
                        {
                            let name = explain::member_label(&state, &vk);
                            let plain = explain::member_name(&state, &vk);
                            let theirs = explain::representative_of(&state, &vk)
                                .map(|d| format!("lets {} vote for them", explain::member_label(&state, &d)));
                            let warn = explain::loop_warning(&state, &me, &vk);
                            let has_warn = warn.is_some();
                            rsx! {
                                li { key: "{vk.to_base58()}",
                                    button { class: "fn-nav-item ld-group-item ld-choice", r#type: "button", disabled: busy(),
                                        "aria-selected": if current == Some(vk) { "true" } else { "false" },
                                        "data-testid": "rep-{plain}",
                                        "data-loop": if has_warn { "true" } else { "false" },
                                        onclick: move |_| {
                                            if has_warn {
                                                confirm.set(Some(vk));
                                            } else {
                                                choosing.set(false);
                                                run(busy, set_delegation(params, Some(vk)), |_| {});
                                            }
                                        },
                                        span { "{name}" }
                                        if let Some(t) = theirs { span { class: "fn-muted ld-member-sub", "{t}" } }
                                        if let Some(w) = warn { span { class: "ld-warn", "data-testid": "loop-warning", "\u{26a0} {w}" } }
                                    }
                                }
                            }
                        }
                    }
                    li {
                        button { class: "fn-nav-item ld-group-item", r#type: "button", disabled: busy(),
                            "aria-selected": if current.is_none() { "true" } else { "false" },
                            "data-testid": "rep-nobody",
                            onclick: move |_| { choosing.set(false); run(busy, set_delegation(params, None), |_| {}); },
                            "Nobody: I vote on my own"
                        }
                    }
                }
                if let Some(c) = confirming {
                    div { class: "ld-confirm ld-stack", "data-testid": "loop-confirm",
                        p { "{explain::member_name(&state, &c)} would send your vote back to you, so it would not be counted unless you vote yourself. Choose them anyway?" }
                        div { class: "ld-votes",
                            button { class: "fn-button", r#type: "button", "data-testid": "loop-confirm-yes",
                                onclick: move |_| { choosing.set(false); confirm.set(None); run(busy, set_delegation(params, Some(c)), |_| {}); },
                                "Choose anyway" }
                            button { class: "fn-button fn-button--secondary", r#type: "button", onclick: move |_| confirm.set(None), "Cancel" }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn Proposals(
    params: GroupParams,
    me: Option<Vk>,
    state: GroupState,
    selected: Signal<Selection>,
    sel: Option<ProposalId>,
) -> Element {
    let mut adding = use_signal(|| false);
    let mut title = use_signal(String::new);
    let mut body = use_signal(String::new);
    let busy = use_signal(|| false);
    let mine_count = me
        .map(|m| state.proposals.values().filter(|p| p.author == m).count())
        .unwrap_or(0);
    let at_limit = mine_count >= MAX_PROPOSALS_PER_AUTHOR;
    let mut list: Vec<(ProposalId, &Proposal)> =
        state.proposals.iter().map(|(id, p)| (*id, p)).collect();
    list.sort_by(|a, b| b.1.created.cmp(&a.1.created).then(a.0.cmp(&b.0)));
    let form_ok = valid_line(&title(), MAX_TITLE) && valid_text(&body(), MAX_BODY);

    rsx! {
        section { class: "fn-card ld-stack", "data-testid": "proposals",
            h2 { "Proposals" }
            if list.is_empty() { p { class: "fn-muted", "No proposals yet." } }
            ul { class: "ld-list",
                for (id, p) in list {
                    {
                        let t = tally(&state, &id);
                        let is_sel = sel == Some(id);
                        rsx! {
                            li { key: "{id.to_base58()}",
                                button { class: "fn-nav-item ld-proposal", r#type: "button", "data-testid": "proposal-item",
                                    "aria-selected": if is_sel { "true" } else { "false" },
                                    onclick: move |_| { let mut s = selected; s.set(if is_sel { Selection::Nothing } else { Selection::One(id) }); },
                                    span { class: "ld-proposal-title", "{p.title}" }
                                    span { class: "ld-proposal-nums fn-muted", "Yes {t.yes} \u{b7} No {t.no} \u{b7} Not counted {t.unresolved}" }
                                    ResultBar { yes: t.yes, no: t.no, un: t.unresolved }
                                }
                            }
                        }
                    }
                }
            }
            if me.is_some() {
                button { class: "fn-button", r#type: "button", "data-testid": "new-proposal", disabled: at_limit,
                    onclick: move |_| adding.toggle(),
                    if adding() { "Cancel" } else { "New proposal" }
                }
                if at_limit {
                    p { class: "ld-hint", "data-testid": "proposal-limit", "Each person can have {MAX_PROPOSALS_PER_AUTHOR} proposals in a group, and you have that many." }
                }
            }
            if adding() && !at_limit {
                form { class: "ld-stack", "data-testid": "proposal-form",
                    onsubmit: move |e| {
                        e.prevent_default();
                        if !form_ok { return; }
                        let (t, b) = (title().trim().to_string(), body().trim().to_string());
                        run(busy, propose(params, t, b), move |id| {
                            put(selected, Selection::One(id));
                            put(adding, false);
                            put(title, String::new());
                            put(body, String::new());
                        });
                    },
                    p { class: "ld-hint", "Members vote Yes or No." }
                    label { class: "ld-label-text", "Title"
                        input { class: "fn-field", "data-testid": "proposal-title", value: "{title}", maxlength: "{MAX_TITLE}",
                            placeholder: "What should the group decide?", oninput: move |e| title.set(e.value()) }
                    }
                    label { class: "ld-label-text", "Description (optional)"
                        textarea { class: "fn-field", "data-testid": "proposal-body", rows: "3", value: "{body}",
                            placeholder: "Anything that helps people decide", oninput: move |e| body.set(e.value()) }
                    }
                    button { class: "fn-button", r#type: "submit", "data-testid": "submit-proposal", disabled: !form_ok || busy(), "Add proposal" }
                }
            }
        }
    }
}

#[component]
fn SelectedProposal(
    params: GroupParams,
    me: Option<Vk>,
    state: GroupState,
    pid: ProposalId,
) -> Element {
    let busy = use_signal(|| false);
    let Some(p) = state.proposals.get(&pid) else {
        return rsx! {};
    };
    let t = tally(&state, &pid);
    let line = explain::result_line(&t);
    let author = explain::member_name(&state, &p.author);
    let mine = me.and_then(|m| direct_vote(&state, &m, &pid));
    let sentence = me.map(|m| explain::vote_sentence(&state, &pid, &m));
    let rep = me.and_then(|m| explain::representative_of(&state, &m));
    let withdraw = match rep {
        Some(d) => format!("Let {} decide instead", explain::member_name(&state, &d)),
        None => "Take my vote back".to_string(),
    };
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
            p { class: "ld-result", "data-testid": "result-line", title: explain::NOT_COUNTED_HINT, "{line}" }
            ResultBar { yes: t.yes, no: t.no, un: t.unresolved }
            if me.is_some() {
                div { class: "ld-votes",
                    {btn(Choice::Yes)}
                    {btn(Choice::No)}
                    button { class: "fn-button fn-button--secondary", r#type: "button", "data-testid": "vote-withdraw",
                        disabled: mine.is_none() || busy(),
                        onclick: move |_| { run(busy, cast_vote(params, pid, None), |_| {}); },
                        "{withdraw}"
                    }
                }
                if mine.is_none() {
                    p { class: "ld-hint", "data-testid": "withdraw-hint", "You haven\u{2019}t voted yourself, so there is nothing to take back." }
                }
                if let Some(s) = sentence { p { "data-testid": "vote-sentence", "{s}" } }
            }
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

/// A small drawn sample for the legend, in the same classes as the picture.
fn swatch(s: layout::Swatch) -> Element {
    use layout::Swatch::*;
    let arrow = |cls: &'static str| {
        rsx! {
            svg { class: "ld-swatch", view_box: "0 0 36 14", width: "36", height: "14", "aria-hidden": "true",
                g { class: "ld-arrow ld-arrow--{cls}",
                    path { class: "ld-arrow-line", d: "M2 7 L25 7", fill: "none" }
                    polygon { class: "ld-arrow-head", points: "34 7 25 3 25 11" }
                }
            }
        }
    };
    let node = |cls: &'static str, r: &'static str, mark: &'static str| {
        rsx! {
            svg { class: "ld-swatch", view_box: "0 0 22 22", width: "22", height: "22", "aria-hidden": "true",
                g { class: "ld-node ld-node--{cls}",
                    circle { class: "ld-node-circle", cx: "11", cy: "11", r: "{r}" }
                    if !mark.is_empty() { text { class: "ld-weight", x: "11", y: "11", text_anchor: "middle", dominant_baseline: "central", "{mark}" } }
                }
            }
        }
    };
    match s {
        ArrowNeutral => arrow("neutral"),
        ArrowYes => arrow("yes"),
        ArrowNo => arrow("no"),
        ArrowOverridden => arrow("overridden"),
        ArrowCycle => arrow("cycle"),
        ArrowUnresolved => arrow("unresolved"),
        NodeOne => node("plain", "7", ""),
        NodeDirectYes => node("direct-yes", "7", ""),
        NodeDirectNo => node("direct-no", "7", ""),
        NodeCountedYes => node("counted-yes", "7", ""),
        NodeCountedNo => node("counted-no", "7", ""),
        NodeNotCounted => node("not-counted", "7", ""),
        NodeWeight => node("plain", "10", "\u{d7}"),
    }
}

#[component]
fn Picture(
    state: GroupState,
    selected: Option<ProposalId>,
    me: Option<Vk>,
    selected_sig: Signal<Selection>,
) -> Element {
    let density = if NARROW() {
        layout::Density::Narrow
    } else {
        layout::Density::Wide
    };
    let l = layout::compute(&state, selected.as_ref(), me.as_ref(), density);
    let (x, y, w, h) = l.view_box;
    let mut caption = use_signal(String::new);
    let summary = match selected {
        Some(p) => format!(
            "Delegation picture for the selected proposal: {}",
            explain::result_line(&tally(&state, &p))
        ),
        None => "Delegation picture: who lets whom vote for them".to_string(),
    };
    let items = layout::legend(&l, selected.is_some());
    let (name_px, sub_px) = (l.name_px, l.sub_px);
    rsx! {
        section { class: "fn-card ld-stack", "data-testid": "picture-card",
            div { class: "ld-picture-head",
                h2 { "Who votes for whom" }
                if selected.is_some() {
                    button { class: "fn-button fn-button--secondary ld-small", r#type: "button", onclick: move |_| selected_sig.set(Selection::Nothing), "Show delegations only" }
                }
            }
            svg { class: "ld-picture", "data-testid": "picture", view_box: "{x} {y} {w} {h}", role: "img", "aria-label": "{summary}",
                // Never blown up past 1.3x, so a group of one or two is not drawn enormous.
                style: "max-width:{w * 1.3}px",
                circle { class: "ld-ring", cx: "0", cy: "0", r: "{l.ring_r}" }
                for a in l.arrows.iter() {
                    {
                        let (t1, t2, t3) = (a.title.clone(), a.title.clone(), a.title.clone());
                        rsx! {
                            g { key: "{a.from.to_base58()}", class: "ld-arrow ld-arrow--{arrow_class(a.style)}", tabindex: "0",
                                "data-testid": "arrow", "data-style": "{arrow_class(a.style)}",
                                onmouseenter: move |_| caption.set(t1.clone()),
                                onfocus: move |_| caption.set(t2.clone()),
                                onclick: move |_| caption.set(t3.clone()),
                                onmouseleave: move |_| caption.set(String::new()),
                                path { class: "ld-arrow-hit", d: "{a.path}", fill: "none" }
                                path { class: "ld-arrow-line", d: "{a.path}", fill: "none" }
                                polygon { class: "ld-arrow-head", points: "{a.head}" }
                            }
                        }
                    }
                }
                for n in l.nodes.iter() {
                    {
                        let (t1, t2, t3) = (n.title.clone(), n.title.clone(), n.title.clone());
                        let anchor = match n.anchor { layout::Anchor::Start => "start", layout::Anchor::Middle => "middle", layout::Anchor::End => "end" };
                        rsx! {
                            g { key: "{n.id.to_base58()}", class: "ld-node ld-node--{node_class(n.kind)}", class: if n.is_me { "ld-node--me" }, tabindex: "0",
                                "data-testid": "node", "data-name": "{n.name}", "data-kind": "{node_class(n.kind)}", "data-weight": "{n.weight}",
                                onmouseenter: move |_| caption.set(t1.clone()),
                                onfocus: move |_| caption.set(t2.clone()),
                                onclick: move |_| caption.set(t3.clone()),
                                onmouseleave: move |_| caption.set(String::new()),
                                circle { class: "ld-node-circle", cx: "{n.cx}", cy: "{n.cy}", r: "{n.r}", style: "r:{n.r}px" }
                                if n.weight > 1 {
                                    text { class: "ld-weight", x: "{n.cx}", y: "{n.cy}", text_anchor: "middle", dominant_baseline: "central", style: "font-size:{name_px}px", "\u{d7}{n.weight}" }
                                }
                                text { class: "ld-name", x: "{n.label_x}", y: "{n.name_y}", text_anchor: "{anchor}", style: "font-size:{name_px}px", "{n.label}" }
                                if let Some(s) = &n.sub_label {
                                    text { class: "ld-sub", x: "{n.label_x}", y: "{n.sub_y}", text_anchor: "{anchor}", style: "font-size:{sub_px}px", "{s}" }
                                }
                            }
                        }
                    }
                }
            }
            p { class: "ld-caption", role: "status", "data-testid": "picture-caption",
                if caption().is_empty() { "Hover or tap a person or an arrow for details" } else { "{caption}" }
            }
            if !items.is_empty() {
                ul { class: "ld-legend", "data-testid": "legend",
                    for it in items {
                        li { class: "ld-legend-item",
                            {swatch(it.swatch)}
                            span { "{it.text}" }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn Members(me: Option<Vk>, owner: Vk, state: GroupState, sel: Option<ProposalId>) -> Element {
    let order = layout::ordered_members(&state);
    let t = sel.map(|p| tally(&state, &p));
    rsx! {
        section { class: "fn-card ld-stack", "data-testid": "members",
            h2 { "Members" }
            ul { class: "ld-list ld-members",
                for vk in order {
                    {
                        let name = explain::member_label(&state, &vk);
                        let plain = explain::member_name(&state, &vk);
                        let you = if me == Some(vk) { " (you)" } else { "" };
                        let started = if vk == owner { " (started the group)" } else { "" };
                        let rep = delegate_of(&state, &vk).map(|d| format!("lets {} vote for them", explain::member_name(&state, &d)));
                        let detail = t.as_ref().map(|t| explain::member_detail(&state, t, &vk));
                        rsx! {
                            li { key: "{vk.to_base58()}", "data-testid": "member-row", "data-name": "{plain}",
                                span { class: "ld-member-name", "{name}{you}{started}" }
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
    let decoded = if text.trim().is_empty() {
        None
    } else {
        Some(JoinCode::decode(&text))
    };
    let (preview, problem, ok_code) = match &decoded {
        None => (None, None, None),
        Some(Err(e)) => (None, Some(e.clone()), None),
        Some(Ok(c)) if !c.fits(&params) => (
            None,
            Some("This code was made for another group.".to_string()),
            None,
        ),
        Some(Ok(c)) if state.members.contains_key(&c.member) => (
            None,
            Some(format!(
                "{} (key {}) is already a member of this group.",
                c.name,
                c.member.short()
            )),
            None,
        ),
        Some(Ok(c)) => (
            Some(format!(
                "Add {} (key {}) to the group?",
                c.name,
                c.member.short()
            )),
            None,
            Some(c.clone()),
        ),
    };
    let same_name = ok_code
        .as_ref()
        .is_some_and(|c| explain::name_in_use(&state, &c.name));
    let can_add = ok_code.is_some();
    rsx! {
        section { class: "fn-card ld-stack", "data-testid": "add-member",
            h2 { "Add a member" }
            p { class: "fn-muted", "Paste the join code the person sent you." }
            form { class: "ld-stack",
                onsubmit: move |e| {
                    e.prevent_default();
                    if let Some(c) = ok_code.clone() {
                        run(busy, add_member(params, c), move |_| put(code_in, String::new()));
                    }
                },
                textarea { class: "fn-field fn-mono", "data-testid": "join-code-input", rows: "2", value: "{code_in}", placeholder: "ldjoin2-\u{2026}",
                    oninput: move |e| code_in.set(e.value()) }
                if let Some(p) = preview { p { class: "ld-hint", "data-testid": "add-preview", "{p}" } }
                if same_name { p { class: "ld-warn", "data-testid": "add-same-name", "\u{26a0} Someone in this group already has this name. They will be told apart by a short key." } }
                if let Some(p) = problem { p { class: "ld-error", "data-testid": "add-problem", "{p}" } }
                button { class: "fn-button", r#type: "submit", "data-testid": "add-member-submit", disabled: !can_add || busy(), "Add" }
            }
        }
    }
}
