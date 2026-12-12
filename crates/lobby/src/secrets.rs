//! Encrypts secrets kept in the database (PASETO v4.local), so a leaked
//! database or backup doesn't leak them.

use pasetors::keys::SymmetricKey;
use pasetors::token::UntrustedToken;
use pasetors::version4::{LocalToken, V4};
use pasetors::Local;
use sha2::{Digest, Sha256};

pub const MIN_KEY_LEN: usize = 32;

pub struct Secrets {
    key: SymmetricKey<V4>,
}

impl Secrets {
    /// `key` is any random string of at least `MIN_KEY_LEN` characters.
    pub fn new(key: &str) -> Result<Self, String> {
        if key.len() < MIN_KEY_LEN {
            return Err(format!("SECRETS_KEY must have at least {MIN_KEY_LEN} random characters"));
        }
        let mut hash = Sha256::new();
        hash.update(b"nodetunnel-secrets-v1\0");
        hash.update(key.as_bytes());
        let key = SymmetricKey::from(&hash.finalize()).map_err(|e| e.to_string())?;
        Ok(Self { key })
    }

    /// `context` says what the secret is for. It can't be read back as another one.
    pub fn encrypt(&self, secret: &str, context: &str) -> Result<String, String> {
        LocalToken::encrypt(&self.key, secret.as_bytes(), None, Some(context.as_bytes())).map_err(|e| e.to_string())
    }

    pub fn decrypt(&self, encrypted: &str, context: &str) -> Result<String, String> {
        let token = UntrustedToken::<Local, V4>::try_from(encrypted).map_err(|e| e.to_string())?;
        let opened = LocalToken::decrypt(&self.key, &token, None, Some(context.as_bytes()))
            .map_err(|_| "can't decrypt; was SECRETS_KEY changed?".to_string())?;
        Ok(opened.payload().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_open_only_with_the_same_key_and_context() {
        let secrets = Secrets::new(&"a".repeat(32)).unwrap();
        let encrypted = secrets.encrypt("publisher-key", "steam:game").unwrap();
        assert!(!encrypted.contains("publisher-key"));
        assert_eq!(secrets.decrypt(&encrypted, "steam:game").unwrap(), "publisher-key");
        assert!(secrets.decrypt(&encrypted, "steam:other").is_err());
        assert!(Secrets::new(&"b".repeat(32)).unwrap().decrypt(&encrypted, "steam:game").is_err());
        assert!(Secrets::new("short").is_err());
    }
}
