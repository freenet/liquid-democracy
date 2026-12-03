//! Join codes: what a would-be member sends the group creator out of band.
//! It carries their public key and the display name they chose; the creator
//! pastes it to admit them. It contains nothing secret.
//!
//! Layout (base58 after the prefix): key (32) || name (UTF-8) || checksum (4),
//! where the checksum is the first 4 bytes of BLAKE3(key || name), so a
//! mistyped code is refused rather than admitting a key nobody holds.

use crate::model::{is_valid_key, valid_line, Vk, MAX_MEMBER_NAME};

const PREFIX: &str = "ldjoin1-";

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct JoinCode {
    pub member: Vk,
    pub name: String,
}

fn checksum(body: &[u8]) -> [u8; 4] {
    blake3::hash(body).as_bytes()[..4].try_into().expect("4 bytes")
}

impl JoinCode {
    pub fn encode(&self) -> String {
        let mut b = self.member.0.to_vec();
        b.extend_from_slice(self.name.as_bytes());
        let c = checksum(&b);
        b.extend_from_slice(&c);
        format!("{PREFIX}{}", bs58::encode(b).into_string())
    }

    pub fn decode(s: &str) -> Result<JoinCode, String> {
        let s = s.trim();
        let body = s
            .strip_prefix(PREFIX)
            .ok_or("not a join code (it should start with ldjoin1-)")?;
        let b = bs58::decode(body)
            .into_vec()
            .map_err(|_| "join code is damaged".to_string())?;
        if b.len() < 32 + 1 + 4 {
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
        let name = String::from_utf8(payload[32..].to_vec())
            .map_err(|_| "join code name is not UTF-8".to_string())?;
        if !valid_line(&name, MAX_MEMBER_NAME) {
            return Err(format!(
                "name must be 1 to {MAX_MEMBER_NAME} bytes, without control characters"
            ));
        }
        Ok(JoinCode { member, name })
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
        let j = JoinCode { member: real_key(), name: "Alice".into() };
        assert_eq!(JoinCode::decode(&j.encode()).unwrap(), j);
        assert!(JoinCode::decode("hello").is_err());
        assert!(JoinCode::decode("ldjoin1-0OIl").is_err());
    }

    #[test]
    fn a_single_typo_is_refused() {
        let code = JoinCode { member: real_key(), name: "Alice".into() }.encode();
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
        let bad_key = JoinCode { member: Vk(id), name: "Eve".into() }.encode();
        assert!(JoinCode::decode(&bad_key).is_err());
        for name in ["", "   ", "Ev\u{202E}e", "a\nb"] {
            let c = JoinCode { member: real_key(), name: name.into() }.encode();
            assert!(JoinCode::decode(&c).is_err(), "{name:?} should be refused");
        }
    }
}
