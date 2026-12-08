//! Linux authenticated encryption for the existing atomic Persona file.
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

pub(crate) const PREFIX: &str = "vpr-persona-aes256gcm-v1:";
const AAD: &[u8] = b"vpr-canonical-persona-file-v1";

pub(crate) fn configured() -> bool {
    std::env::var_os("VPR_PERSONA_ENCRYPTION_KEY_FILE").is_some()
}

fn key() -> Result<LessSafeKey, String> {
    let path = std::env::var_os("VPR_PERSONA_ENCRYPTION_KEY_FILE")
        .ok_or("Persona encryption key required")?;
    let path = Path::new(&path);
    let meta = std::fs::symlink_metadata(path).map_err(|_| "Persona key unavailable")?;
    if !path.is_absolute()
        || !meta.is_file()
        || meta.permissions().mode() & 0o077 != 0
        || meta.len() != 32
    {
        return Err("Persona key must be a private absolute 32-byte file".into());
    }
    let bytes = std::fs::read(path).map_err(|_| "Persona key unavailable")?;
    UnboundKey::new(&AES_256_GCM, &bytes)
        .map(LessSafeKey::new)
        .map_err(|_| "Persona encryption key invalid".into())
}

pub(crate) fn seal(raw: &[u8]) -> Result<Vec<u8>, String> {
    seal_with_key(raw, &key()?)
}

fn seal_with_key(raw: &[u8], key: &LessSafeKey) -> Result<Vec<u8>, String> {
    let mut nonce = [0_u8; 12];
    getrandom::fill(&mut nonce).map_err(|_| "Persona nonce unavailable")?;
    let mut body = raw.to_vec();
    key.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce),
        Aad::from(AAD),
        &mut body,
    )
    .map_err(|_| "Persona encryption failed")?;
    let mut result = PREFIX.to_owned();
    for byte in nonce.iter().chain(&body) {
        use std::fmt::Write as _;
        write!(&mut result, "{byte:02x}").map_err(|_| "Persona encoding failed")?;
    }
    Ok(result.into_bytes())
}

pub(crate) fn open(raw: &str) -> Result<String, String> {
    open_with_key(raw, &key()?)
}

fn open_with_key(raw: &str, key: &LessSafeKey) -> Result<String, String> {
    let Some(encoded) = raw.strip_prefix(PREFIX) else {
        return Err("encrypted Persona expected; explicit offline migration required".into());
    };
    if encoded.len() % 2 != 0 || encoded.len() < 56 || !encoded.is_ascii() {
        return Err("Persona encrypted record invalid".into());
    }
    let mut bytes = (0..encoded.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&encoded[i..i + 2], 16))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "Persona encrypted record invalid")?;
    let nonce: [u8; 12] = bytes[..12]
        .try_into()
        .map_err(|_| "Persona nonce invalid")?;
    let plain = key
        .open_in_place(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(AAD),
            &mut bytes[12..],
        )
        .map_err(|_| "Persona authentication failed")?;
    String::from_utf8(plain.to_vec()).map_err(|_| "Persona plaintext invalid".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encrypted_record_rejects_tampering_wrong_key_and_plaintext() {
        let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &[1; 32]).unwrap());
        let wrong = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &[2; 32]).unwrap());
        let input = "private owner dialogue";
        let encrypted = String::from_utf8(seal_with_key(input.as_bytes(), &key).unwrap()).unwrap();
        assert!(!encrypted.contains(input));
        assert_eq!(open_with_key(&encrypted, &key).unwrap(), input);
        assert!(open_with_key(&encrypted, &wrong).is_err());
        assert!(open_with_key(input, &key).is_err());
        let mut tampered = encrypted.into_bytes();
        let last = tampered.last_mut().unwrap();
        *last = if *last == b'0' { b'1' } else { b'0' };
        assert!(open_with_key(std::str::from_utf8(&tampered).unwrap(), &key).is_err());
    }
}
