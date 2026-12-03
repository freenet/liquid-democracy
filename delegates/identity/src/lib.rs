#![allow(unexpected_cfgs)]
//! Identity delegate: one Ed25519 key per group, never exported to the UI.
//!
//! The delegate's parameters are the 32-byte contract instance id of the
//! webapp allowed to use it. One gate (`authorize`) runs before any dispatch.

pub mod handler;

use freenet_migrate::{
    handle_export_request, ExportRequest, ExportScope, MigrateError, OriginPolicy, SecretStore,
};
use freenet_stdlib::prelude::{
    delegate, ApplicationMessage, ContractInstanceId, DelegateCtx, DelegateError,
    DelegateInterface, InboundDelegateMsg, MessageOrigin, OutboundDelegateMsg, Parameters,
};
use ld_identity_api::{ErrorKind, Request, Response};

/// The single origin gate. Accepts only `MessageOrigin::WebApp(id)` where `id`
/// equals the delegate parameters; fails closed on `None`, any other WebApp,
/// any Delegate origin, and malformed parameters.
pub fn authorize(params: &[u8], origin: Option<&MessageOrigin>) -> Result<(), MigrateError> {
    let id: [u8; 32] = params
        .try_into()
        .map_err(|_| MigrateError::UnauthorizedOrigin)?;
    OriginPolicy::SameWebApp(ContractInstanceId::new(id)).authorize(origin)
}

/// Decode and run one application message. Pure over the store and rng.
pub fn handle_message<S: SecretStore + ?Sized>(
    store: &mut S,
    rng: &mut dyn FnMut(usize) -> Vec<u8>,
    params: &[u8],
    origin: Option<&MessageOrigin>,
    payload: &[u8],
) -> Result<Vec<OutboundDelegateMsg>, DelegateError> {
    authorize(params, origin).map_err(|e| DelegateError::Other(format!("refused: {e}")))?;
    let req = Request::from_bytes(payload)
        .map_err(|e| DelegateError::Other(ErrorKind::BadRequest(e).to_string()))?;
    if let Request::Export { source_generation } = req {
        let id: [u8; 32] = params.try_into().expect("checked by authorize");
        return handle_export_request(
            &*store,
            origin,
            &OriginPolicy::SameWebApp(ContractInstanceId::new(id)),
            &ExportScope::Prefix(handler::NAMESPACE.to_vec()),
            &ExportRequest { source_generation },
        )
        .map_err(|e| DelegateError::Other(format!("export refused: {e}")));
    }
    match handler::handle(store, rng, req) {
        // A refusal must never look like success, so it is an error, not an Ok reply.
        Response::Error(kind) => Err(DelegateError::Other(kind.to_string())),
        ok => Ok(vec![OutboundDelegateMsg::ApplicationMessage(
            ApplicationMessage::new(ok.to_bytes()).processed(true),
        )]),
    }
}

/// Adapter so the handler logic stays generic over `SecretStore`. (freenet-migrate
/// only implements the trait for `DelegateCtx` on wasm targets.)
struct CtxStore<'a>(&'a mut DelegateCtx);

impl SecretStore for CtxStore<'_> {
    fn list_secrets(&self, prefix: &[u8]) -> Vec<Vec<u8>> {
        self.0.list_secrets(prefix)
    }
    fn get_secret(&self, key: &[u8]) -> Option<Vec<u8>> {
        self.0.get_secret(key)
    }
    fn has_secret(&self, key: &[u8]) -> bool {
        self.0.has_secret(key)
    }
    fn set_secret(&mut self, key: &[u8], value: &[u8]) -> bool {
        self.0.set_secret(key, value)
    }
}

pub struct IdentityDelegate;

