//! Request handling over an abstract secret store, so it runs natively in tests.

use ed25519_dalek::SigningKey;
use freenet_migrate::SecretStore;
use ld_common::{is_signable_by, sign, GroupParams, Vk};
use ld_identity_api::{ErrorKind, Request, Response};

const SK_PREFIX: &[u8] = b"ld1:sk:";
pub const INDEX_KEY: &[u8] = b"ld1:index";
/// Every secret this delegate owns starts with this; used as the export scope.
pub const NAMESPACE: &[u8] = b"ld1:";
/// At most this many groups per node. Bounds the index and the export, which a
/// page that kept creating identities could otherwise grow without limit.
pub const MAX_GROUPS: usize = 256;

fn sk_key(group: &[u8]) -> Vec<u8> {
    let mut k = SK_PREFIX.to_vec();
    k.extend_from_slice(group);
    k
}

fn check_group(group: &[u8]) -> Result<GroupParams, ErrorKind> {
    GroupParams::from_bytes(group).map_err(|_| ErrorKind::BadGroup)
}

fn load_key<S: SecretStore + ?Sized>(
    store: &S,
    group: &[u8],
) -> Result<Option<SigningKey>, ErrorKind> {
    match store.get_secret(&sk_key(group)) {
        None => Ok(None),
        Some(bytes) => {
            let seed: [u8; 32] = bytes
                .try_into()
                .map_err(|_| ErrorKind::Storage("stored key is not 32 bytes".into()))?;
            Ok(Some(SigningKey::from_bytes(&seed)))
        }
    }
}

fn load_index<S: SecretStore + ?Sized>(store: &S) -> Result<Vec<Vec<u8>>, ErrorKind> {
    match store.get_secret(INDEX_KEY) {
        None => Ok(Vec::new()),
        Some(b) => ciborium::de::from_reader(b.as_slice())
            .map_err(|e| ErrorKind::Storage(format!("index unreadable: {e}"))),
    }
}

fn save_index<S: SecretStore + ?Sized>(store: &mut S, index: &[Vec<u8>]) -> Result<(), ErrorKind> {
    let mut buf = Vec::new();
    ciborium::ser::into_writer(&index, &mut buf)
        .map_err(|e| ErrorKind::Storage(format!("index encode: {e}")))?;
    if store.set_secret(INDEX_KEY, &buf) {
        Ok(())
    } else {
        Err(ErrorKind::Storage("could not write index".into()))
    }
}

/// Handle every request except `Export` (which needs the origin and policy and
/// is answered in `lib.rs`). `rng(n)` must return `n` random bytes.
pub fn handle<S: SecretStore + ?Sized>(
    store: &mut S,
    rng: &mut dyn FnMut(usize) -> Vec<u8>,
    req: Request,
) -> Response {
    match handle_inner(store, rng, req) {
        Ok(r) => r,
        Err(e) => Response::Error(e),
    }
}

