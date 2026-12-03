//! Key files: a secret Ed25519 key plus the display name its owner chose.
//! JSON, mode 0600. One file per person; the same key is used in every group.

use anyhow::{anyhow, Context, Result};
use ed25519_dalek::SigningKey;
use ld_common::{JoinCode, Vk, MAX_MEMBER_NAME};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Serialize, Deserialize)]
struct KeyFileJson {
    name: String,
    /// base58 of the 32-byte Ed25519 secret key.
    secret: String,
}

pub struct KeyFile {
    pub name: String,
    pub key: SigningKey,
}

impl KeyFile {
    pub fn generate(name: &str) -> Result<KeyFile> {
        let name = name.trim();
        if name.is_empty() || name.len() > MAX_MEMBER_NAME {
            return Err(anyhow!(
                "the display name must be 1 to {MAX_MEMBER_NAME} bytes"
            ));
        }
        let mut secret = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut secret);
        Ok(KeyFile {
            name: name.to_string(),
            key: SigningKey::from_bytes(&secret),
        })
    }

    pub fn vk(&self) -> Vk {
        Vk::from_signing_key(&self.key)
    }

    pub fn join_code(&self) -> String {
        JoinCode::any_group(self.vk(), &self.name).encode()
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(&KeyFileJson {
            name: self.name.clone(),
            secret: bs58::encode(self.key.to_bytes()).into_string(),
        })
        .expect("serializing a struct of strings")
    }

    pub fn from_json(s: &str) -> Result<KeyFile> {
        let j: KeyFileJson = serde_json::from_str(s).context("not a ldctl key file")?;
        let bytes = bs58::decode(&j.secret)
            .into_vec()
            .context("the secret in the key file is damaged")?;
        let secret: [u8; 32] = bytes
            .try_into()
            .map_err(|_| anyhow!("the secret in the key file is not 32 bytes"))?;
        Ok(KeyFile {
            name: j.name,
            key: SigningKey::from_bytes(&secret),
        })
    }

    pub fn load(path: &Path) -> Result<KeyFile> {
        let s = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read key file {}", path.display()))?;
        Self::from_json(&s).with_context(|| format!("in {}", path.display()))
    }

    /// Refuses to overwrite an existing file. Created with mode 0600.
    pub fn save_new(&self, path: &Path) -> Result<()> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .with_context(|| format!("cannot create {} (it must not exist yet)", path.display()))?;
        f.write_all(self.to_json().as_bytes())?;
        f.write_all(b"\n")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_round_trip_keeps_key_and_name() {
        let k = KeyFile::generate("Alice").unwrap();
        let back = KeyFile::from_json(&k.to_json()).unwrap();
        assert_eq!(back.vk(), k.vk());
        assert_eq!(back.name, "Alice");
        let code = JoinCode::decode(&k.join_code()).unwrap();
        assert_eq!(code.member, k.vk());
        assert_eq!(code.name, "Alice");
    }

    #[test]
    fn rejects_bad_names_and_garbage() {
        assert!(KeyFile::generate("  ").is_err());
        assert!(KeyFile::generate(&"x".repeat(MAX_MEMBER_NAME + 1)).is_err());
        assert!(KeyFile::from_json("{}").is_err());
        assert!(KeyFile::from_json(r#"{"name":"a","secret":"abc"}"#).is_err());
    }

    #[test]
    fn save_new_is_0600_and_refuses_overwrite() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("ldctl-keytest-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("k.json");
        let k = KeyFile::generate("Bob").unwrap();
        k.save_new(&p).unwrap();
        assert_eq!(
            std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(k.save_new(&p).is_err());
        assert_eq!(KeyFile::load(&p).unwrap().vk(), k.vk());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
