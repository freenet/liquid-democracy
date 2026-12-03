//! The connection to the Freenet node, the identity delegate, and the group
//! contract operations. Browser only.
//!
//! The client API has no request ids, so replies are matched by what they
//! are: contract replies by contract id, and delegate replies by sending one
//! delegate request at a time. Inbound messages never touch UI state here:
//! the WebSocket callbacks only queue an [`Event`], and the app's event loop
//! (which runs inside the Dioxus runtime) applies it.

use freenet_stdlib::client_api::{
    ClientError, ClientRequest, ContractRequest, ContractResponse, DelegateRequest, HostResponse,
    WebApi,
};
use freenet_stdlib::prelude::{
    ApplicationMessage, ContractCode, ContractContainer, ContractInstanceId, ContractKey,
    ContractWasmAPIVersion, Delegate, DelegateCode, DelegateContainer, DelegateKey,
    DelegateWasmAPIVersion, InboundDelegateMsg, OutboundDelegateMsg, Parameters, UpdateData,
    WrappedContract, WrappedState,
};
use futures::channel::{mpsc, oneshot};
use futures::future::{select, Either};
use futures::lock::Mutex as AsyncMutex;
use ld_common::GroupParams;
use ld_identity_api::{Request, Response};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

/// The group contract and identity delegate, built by scripts/build-wasm.sh.
const GROUP_WASM: &[u8] = include_bytes!("../../published/ld_group_contract.wasm");
const DELEGATE_WASM: &[u8] = include_bytes!("../../published/ld_identity_delegate.wasm");

const DELEGATE_TIMEOUT: Duration = Duration::from_secs(20);
const REGISTER_TIMEOUT: Duration = Duration::from_secs(10);
const PUT_TIMEOUT: Duration = Duration::from_secs(60);
const UPDATE_TIMEOUT: Duration = Duration::from_secs(30);

pub enum Event {
    Open,
    Closed(String),
    Response(HostResponse),
    Failed(String),
}

type DelegateReply = Result<Vec<OutboundDelegateMsg>, String>;
type UpdateWaiter = (String, oneshot::Sender<Result<(), String>>);

thread_local! {
    static TX: RefCell<Option<mpsc::UnboundedSender<Event>>> = const { RefCell::new(None) };
    static API: Rc<AsyncMutex<Option<WebApi>>> = Rc::new(AsyncMutex::new(None));
    static DELEGATE_LOCK: Rc<AsyncMutex<()>> = Rc::new(AsyncMutex::new(()));
    static DELEGATE_WAIT: RefCell<Option<oneshot::Sender<DelegateReply>>> = const { RefCell::new(None) };
    static PUT_WAIT: RefCell<HashMap<String, oneshot::Sender<()>>> = RefCell::new(HashMap::new());
    // One UPDATE in flight at a time, so a node error can be attributed to it.
    static UPDATE_LOCK: Rc<AsyncMutex<()>> = Rc::new(AsyncMutex::new(()));
    static UPDATE_WAIT: RefCell<Option<UpdateWaiter>> = const { RefCell::new(None) };
    static APP_ID: RefCell<Option<ContractInstanceId>> = const { RefCell::new(None) };
    static CODE: ContractCode<'static> = ContractCode::from(GROUP_WASM);
}

/// The id of this webapp, read from `/v1/contract/web/<id>/...`.
pub fn app_id_from_location() -> Result<ContractInstanceId, String> {
    let path = web_sys::window()
        .and_then(|w| w.location().pathname().ok())
        .unwrap_or_default();
    let mut parts = path.split('/');
    while let Some(p) = parts.next() {
        if p == "web" {
            if let Some(id) = parts.next() {
                return id
                    .parse::<ContractInstanceId>()
                    .map_err(|e| format!("this page's address does not contain a contract id: {e}"));
            }
        }
    }
    Err("Open this app through your Freenet node (an address like /v1/contract/web/<id>/).".to_string())
}

