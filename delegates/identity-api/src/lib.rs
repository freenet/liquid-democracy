//! Wire types for the identity delegate. Both the delegate and its callers
//! (UI, CLI) depend on this crate, so the two sides cannot drift.
//!
//! Messages are CBOR. `group` is always the 48 raw bytes of a `GroupParams`
//! (a `Vec<u8>` on the wire because serde cannot derive arrays that long; the
//! delegate rejects any other length).

use ld_common::{Sig, Vk};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Request {
    /// Create this device's key for `group` if none exists; otherwise return
    /// the existing public key. Never overwrites.
    CreateIdentity {
        group: Vec<u8>,
    },
    GetIdentity {
        group: Vec<u8>,
    },
    ListGroups,
    /// Sign `payload` with the key for `group`. Refused unless the payload
    /// starts with one of the app's domain tags followed by that group's
    /// parameter bytes.
    Sign {
        group: Vec<u8>,
        payload: Vec<u8>,
    },
    /// Carry-forward export for a successor delegate (freenet-migrate). The
    /// reply is freenet-migrate's `ExportedSecrets` CBOR, not a `Response`.
    Export {
        source_generation: u32,
    },
    /// Start a new group owned by this device: generate a fresh key and a
    /// random 16-byte nonce, store the key under the resulting parameters
    /// (`owner = key`, `nonce`), and return them as an `Identity`. A group's
    /// parameters contain its owner's key, so the key must exist first.
    CreateGroup,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Response {
    Identity {
        group: Vec<u8>,
        public_key: Vk,
    },
    MaybeIdentity {
        group: Vec<u8>,
        public_key: Option<Vk>,
    },
    Groups(Vec<(Vec<u8>, Vk)>),
    Signature {
        group: Vec<u8>,
        public_key: Vk,
        signature: Sig,
    },
    Error(ErrorKind),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ErrorKind {
    /// `group` is not 48 bytes.
    BadGroup,
    /// No identity exists for that group.
    NoIdentity,
    /// The payload is not something this app signs for that group.
    NotSignable,
    /// The random source returned an unusable key.
    BadRandomness,
    /// Stored data is missing or malformed, or a write failed.
    Storage(String),
    /// The request could not be decoded or is not allowed here.
    BadRequest(String),
}

impl std::fmt::Display for ErrorKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ErrorKind::BadGroup => write!(f, "group parameters must be 48 bytes"),
            ErrorKind::NoIdentity => write!(f, "no identity for that group"),
            ErrorKind::NotSignable => write!(f, "payload is not signable for that group"),
            ErrorKind::BadRandomness => write!(f, "random source returned an unusable key"),
            ErrorKind::Storage(s) => write!(f, "storage error: {s}"),
            ErrorKind::BadRequest(s) => write!(f, "bad request: {s}"),
        }
    }
}

fn to_cbor<T: Serialize>(v: &T) -> Vec<u8> {
    let mut buf = Vec::new();
    ciborium::ser::into_writer(v, &mut buf).expect("CBOR encoding to a Vec cannot fail");
    buf
}

impl Request {
    pub fn to_bytes(&self) -> Vec<u8> {
        to_cbor(self)
    }
    pub fn from_bytes(b: &[u8]) -> Result<Self, String> {
        ciborium::de::from_reader(b).map_err(|e| e.to_string())
    }
}

impl Response {
    pub fn to_bytes(&self) -> Vec<u8> {
        to_cbor(self)
    }
    pub fn from_bytes(b: &[u8]) -> Result<Self, String> {
        ciborium::de::from_reader(b).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let r = Request::Sign {
            group: vec![1; 48],
            payload: vec![2, 3],
        };
        assert_eq!(Request::from_bytes(&r.to_bytes()).unwrap(), r);
        let r = Response::Groups(vec![(vec![1; 48], Vk([9; 32]))]);
        assert_eq!(Response::from_bytes(&r.to_bytes()).unwrap(), r);
    }
}