#[delegate]
impl DelegateInterface for IdentityDelegate {
    fn process(
        ctx: &mut DelegateCtx,
        parameters: Parameters<'static>,
        origin: Option<MessageOrigin>,
        message: InboundDelegateMsg,
    ) -> Result<Vec<OutboundDelegateMsg>, DelegateError> {
        match message {
            InboundDelegateMsg::ApplicationMessage(msg) => {
                if msg.processed {
                    return Err(DelegateError::Other("already processed message".into()));
                }
                let mut rng = |n: usize| freenet_stdlib::rand::rand_bytes(n as u32);
                handle_message(
                    &mut CtxStore(ctx),
                    &mut rng,
                    parameters.as_ref(),
                    origin.as_ref(),
                    &msg.payload,
                )
            }
            // This delegate needs no background input. Refuse rather than ignore
            // so nothing is silently treated as handled.
            _ => Err(DelegateError::Other("unsupported message type".into())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freenet_stdlib::prelude::{CodeHash, DelegateKey};
    use ld_common::{GroupParams, Vk};
    use std::collections::BTreeMap;

    #[derive(Default)]
    struct MapStore(BTreeMap<Vec<u8>, Vec<u8>>);
    impl SecretStore for MapStore {
        fn list_secrets(&self, p: &[u8]) -> Vec<Vec<u8>> {
            self.0
                .keys()
                .filter(|k| k.starts_with(p))
                .cloned()
                .collect()
        }
        fn get_secret(&self, k: &[u8]) -> Option<Vec<u8>> {
            self.0.get(k).cloned()
        }
        fn has_secret(&self, k: &[u8]) -> bool {
            self.0.contains_key(k)
        }
        fn set_secret(&mut self, k: &[u8], v: &[u8]) -> bool {
            self.0.insert(k.to_vec(), v.to_vec());
            true
        }
    }

    const APP: [u8; 32] = [4; 32];

    fn app() -> MessageOrigin {
        MessageOrigin::WebApp(ContractInstanceId::new(APP))
    }

    #[test]
    fn gate_accepts_only_the_named_webapp() {
        assert!(authorize(&APP, Some(&app())).is_ok());
        assert!(authorize(&APP, None).is_err());
        let other = MessageOrigin::WebApp(ContractInstanceId::new([5; 32]));
        assert!(authorize(&APP, Some(&other)).is_err());
        let del = MessageOrigin::Delegate(DelegateKey::new([4; 32], CodeHash::new([4; 32])));
        assert!(authorize(&APP, Some(&del)).is_err());
        // Malformed parameters fail closed even with a "matching" origin.
        assert!(authorize(&APP[..31], Some(&app())).is_err());
        assert!(authorize(&[], Some(&app())).is_err());
    }

    #[test]
    fn dispatch_is_gated_and_replies_are_processed() {
        let mut s = MapStore::default();
        let mut rng = |n: usize| vec![9u8; n];
        let g = GroupParams {
            owner: Vk([1; 32]),
            nonce: [1; 16],
        }
        .to_bytes()
        .to_vec();
        let payload = Request::CreateIdentity { group: g.clone() }.to_bytes();

        assert!(handle_message(&mut s, &mut rng, &APP, None, &payload).is_err());
        let other = MessageOrigin::WebApp(ContractInstanceId::new([5; 32]));
        assert!(handle_message(&mut s, &mut rng, &APP, Some(&other), &payload).is_err());
        assert!(s.0.is_empty(), "a refused request must not touch the store");

        let out = handle_message(&mut s, &mut rng, &APP, Some(&app()), &payload).unwrap();
        let OutboundDelegateMsg::ApplicationMessage(m) = &out[0] else {
            panic!()
        };
        assert!(m.processed);
        assert!(matches!(
            Response::from_bytes(&m.payload).unwrap(),
            Response::Identity { .. }
        ));

        // Refusals surface as errors.
        let bad = Request::Sign {
            group: g,
            payload: b"nope".to_vec(),
        }
        .to_bytes();
        assert!(handle_message(&mut s, &mut rng, &APP, Some(&app()), &bad).is_err());
        assert!(handle_message(&mut s, &mut rng, &APP, Some(&app()), b"\xff\xff").is_err());
    }

    #[test]
    fn export_carries_keys_and_is_gated() {
        let mut s = MapStore::default();
        let mut rng = |n: usize| vec![9u8; n];
        let g = GroupParams {
            owner: Vk([1; 32]),
            nonce: [1; 16],
        }
        .to_bytes()
        .to_vec();
        handle_message(
            &mut s,
            &mut rng,
            &APP,
            Some(&app()),
            &Request::CreateIdentity { group: g }.to_bytes(),
        )
        .unwrap();
        s.0.insert(b"unrelated".to_vec(), vec![1]);

        let export = Request::Export {
            source_generation: 1,
        }
        .to_bytes();
        assert!(handle_message(&mut s, &mut rng, &APP, None, &export).is_err());
        let out = handle_message(&mut s, &mut rng, &APP, Some(&app()), &export).unwrap();
        let OutboundDelegateMsg::ApplicationMessage(m) = &out[0] else {
            panic!()
        };
        let ex = freenet_migrate::ExportedSecrets::from_bytes(&m.payload).unwrap();
        assert_eq!(ex.source_generation, 1);
        let keys: Vec<_> = ex.secrets.iter().map(|(k, _)| k.clone()).collect();
        assert!(keys.iter().any(|k| k.starts_with(b"ld1:sk:")));
        assert!(keys.iter().any(|k| k == b"ld1:index"));
        assert!(!keys.iter().any(|k| k == b"unrelated"));
    }
}