/// The location hash without its `#`, if any.
pub fn location_hash() -> Option<String> {
    let h = web_sys::window()?.location().hash().ok()?;
    let h = h.trim_start_matches('#').trim();
    (!h.is_empty()).then(|| h.to_string())
}

pub fn now_ms() -> u64 {
    js_sys::Date::now() as u64
}

pub async fn sleep(d: Duration) {
    let promise = js_sys::Promise::new(&mut |resolve, _| {
        if let Some(w) = web_sys::window() {
            let _ = w.set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, d.as_millis() as i32);
        }
    });
    let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
}

/// Run `f` with a time limit.
async fn with_timeout<T>(d: Duration, f: impl std::future::Future<Output = T>) -> Option<T> {
    futures::pin_mut!(f);
    match select(f, Box::pin(sleep(d))).await {
        Either::Left((v, _)) => Some(v),
        Either::Right(_) => None,
    }
}

pub async fn copy_to_clipboard(text: &str) -> bool {
    let go = || -> Option<js_sys::Promise> {
        let nav = js_sys::Reflect::get(&web_sys::window()?.into(), &"navigator".into()).ok()?;
        let clip = js_sys::Reflect::get(&nav, &"clipboard".into()).ok()?;
        let f: js_sys::Function = js_sys::Reflect::get(&clip, &"writeText".into()).ok()?.into();
        f.call1(&clip, &text.into()).ok()?.dyn_into().ok()
    };
    use wasm_bindgen::JsCast;
    match go() {
        Some(p) => wasm_bindgen_futures::JsFuture::from(p).await.is_ok(),
        None => false,
    }
}

pub fn contract_key(params: &GroupParams) -> ContractKey {
    CODE.with(|code| {
        ContractKey::from_params_and_code(Parameters::from(params.to_bytes().to_vec()), code.clone())
    })
}

fn delegate_container(app: &ContractInstanceId) -> (DelegateContainer, DelegateKey, Parameters<'static>) {
    let params = Parameters::from(app.as_bytes().to_vec());
    let code = DelegateCode::from(DELEGATE_WASM.to_vec());
    let delegate = Delegate::from((&code, &params));
    let key = delegate.key().clone();
    (DelegateContainer::Wasm(DelegateWasmAPIVersion::V1(delegate)), key, params)
}

fn ws_url() -> String {
    let loc = web_sys::window().expect("window").location();
    let proto = if loc.protocol().unwrap_or_default() == "https:" { "wss:" } else { "ws:" };
    let host = loc.host().unwrap_or_default();
    format!("{proto}//{host}/v1/contract/command?encodingProtocol=native")
}

/// Open the WebSocket. Events arrive on the returned receiver.
pub fn connect(app: ContractInstanceId) -> Result<mpsc::UnboundedReceiver<Event>, String> {
    let (tx, rx) = mpsc::unbounded();
    TX.with(|t| *t.borrow_mut() = Some(tx.clone()));
    APP_ID.with(|a| *a.borrow_mut() = Some(app));
    let ws = web_sys::WebSocket::new(&ws_url()).map_err(|e| format!("cannot open a connection: {e:?}"))?;
    let (tx_msg, tx_err, tx_open) = (tx.clone(), tx.clone(), tx);
    let api = WebApi::start(
        ws.clone(),
        move |res: Result<HostResponse, ClientError>| {
            let _ = tx_msg.unbounded_send(match res {
                Ok(r) => Event::Response(r),
                Err(e) => Event::Failed(e.to_string()),
            });
        },
        move |e| {
            let _ = tx_err.unbounded_send(Event::Closed(e.to_string()));
        },
        move || {
            let _ = tx_open.unbounded_send(Event::Open);
        },
    );
    // stdlib's onerror reads ErrorEvent::filename() off a plain Event and throws; the close that follows reports it.
    ws.set_onerror(None);
    API.with(|a| {
        *a.try_lock().expect("API lock is free during connect") = Some(api);
    });
    Ok(rx)
}

