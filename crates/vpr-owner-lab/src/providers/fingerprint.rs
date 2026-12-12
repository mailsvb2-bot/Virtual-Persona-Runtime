//! Canonical provider configuration fingerprints.
use super::ProviderDescriptor;
use crate::voice_profile::VoiceProfile;
use sha2::{Digest, Sha256};
use std::fmt::Write as _;

pub(super) fn descriptor(
    role: &str,
    provider: &str,
    model_or_representation: &str,
    configuration_parts: &[&str],
) -> ProviderDescriptor {
    let mut hasher = Sha256::new();
    hasher.update(b"vpr-provider-state-v1\nrole=");
    hasher.update(role.as_bytes());
    hasher.update(b"\nprovider=");
    hasher.update(provider.as_bytes());
    for part in configuration_parts {
        hasher.update(b"\npart=");
        hasher.update(part.as_bytes());
    }
    ProviderDescriptor {
        provider: provider.into(),
        model_or_representation: model_or_representation.into(),
        configuration_fingerprint_sha256: sha256_digest_hex(hasher.finalize()),
    }
}

pub(super) fn bind_tts_descriptor(
    mut descriptor: ProviderDescriptor,
    profile: &VoiceProfile,
) -> Result<ProviderDescriptor, String> {
    descriptor.model_or_representation = format!(
        "{}#{}@{}:v{}",
        profile.model, profile.voice, profile.profile_id, profile.version,
    );
    let bytes = serde_json::to_vec(profile).map_err(|_| "INVALID_VOICE_PROFILE")?;
    let mut hasher = Sha256::new();
    hasher.update(descriptor.configuration_fingerprint_sha256.as_bytes());
    hasher.update(&bytes);
    descriptor.configuration_fingerprint_sha256 = sha256_digest_hex(hasher.finalize());
    Ok(descriptor)
}

fn sha256_digest_hex(digest: impl AsRef<[u8]>) -> String {
    let mut encoded = String::with_capacity(64);
    for byte in digest.as_ref() {
        write!(&mut encoded, "{byte:02x}").expect("writing to String cannot fail");
    }
    encoded
}
