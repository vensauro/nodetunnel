//! The relay's long-term key for encrypted connections without a lobby
//! (DIRECT hellos). Kept in a file so its public half, handed to players with
//! the relay's address, stays the same across restarts.

use std::fs;
use std::io::Write;
use std::path::Path;

use nodetunnel_protocol::secure::{base64url_decode, base64url_encode, DirectKey};

use crate::config::error::ConfigError;

/// Reads the key from `path`, or makes one and writes it there if the file
/// doesn't exist. `None` when `path` is empty: DIRECT hellos are refused.
///
/// # Errors
/// If the file can't be read or written, or doesn't hold a key.
pub fn load_or_create(path: &str) -> Result<Option<DirectKey>, ConfigError> {
    if path.is_empty() {
        return Ok(None);
    }
    let bad = |why: String| ConfigError::Invalid(format!("encryption_key_file {path}: {why}"));
    let path_ref = Path::new(path);
    let seed: [u8; 32] = if path_ref.exists() {
        let text = fs::read_to_string(path_ref).map_err(|e| bad(e.to_string()))?;
        base64url_decode(text.trim())
            .and_then(|b| b.try_into().ok())
            .ok_or_else(|| bad("not a key this relay wrote (32 bytes of base64url)".into()))?
    } else {
        let seed = nodetunnel_protocol::secure::random_key();
        write_private(path_ref, &base64url_encode(&seed)).map_err(|e| bad(e.to_string()))?;
        seed
    };
    Ok(Some(DirectKey::from_seed(&seed)))
}

fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    writeln!(file, "{text}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makes_a_key_once_and_reads_it_back() {
        let dir = std::env::temp_dir().join(format!("nodetunnel-direct-key-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("relay.key");
        let path = path.to_str().unwrap();

        let first = load_or_create(path).unwrap().unwrap();
        let again = load_or_create(path).unwrap().unwrap();
        assert_eq!(first.public_key(), again.public_key());

        fs::write(path, "not a key").unwrap();
        assert!(load_or_create(path).is_err());
        assert!(load_or_create("").unwrap().is_none());
        fs::remove_dir_all(&dir).unwrap();
    }
}