async fn send(req: ClientRequest<'static>) -> Result<(), String> {
    let api = API.with(|a| a.clone());
    let mut guard = api.lock().await;
    match guard.as_mut() {
        Some(api) => api.send(req).await.map_err(|e| format!("cannot reach your Freenet node: {e}")),
        None => Err("not connected to your Freenet node".to_string()),
    }
}

/// Called by the event loop for every response. Returns true if it was a reply
/// to a pending delegate call or PUT (and so needs no further handling).
pub fn route_response(resp: &HostResponse) -> bool {
    match resp {
        HostResponse::DelegateResponse { values, .. } => {
            DELEGATE_WAIT.with(|w| {
                if let Some(tx) = w.borrow_mut().take() {
                    let _ = tx.send(Ok(values.clone()));
                }
            });
            true
        }
        HostResponse::ContractResponse(ContractResponse::PutResponse { key }) => {
            let id = key.id().encode();
            PUT_WAIT.with(|w| {
                if let Some(tx) = w.borrow_mut().remove(&id) {
                    let _ = tx.send(());
                }
            });
            true
        }
        HostResponse::ContractResponse(ContractResponse::UpdateResponse { key, .. }) => {
            let id = key.id().encode();
            UPDATE_WAIT.with(|w| {
                let mut w = w.borrow_mut();
                if w.as_ref().is_some_and(|(waiting, _)| *waiting == id) {
                    if let Some((_, tx)) = w.take() {
                        let _ = tx.send(Ok(()));
                    }
                }
            });
            true
        }
        _ => false,
    }
}

/// Called by the event loop on a request error. Fails a pending delegate call
/// when the error names a delegate, otherwise the pending UPDATE, if any.
pub fn route_failure(msg: &str) {
    if msg.to_lowercase().contains("delegate") {
        DELEGATE_WAIT.with(|w| {
            if let Some(tx) = w.borrow_mut().take() {
                let _ = tx.send(Err(msg.to_string()));
            }
        });
    } else {
        UPDATE_WAIT.with(|w| {
            if let Some((_, tx)) = w.borrow_mut().take() {
                let _ = tx.send(Err(msg.to_string()));
            }
        });
    }
}

/// Register the identity delegate with the node (idempotent).
pub async fn register_delegate() -> Result<(), String> {
    let app = APP_ID.with(|a| *a.borrow()).ok_or("not connected")?;
    let (container, _, _) = delegate_container(&app);
    let lock = DELEGATE_LOCK.with(|l| l.clone());
    let _guard = lock.lock().await;
    let (tx, rx) = oneshot::channel();
    DELEGATE_WAIT.with(|w| *w.borrow_mut() = Some(tx));
    send(ClientRequest::DelegateOp(DelegateRequest::RegisterDelegate {
        delegate: container,
        cipher: [0u8; 32],
        nonce: [0u8; 24],
    }))
    .await?;
    // The node answers a register with an empty DelegateResponse. Carry on if it does not.
    let _ = with_timeout(REGISTER_TIMEOUT, rx).await;
    DELEGATE_WAIT.with(|w| w.borrow_mut().take());
    Ok(())
}

