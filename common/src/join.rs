//! Join codes: what a would-be member sends the group creator out of band.
//! It carries their public key and the display name they chose; the creator
//! pastes it to admit them. It contains nothing secret.

use crate::model::{Vk, MAX_MEMBER_NAME};

const PREFIX: &str = "ldjoin1-";

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct JoinCode {
    pub member: Vk,
    pub name: String,
}

impl JoinCode {
    pub fn encode(&self) -> String {
        let mut b = self.member.0.to_vec();
        b.extend_from_slice(self.name.as_bytes());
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
        if b.len() < 32 {
            return Err("join code is too short".into());
        }
        let mut vk = [0u8; 32];
        vk.copy_from_slice(&b[..32]);
        let name = String::from_utf8(b[32..].to_vec())
            .map_err(|_| "join code name is not UTF-8".to_string())?;
        if name.trim().is_empty() || name.len() > MAX_MEMBER_NAME {
            return Err(format!("name must be 1 to {MAX_MEMBER_NAME} bytes"));
        }
        Ok(JoinCode { member: Vk(vk), name })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_rejects_garbage() {
        let j = JoinCode { member: Vk([7; 32]), name: "Alice".into() };
        assert_eq!(JoinCode::decode(&j.encode()).unwrap(), j);
        assert!(JoinCode::decode("hello").is_err());
        assert!(JoinCode::decode("ldjoin1-0OIl").is_err());
    }
}
