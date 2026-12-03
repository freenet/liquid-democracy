//! One WebSocket connection to a Freenet node, and the four contract
//! operations ldctl needs. Responses from one node are multiplexed onto one
//! connection, so every wait skips responses that belong to something else
//! (for instance an UpdateNotification from a subscription).

use anyhow::{anyhow, bail, Context, Result};
use freenet_stdlib::client_api::{
    ClientRequest, ContractRequest, ContractResponse, HostResponse, WebApi,
};
use freenet_stdlib::prelude::{
    ContractCode, ContractContainer, ContractInstanceId, ContractKey, ContractWasmAPIVersion,
    Parameters, UpdateData, WrappedContract, WrappedState,
};
use ld_common::GroupParams;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const DEFAULT_NODE: &str = "ws://127.0.0.1:7701/v1/contract/command?encodingProtocol=native";

/// The group contract, built by scripts/build-wasm.sh.
pub const GROUP_WASM: &[u8] = include_bytes!("../../published/ld_group_contract.wasm");

const PUT_TIMEOUT: Duration = Duration::from_secs(60);
const UPDATE_TIMEOUT: Duration = Duration::from_secs(60);
/// Total time a GET keeps retrying while the network locates the contract.
const GET_DEADLINE: Duration = Duration::from_secs(60);
const GET_ATTEMPT: Duration = Duration::from_secs(20);
const SUBSCRIBE_TIMEOUT: Duration = Duration::from_secs(30);

pub fn contract_key(params: &GroupParams) -> ContractKey {
    ContractKey::from_params_and_code(
        Parameters::from(params.to_bytes().to_vec()),
        ContractCode::from(GROUP_WASM),
    )
}

pub struct Node {
    api: WebApi,
    key: ContractKey,
    params: GroupParams,
}

impl Node {
    pub async fn connect(url: &str, params: &GroupParams) -> Result<Node> {
        let (ws, _) = tokio_tungstenite::connect_async(url)
            .await
            .with_context(|| {
                format!("cannot connect to the Freenet node at {url} (is it running?)")
            })?;
        Ok(Node {
            api: WebApi::start(ws),
            key: contract_key(params),
            params: *params,
        })
    }

    pub fn id(&self) -> ContractInstanceId {
        *self.key.id()
    }

    async fn send(&mut self, req: ContractRequest<'static>) -> Result<()> {
        self.api
            .send(ClientRequest::ContractOp(req))
            .await
            .map_err(|e| anyhow!("cannot send the request to the node: {e}"))
    }

    /// Receive until `pick` accepts a response, skipping the rest.
    async fn wait<T>(
        &mut self,
        what: &str,
        timeout: Duration,
        mut pick: impl FnMut(&HostResponse) -> Option<Result<T>>,
    ) -> Result<T> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                bail!(
                    "timed out after {}s waiting for the node's {what}",
                    timeout.as_secs()
                );
            }
            match tokio::time::timeout(left, self.api.recv()).await {
                Err(_) => bail!(
                    "timed out after {}s waiting for the node's {what}",
                    timeout.as_secs()
                ),
                Ok(Err(e)) => bail!("the node reported an error while waiting for {what}: {e}"),
                Ok(Ok(resp)) => {
                    if let Some(r) = pick(&resp) {
                        return r;
                    }
                }
            }
        }
    }

    /// Store a brand-new group and subscribe to it.
    pub async fn put(&mut self, state_bytes: Vec<u8>) -> Result<()> {
        let container = ContractContainer::from(ContractWasmAPIVersion::V1(WrappedContract::new(
            Arc::new(ContractCode::from(GROUP_WASM)),
            Parameters::from(self.params.to_bytes().to_vec()),
        )));
        self.send(ContractRequest::Put {
            contract: container,
            state: WrappedState::new(state_bytes),
            related_contracts: Default::default(),
            subscribe: true,
            blocking_subscribe: false,
        })
        .await?;
        let want = self.key;
        self.wait("PUT response", PUT_TIMEOUT, move |r| match r {
            HostResponse::ContractResponse(ContractResponse::PutResponse { key })
                if key.id() == want.id() =>
            {
                Some(Ok(()))
            }
            _ => None,
        })
        .await
    }

    /// The group's current state bytes as held by this node. Retries while the
    /// network is still locating the contract (a group created seconds ago on
    /// another node may not have propagated yet). Also subscribes, so this node
    /// keeps receiving later updates.
    pub async fn get(&mut self) -> Result<Vec<u8>> {
        let deadline = Instant::now() + GET_DEADLINE;
        loop {
            self.send(ContractRequest::Get {
                key: self.id(),
                return_contract_code: true,
                subscribe: true,
                blocking_subscribe: false,
            })
            .await?;
            let id = self.id();
            let left = deadline.saturating_duration_since(Instant::now());
            let attempt = GET_ATTEMPT.min(left);
            let r = self
                .wait("GET response", attempt, move |r| match r {
                    HostResponse::ContractResponse(ContractResponse::GetResponse {
                        key,
                        state,
                        ..
                    }) if *key.id() == id => Some(Ok(state.to_vec())),
                    HostResponse::ContractResponse(ContractResponse::NotFound { instance_id })
                        if *instance_id == id =>
                    {
                        Some(Err(anyhow!("the network could not find this group (yet)")))
                    }
                    _ => None,
                })
                .await;
            let err = match r {
                Ok(bytes) => return Ok(bytes),
                Err(e) => e,
            };
            if Instant::now() + Duration::from_secs(1) >= deadline {
                bail!(
                    "could not fetch the group within {}s: {err:#}",
                    GET_DEADLINE.as_secs()
                );
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    /// Send a delta and wait for the node to accept it.
    pub async fn update(&mut self, delta: Vec<u8>) -> Result<()> {
        self.send(ContractRequest::Update {
            key: self.key,
            data: UpdateData::Delta(delta.into()),
        })
        .await?;
        let id = self.id();
        self.wait("UPDATE response", UPDATE_TIMEOUT, move |r| match r {
            HostResponse::ContractResponse(ContractResponse::UpdateResponse { key, .. })
                if *key.id() == id =>
            {
                Some(Ok(()))
            }
            _ => None,
        })
        .await
    }

    pub async fn subscribe(&mut self) -> Result<()> {
        self.send(ContractRequest::Subscribe {
            key: self.id(),
            summary: None,
        })
        .await?;
        let id = self.id();
        self.wait("SUBSCRIBE response", SUBSCRIBE_TIMEOUT, move |r| match r {
            HostResponse::ContractResponse(ContractResponse::SubscribeResponse {
                key,
                subscribed,
            }) if *key.id() == id => Some(if *subscribed {
                Ok(())
            } else {
                Err(anyhow!("the node refused the subscription"))
            }),
            _ => None,
        })
        .await
    }

    /// Block until the next update notification for this group arrives.
    pub async fn next_notification(&mut self) -> Result<()> {
        let id = self.id();
        loop {
            match self.api.recv().await {
                Ok(HostResponse::ContractResponse(ContractResponse::UpdateNotification {
                    key,
                    ..
                })) if *key.id() == id => return Ok(()),
                Ok(_) => continue,
                Err(e) => bail!("the connection to the node failed: {e}"),
            }
        }
    }
}
