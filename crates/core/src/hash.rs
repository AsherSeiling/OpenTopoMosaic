use serde::Serialize;
use sha2::{Digest, Sha256};
use std::path::Path;

/// sha256 hex of the canonical JSON encoding of `v`.
pub fn hash_json<T: Serialize>(v: &T) -> String {
    let bytes = serde_json::to_vec(v).expect("serializable");
    hex::encode(Sha256::digest(&bytes))
}

/// sha256 hex of a file's bytes.
pub fn hash_file(p: &Path) -> std::io::Result<String> {
    use std::io::Read;
    let mut f = std::fs::File::open(p)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stable() {
        assert_eq!(hash_json(&(1, "a")), hash_json(&(1, "a")));
        assert_ne!(hash_json(&(1, "a")), hash_json(&(2, "a")));
    }
}
