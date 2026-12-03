//! Join codes: what a would-be member sends the group creator out of band.
//! It carries their public key and the display name they chose; the creator
//! pastes it to admit them. It contains nothing secret.
//!
//! Two layouts (base58 after the prefix), each ending in a checksum: the first
//! 4 bytes of BLAKE3 of everything before it, so a mistyped code is refused
//! rather than admitting a key nobody holds.
//!
//! - `ldjoin1-`: key (32) || name. For a key used in any group (the CLI).
//! - `ldjoin2-`: key (32) || group tag (8) || name. For a key made for one group
//!   (the web app's keys are per group), so a code pasted into the wrong group
//!   is refused instead of admitting a member nobody can sign for there.

use crate::model::{is_valid_key, valid_line, GroupParams, Vk, MAX_MEMBER_NAME};

const PREFIX_ANY: &str = "ldjoin1-";
const PREFIX_GROUP: &str = "ldjoin2-";

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct JoinCode {
    pub member: Vk,
    pub name: String,
    /// `Some` if the key was made for one group: `group_tag` of that group.
    pub group: Option<[u8; 8]>,
}

fn checksum(body: &[u8]) -> [u8; 4] {
    blake3::hash(body).as_bytes()[..4]
        .try_into()
        .expect("4 bytes")
}

/// A short tag naming one group, for join codes.
pub fn group_tag(params: &GroupParams) -> [u8; 8] {
    blake3::hash(&params.to_bytes()).as_bytes()[..8]
        .try_into()
        .expect("8 bytes")
}

impl JoinCode {
    /// A code for a key that may join any group.
    pub fn any_group(member: Vk, name: &str) -> JoinCode {
        JoinCode {
            member,
            name: name.to_string(),
            group: None,
        }
    }

    /// A code for a key made for this one group.
    pub fn for_group(params: &GroupParams, member: Vk, name: &str) -> JoinCode {
        JoinCode {
            member,
            name: name.to_string(),
            group: Some(group_tag(params)),
        }
    }

    /// False if the code names a different group.
    pub fn fits(&self, params: &GroupParams) -> bool {
        self.group.is_none_or(|t| t == group_tag(params))
    }

    pub fn encode(&self) -> String {
        let mut b = self.member.0.to_vec();
        if let Some(t) = &self.group {
            b.extend_from_slice(t);
        }
        b.extend_from_slice(self.name.as_bytes());
        let c = checksum(&b);
        b.extend_from_slice(&c);
        let prefix = if self.group.is_some() {
            PREFIX_GROUP
        } else {
            PREFIX_ANY
        };
        format!("{prefix}{}", bs58::encode(b).into_string())
    }

    pub fn decode(s: &str) -> Result<JoinCode, String> {
        let s = s.trim();
        let (body, tagged) = if let Some(b) = s.strip_prefix(PREFIX_GROUP) {
            (b, true)
        } else if let Some(b) = s.strip_prefix(PREFIX_ANY) {
            (b, false)
        } else {
            return Err("not a join code (it should start with ldjoin1- or ldjoin2-)".into());
        };
        let b = bs58::decode(body)
            .into_vec()
            .map_err(|_| "join code is damaged".to_string())?;
        let head = if tagged { 40 } else { 32 };
        if b.len() < head + 1 + 4 {
            return Err("join code is too short".into());
        }
        let (payload, sum) = b.split_at(b.len() - 4);
        if checksum(payload) != sum {
            return Err("join code is damaged (checksum mismatch); ask for it again".into());
        }
        let mut vk = [0u8; 32];
        vk.copy_from_slice(&payload[..32]);
        let member = Vk(vk);
        if !is_valid_key(&member) {
            return Err("join code holds an invalid key".into());
        }
        let group = tagged.then(|| payload[32..40].try_into().expect("8 bytes"));
        let name = String::from_utf8(payload[head..].to_vec())
            .map_err(|_| "join code name is not UTF-8".to_string())?;
        if !valid_line(&name, MAX_MEMBER_NAME) {
            return Err(format!(
                "name must be 1 to {MAX_MEMBER_NAME} bytes, without control characters"
            ));
        }
        Ok(JoinCode {
            member,
            name,
            group,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;

    fn real_key() -> Vk {
        Vk::from_signing_key(&SigningKey::from_bytes(&[9; 32]))
    }

    #[test]
    fn round_trip_and_rejects_garbage() {
        let j = JoinCode::any_group(real_key(), "Alice");
        assert_eq!(JoinCode::decode(&j.encode()).unwrap(), j);
        assert!(JoinCode::decode("hello").is_err());
        assert!(JoinCode::decode("ldjoin1-0OIl").is_err());
    }

    #[test]
    fn a_single_typo_is_refused() {
        let code = JoinCode::any_group(real_key(), "Alice").encode();
        let mut chars: Vec<char> = code.chars().collect();
        let i = 20;
        chars[i] = if chars[i] == 'a' { 'b' } else { 'a' };
        let typo: String = chars.into_iter().collect();
        assert!(JoinCode::decode(&typo).is_err());
    }

    #[test]
    fn invalid_keys_and_names_are_refused() {
        // The identity point is a small-order key.
        let mut id = [0u8; 32];
        id[0] = 1;
        let bad_key = JoinCode::any_group(Vk(id), "Eve").encode();
        assert!(JoinCode::decode(&bad_key).is_err());
        for name in ["", "   ", "Ev\u{202E}e", "a\nb"] {
            let c = JoinCode::any_group(real_key(), name).encode();
            assert!(JoinCode::decode(&c).is_err(), "{name:?} should be refused");
        }
    }

    #[test]
    fn a_group_code_fits_only_its_group() {
        let a = GroupParams {
            owner: real_key(),
            nonce: [1; 16],
        };
        let b = GroupParams {
            owner: real_key(),
            nonce: [2; 16],
        };
        let code = JoinCode::for_group(&a, real_key(), "Alice");
        let decoded = JoinCode::decode(&code.encode()).unwrap();
        assert_eq!(decoded, code);
        assert!(decoded.fits(&a));
        assert!(!decoded.fits(&b));
        assert!(JoinCode::any_group(real_key(), "Alice").fits(&b));
    }
}