fn handle_inner<S: SecretStore + ?Sized>(
    store: &mut S,
    rng: &mut dyn FnMut(usize) -> Vec<u8>,
    req: Request,
) -> Result<Response, ErrorKind> {
    match req {
        Request::CreateIdentity { group } => {
            check_group(&group)?;
            let mut index = load_index(store)?;
            let sk = match load_key(store, &group)? {
                Some(sk) => sk,
                None => {
                    if index.len() >= MAX_GROUPS {
                        return Err(ErrorKind::Storage(format!(
                            "this node already holds {MAX_GROUPS} group identities"
                        )));
                    }
                    let seed = rng(32);
                    if seed.len() != 32 || seed.iter().all(|b| *b == 0) {
                        return Err(ErrorKind::BadRandomness);
                    }
                    if !store.set_secret(&sk_key(&group), &seed) {
                        return Err(ErrorKind::Storage("could not write key".into()));
                    }
                    SigningKey::from_bytes(&seed.try_into().expect("length checked"))
                }
            };
            // Also repairs an index that missed this group after a failed write.
            if !index.contains(&group) {
                index.push(group.clone());
                save_index(store, &index)?;
            }
            Ok(Response::Identity {
                group,
                public_key: Vk::from_signing_key(&sk),
            })
        }
        Request::GetIdentity { group } => {
            check_group(&group)?;
            let public_key = load_key(store, &group)?.map(|sk| Vk::from_signing_key(&sk));
            Ok(Response::MaybeIdentity { group, public_key })
        }
        Request::ListGroups => {
            let mut out = Vec::new();
            for group in load_index(store)? {
                if let Some(sk) = load_key(store, &group)? {
                    out.push((group, Vk::from_signing_key(&sk)));
                }
            }
            Ok(Response::Groups(out))
        }
        Request::Sign { group, payload } => {
            let params = check_group(&group)?;
            let sk = load_key(store, &group)?.ok_or(ErrorKind::NoIdentity)?;
            // Only this app's records for this group, and only records this key
            // is entitled to sign (its own, or member/meta records if it owns the group).
            if !is_signable_by(&params, &Vk::from_signing_key(&sk), &payload) {
                return Err(ErrorKind::NotSignable);
            }
            let signature = sign(&sk, &payload);
            Ok(Response::Signature {
                group,
                public_key: Vk::from_signing_key(&sk),
                signature,
            })
        }
        Request::Export { .. } => Err(ErrorKind::BadRequest(
            "export is handled by the entry point".into(),
        )),
        Request::CreateGroup => {
            let mut index = load_index(store)?;
            if index.len() >= MAX_GROUPS {
                return Err(ErrorKind::Storage(format!(
                    "this node already holds {MAX_GROUPS} group identities"
                )));
            }
            let seed = rng(32);
            let nonce = rng(16);
            if seed.len() != 32
                || seed.iter().all(|b| *b == 0)
                || nonce.len() != 16
                || nonce.iter().all(|b| *b == 0)
            {
                return Err(ErrorKind::BadRandomness);
            }
            let sk = SigningKey::from_bytes(&seed.clone().try_into().expect("length checked"));
            let params = GroupParams {
                owner: Vk::from_signing_key(&sk),
                nonce: nonce.try_into().expect("length checked"),
            };
            let group = params.to_bytes().to_vec();
            if store.has_secret(&sk_key(&group)) {
                // A fresh key and nonce cannot collide with a stored group; refuse rather than overwrite.
                return Err(ErrorKind::Storage("generated group already exists".into()));
            }
            if !store.set_secret(&sk_key(&group), &seed) {
                return Err(ErrorKind::Storage("could not write key".into()));
            }
            index.push(group.clone());
            save_index(store, &index)?;
            Ok(Response::Identity {
                group,
                public_key: params.owner,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ld_common::{verify, Choice, ProposalId, Vote};
    use std::collections::BTreeMap;

    #[derive(Default)]
    pub struct MapStore(pub BTreeMap<Vec<u8>, Vec<u8>>);
    impl SecretStore for MapStore {
        fn list_secrets(&self, prefix: &[u8]) -> Vec<Vec<u8>> {
            self.0
                .keys()
                .filter(|k| k.starts_with(prefix))
                .cloned()
                .collect()
        }
        fn get_secret(&self, key: &[u8]) -> Option<Vec<u8>> {
            self.0.get(key).cloned()
        }
        fn has_secret(&self, key: &[u8]) -> bool {
            self.0.contains_key(key)
        }
        fn set_secret(&mut self, key: &[u8], value: &[u8]) -> bool {
            self.0.insert(key.to_vec(), value.to_vec());
            true
        }
    }

    /// Deterministic counter source: each call yields different bytes.
    fn counter_rng() -> impl FnMut(usize) -> Vec<u8> {
        let mut n = 0u8;
        move |len| {
            n += 1;
            vec![n; len]
        }
    }

    fn params(seed: u8) -> GroupParams {
        GroupParams {
            owner: Vk([seed; 32]),
            nonce: [seed; 16],
        }
    }

    fn create(store: &mut MapStore, rng: &mut dyn FnMut(usize) -> Vec<u8>, g: &GroupParams) -> Vk {
        match handle(
            store,
            rng,
            Request::CreateIdentity {
                group: g.to_bytes().to_vec(),
            },
        ) {
            Response::Identity { public_key, .. } => public_key,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn create_group_owns_the_group_and_can_sign_for_it() {
        let mut store = MapStore::default();
        let mut rng = counter_rng();
        let Response::Identity { group, public_key } =
            handle(&mut store, &mut rng, Request::CreateGroup)
        else {
            panic!("expected identity");
        };
        let params = GroupParams::from_bytes(&group).unwrap();
        assert_eq!(params.owner, public_key, "the new key owns the group");
        // Listed, and usable to sign the owner's own records for that group.
        let Response::Groups(groups) = handle(&mut store, &mut rng, Request::ListGroups) else {
            panic!()
        };
        assert_eq!(groups, vec![(group.clone(), public_key)]);
        let payload = ld_common::SignedMeta::signing_bytes(&params, "Garden");
        let Response::Signature { signature, .. } = handle(
            &mut store,
            &mut rng,
            Request::Sign {
                group: group.clone(),
                payload: payload.clone(),
            },
        ) else {
            panic!("expected signature");
        };
        assert!(ld_common::verify(&public_key, &payload, &signature));
        // A second call makes a different group, never reusing the first.
        let Response::Identity { group: g2, .. } =
            handle(&mut store, &mut rng, Request::CreateGroup)
        else {
            panic!()
        };
        assert_ne!(g2, group);
        // Zero randomness is refused.
        let mut zero = |n: usize| vec![0u8; n];
        assert_eq!(
            handle(&mut store, &mut zero, Request::CreateGroup),
            Response::Error(ErrorKind::BadRandomness)
        );
    }

    #[test]
    fn create_is_idempotent_and_never_overwrites() {
        let mut s = MapStore::default();
        let mut rng = counter_rng();
        let g = params(1);
        let a = create(&mut s, &mut rng, &g);
        let b = create(&mut s, &mut rng, &g);
        assert_eq!(a, b);
        assert_eq!(
            s.0.get(&sk_key(&g.to_bytes())).unwrap(),
            &vec![1u8; 32],
            "second call must not consume or replace the key"
        );
        let other = create(&mut s, &mut rng, &params(2));
        assert_ne!(a, other);
    }

    #[test]
    fn create_refuses_bad_group_and_bad_randomness() {
        let mut s = MapStore::default();
        let r = handle(
            &mut s,
            &mut counter_rng(),
            Request::CreateIdentity { group: vec![0; 47] },
        );
        assert_eq!(r, Response::Error(ErrorKind::BadGroup));
        let r = handle(
            &mut s,
            &mut |n| vec![0; n],
            Request::CreateIdentity {
                group: params(1).to_bytes().to_vec(),
            },
        );
        assert_eq!(r, Response::Error(ErrorKind::BadRandomness));
        assert!(s.0.is_empty(), "nothing may be stored after a refusal");
    }

    #[test]
    fn get_identity() {
        let mut s = MapStore::default();
        let mut rng = counter_rng();
        let g = params(1);
        let g_bytes = g.to_bytes().to_vec();
        assert_eq!(
            handle(
                &mut s,
                &mut rng,
                Request::GetIdentity {
                    group: g_bytes.clone()
                }
            ),
            Response::MaybeIdentity {
                group: g_bytes.clone(),
                public_key: None
            }
        );
        let pk = create(&mut s, &mut rng, &g);
        assert_eq!(
            handle(
                &mut s,
                &mut rng,
                Request::GetIdentity {
                    group: g_bytes.clone()
                }
            ),
            Response::MaybeIdentity {
                group: g_bytes,
                public_key: Some(pk)
            }
        );
    }

    #[test]
    fn list_groups_lists_created_identities() {
        let mut s = MapStore::default();
        let mut rng = counter_rng();
        assert_eq!(
            handle(&mut s, &mut rng, Request::ListGroups),
            Response::Groups(vec![])
        );
        let (g1, g2) = (params(1), params(2));
        let p1 = create(&mut s, &mut rng, &g1);
        let p2 = create(&mut s, &mut rng, &g2);
        create(&mut s, &mut rng, &g1);
        match handle(&mut s, &mut rng, Request::ListGroups) {
            Response::Groups(mut v) => {
                v.sort();
                assert_eq!(
                    v,
                    vec![(g1.to_bytes().to_vec(), p1), (g2.to_bytes().to_vec(), p2)]
                );
            }
            other => panic!("{other:?}"),
        }
    }

    fn vote_bytes(g: &GroupParams, voter: &Vk) -> Vec<u8> {
        Vote::signing_bytes(g, voter, &ProposalId([7; 32]), 5, Some(Choice::Yes))
    }

    #[test]
    fn sign_verifies_for_a_real_vote() {
        let mut s = MapStore::default();
        let mut rng = counter_rng();
        let g = params(1);
        let pk = create(&mut s, &mut rng, &g);
        let payload = vote_bytes(&g, &pk);
        let r = handle(
            &mut s,
            &mut rng,
            Request::Sign {
                group: g.to_bytes().to_vec(),
                payload: payload.clone(),
            },
        );
        match r {
            Response::Signature {
                public_key,
                signature,
                ..
            } => {
                assert_eq!(public_key, pk);
                assert!(verify(&pk, &payload, &signature));
                let mut tampered = payload.clone();
                *tampered.last_mut().unwrap() ^= 1;
                assert!(!verify(&pk, &tampered, &signature));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn sign_refuses_other_group_unknown_tag_and_missing_identity() {
        let mut s = MapStore::default();
        let mut rng = counter_rng();
        let (g1, g2) = (params(1), params(2));
        let pk = create(&mut s, &mut rng, &g1);
        create(&mut s, &mut rng, &g2);
        let sign_req = |g: &GroupParams, payload: Vec<u8>| Request::Sign {
            group: g.to_bytes().to_vec(),
            payload,
        };

        // Payload built for g2, asked of g1's key.
        let r = handle(&mut s, &mut rng, sign_req(&g1, vote_bytes(&g2, &pk)));
        assert_eq!(r, Response::Error(ErrorKind::NotSignable));

        // No known domain tag.
        let mut raw = b"evil\0".to_vec();
        raw.extend_from_slice(&g1.to_bytes());
        assert_eq!(
            handle(&mut s, &mut rng, sign_req(&g1, raw)),
            Response::Error(ErrorKind::NotSignable)
        );
        assert_eq!(
            handle(&mut s, &mut rng, sign_req(&g1, vec![])),
            Response::Error(ErrorKind::NotSignable)
        );

        // Signable payload but no identity for that group.
        let g3 = params(3);
        let r = handle(&mut s, &mut rng, sign_req(&g3, vote_bytes(&g3, &pk)));
        assert_eq!(r, Response::Error(ErrorKind::NoIdentity));
    }

    #[test]
    fn sign_refuses_records_that_name_someone_else_or_need_the_owner() {
        let mut s = MapStore::default();
        let mut rng = counter_rng();
        let g = params(1); // owner is not this device's key
        let pk = create(&mut s, &mut rng, &g);
        let sign_req = |payload: Vec<u8>| Request::Sign {
            group: g.to_bytes().to_vec(),
            payload,
        };
        // A vote claiming to be cast by someone else.
        let other = Vk([5; 32]);
        assert_eq!(
            handle(&mut s, &mut rng, sign_req(vote_bytes(&g, &other))),
            Response::Error(ErrorKind::NotSignable)
        );
        // A delegation and a proposal naming someone else.
        let d = ld_common::Delegation::signing_bytes(&g, &other, 1, Some(&pk));
        assert_eq!(
            handle(&mut s, &mut rng, sign_req(d)),
            Response::Error(ErrorKind::NotSignable)
        );
        let p = ld_common::Proposal::signing_bytes(&g, &other, 1, "t", "b");
        assert_eq!(
            handle(&mut s, &mut rng, sign_req(p)),
            Response::Error(ErrorKind::NotSignable)
        );
        // Member admission and group metadata: owner only.
        let m = ld_common::MemberCert::signing_bytes(&g, &pk, "Me");
        assert_eq!(
            handle(&mut s, &mut rng, sign_req(m)),
            Response::Error(ErrorKind::NotSignable)
        );
        let meta = ld_common::SignedMeta::signing_bytes(&g, "Group");
        assert_eq!(
            handle(&mut s, &mut rng, sign_req(meta)),
            Response::Error(ErrorKind::NotSignable)
        );
        // Its own records are fine.
        assert!(matches!(
            handle(&mut s, &mut rng, sign_req(vote_bytes(&g, &pk))),
            Response::Signature { .. }
        ));
        let own = ld_common::Delegation::signing_bytes(&g, &pk, 1, None);
        assert!(matches!(
            handle(&mut s, &mut rng, sign_req(own)),
            Response::Signature { .. }
        ));
        // Oversized payload.
        let mut big = vote_bytes(&g, &pk);
        big.resize(ld_common::MAX_SIGNABLE_PAYLOAD + 1, 0);
        assert_eq!(
            handle(&mut s, &mut rng, sign_req(big)),
            Response::Error(ErrorKind::NotSignable)
        );
    }

    #[test]
    fn corrupt_stored_key_is_an_error_not_a_new_key() {
        let mut s = MapStore::default();
        let g = params(1);
        s.0.insert(sk_key(&g.to_bytes()), vec![1; 5]);
        let r = handle(
            &mut s,
            &mut counter_rng(),
            Request::CreateIdentity {
                group: g.to_bytes().to_vec(),
            },
        );
        assert!(matches!(r, Response::Error(ErrorKind::Storage(_))));
        assert_eq!(
            s.0.get(&sk_key(&g.to_bytes())).unwrap().len(),
            5,
            "must not overwrite"
        );
    }
}