/// One request to the identity delegate and its reply.
pub async fn delegate(req: Request) -> Result<Response, String> {
    let app = APP_ID.with(|a| *a.borrow()).ok_or("not connected")?;
    let (_, key, params) = delegate_container(&app);
    let lock = DELEGATE_LOCK.with(|l| l.clone());
    let _guard = lock.lock().await;
    let (tx, rx) = oneshot::channel();
    DELEGATE_WAIT.with(|w| *w.borrow_mut() = Some(tx));
    let msg = ApplicationMessage::new(req.to_bytes());
    let sent = send(ClientRequest::DelegateOp(DelegateRequest::ApplicationMessages {
        key,
        params,
        inbound: vec![InboundDelegateMsg::ApplicationMessage(msg)],
    }))
    .await;
    if let Err(e) = sent {
        DELEGATE_WAIT.with(|w| w.borrow_mut().take());
        return Err(e);
    }
    let reply = with_timeout(DELEGATE_TIMEOUT, rx).await;
    DELEGATE_WAIT.with(|w| w.borrow_mut().take());
    let values = match reply {
        None => return Err("your identity delegate did not answer in time".to_string()),
        Some(Err(_)) => return Err("your identity delegate request was cancelled".to_string()),
        Some(Ok(Err(e))) => return Err(format!("your identity delegate refused the request: {e}")),
        Some(Ok(Ok(v))) => v,
    };
    for v in values {
        if let OutboundDelegateMsg::ApplicationMessage(m) = v {
            return Response::from_bytes(&m.payload).map_err(|e| format!("unreadable delegate reply: {e}"));
        }
    }
    Err("your identity delegate sent an empty reply".to_string())
}

/// Store a brand-new group and subscribe to it. Waits for the node's answer.
pub async fn put_group(params: &GroupParams, state: Vec<u8>) -> Result<(), String> {
    let key = contract_key(params);
    let container = ContractContainer::from(ContractWasmAPIVersion::V1(WrappedContract::new(
        Arc::new(CODE.with(|c| c.clone())),
        Parameters::from(params.to_bytes().to_vec()),
    )));
    let (tx, rx) = oneshot::channel();
    PUT_WAIT.with(|w| w.borrow_mut().insert(key.id().encode(), tx));
    let sent = send(ClientRequest::ContractOp(ContractRequest::Put {
        contract: container,
        state: WrappedState::new(state),
        related_contracts: Default::default(),
        subscribe: true,
        blocking_subscribe: false,
    }))
    .await;
    if let Err(e) = sent {
        PUT_WAIT.with(|w| w.borrow_mut().remove(&key.id().encode()));
        return Err(e);
    }
    let r = with_timeout(PUT_TIMEOUT, rx).await;
    PUT_WAIT.with(|w| w.borrow_mut().remove(&key.id().encode()));
    match r {
        Some(Ok(())) => Ok(()),
        _ => Err("the network did not confirm the new group in time; check your Freenet node and try again".to_string()),
    }
}

/// Ask the node for a group's state and subscribe to later changes.
pub async fn get_group(params: &GroupParams) -> Result<(), String> {
    send(ClientRequest::ContractOp(ContractRequest::Get {
        key: *contract_key(params).id(),
        return_contract_code: true,
        subscribe: true,
        blocking_subscribe: false,
    }))
    .await
}

/// Send a delta and wait until the node confirms it accepted the update.
pub async fn update_group(params: &GroupParams, delta: Vec<u8>) -> Result<(), String> {
    let key = contract_key(params);
    let id = key.id().encode();
    let lock = UPDATE_LOCK.with(|l| l.clone());
    let _guard = lock.lock().await;
    let (tx, rx) = oneshot::channel();
    UPDATE_WAIT.with(|w| *w.borrow_mut() = Some((id, tx)));
    let sent = send(ClientRequest::ContractOp(ContractRequest::Update {
        key,
        data: UpdateData::Delta(delta.into()),
    }))
    .await;
    if let Err(e) = sent {
        UPDATE_WAIT.with(|w| w.borrow_mut().take());
        return Err(e);
    }
    let r = with_timeout(UPDATE_TIMEOUT, rx).await;
    UPDATE_WAIT.with(|w| w.borrow_mut().take());
    match r {
        Some(Ok(Ok(()))) => Ok(()),
        Some(Ok(Err(e))) => Err(format!("your Freenet node rejected the change: {e}")),
        _ => Err("your Freenet node did not confirm the change in time; it may not have been saved".to_string()),
    }
}
