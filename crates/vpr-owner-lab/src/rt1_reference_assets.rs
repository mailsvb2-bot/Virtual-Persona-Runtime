//! Consented media references owned by the canonical encrypted Persona envelope.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const MAX_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceKind {
    Voice,
    Appearance,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ReferenceSummary {
    pub kind: ReferenceKind,
    pub persona_id: String,
    pub persona_version: u64,
    pub media_type: String,
    pub sha256: String,
    pub bytes: usize,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct ReferenceAsset {
    summary: ReferenceSummary,
    payload: Vec<u8>,
}

impl std::fmt::Debug for ReferenceAsset {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReferenceAsset")
            .field("summary", &self.summary)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReferenceAssets {
    voice: Option<ReferenceAsset>,
    appearance: Option<ReferenceAsset>,
}

fn valid_media(kind: ReferenceKind, media: &str, body: &[u8]) -> bool {
    match (kind, media) {
        (ReferenceKind::Voice, "audio/wav") => {
            body.len() >= 44 && body.starts_with(b"RIFF") && &body[8..12] == b"WAVE"
        }
        (ReferenceKind::Voice, "audio/webm") => body.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]),
        (ReferenceKind::Appearance, "image/png") => body.starts_with(b"\x89PNG\r\n\x1a\n"),
        (ReferenceKind::Appearance, "image/jpeg") => body.starts_with(&[0xff, 0xd8, 0xff]),
        _ => false,
    }
}

pub(crate) fn digest(body: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut result = String::with_capacity(64);
    for byte in Sha256::digest(body) {
        write!(&mut result, "{byte:02x}").expect("writing to String cannot fail");
    }
    result
}

impl ReferenceAssets {
    pub(crate) fn is_empty(&self) -> bool {
        self.voice.is_none() && self.appearance.is_none()
    }

    pub(crate) fn summary(&self, kind: ReferenceKind) -> Option<&ReferenceSummary> {
        match kind {
            ReferenceKind::Voice => self.voice.as_ref(),
            ReferenceKind::Appearance => self.appearance.as_ref(),
        }
        .map(|asset| &asset.summary)
    }

    pub(crate) fn preparation_payload(
        &self,
        expected: &ReferenceSummary,
    ) -> Result<Vec<u8>, String> {
        let asset = match expected.kind {
            ReferenceKind::Voice => self.voice.as_ref(),
            ReferenceKind::Appearance => self.appearance.as_ref(),
        }
        .ok_or("reference missing")?;
        if &asset.summary != expected || digest(&asset.payload) != expected.sha256 {
            return Err("preparation reference changed".into());
        }
        Ok(asset.payload.clone())
    }

    pub(crate) fn summaries(&self) -> Vec<ReferenceSummary> {
        self.voice
            .iter()
            .chain(self.appearance.iter())
            .map(|asset| asset.summary.clone())
            .collect()
    }

    pub(crate) fn replace(
        &mut self,
        persona_id: String,
        version: u64,
        kind: ReferenceKind,
        media_type: String,
        payload: Vec<u8>,
    ) -> Result<ReferenceSummary, String> {
        if payload.is_empty()
            || payload.len() > MAX_BYTES
            || !valid_media(kind, &media_type, &payload)
        {
            return Err("unsupported or oversized reference".into());
        }
        let summary = ReferenceSummary {
            kind,
            persona_id,
            persona_version: version,
            media_type,
            sha256: digest(&payload),
            bytes: payload.len(),
        };
        let asset = ReferenceAsset {
            summary: summary.clone(),
            payload,
        };
        match kind {
            ReferenceKind::Voice => self.voice = Some(asset),
            ReferenceKind::Appearance => self.appearance = Some(asset),
        }
        Ok(summary)
    }

    pub(crate) fn clear(&mut self, kind: ReferenceKind) {
        match kind {
            ReferenceKind::Voice => self.voice = None,
            ReferenceKind::Appearance => self.appearance = None,
        }
    }

    pub(crate) fn validate(&self, persona: &str, version: u64) -> Result<(), String> {
        for (kind, slot) in [
            (ReferenceKind::Voice, &self.voice),
            (ReferenceKind::Appearance, &self.appearance),
        ] {
            if let Some(asset) = slot {
                let s = &asset.summary;
                if s.kind != kind
                    || s.persona_id != persona
                    || s.persona_version != version
                    || s.bytes != asset.payload.len()
                    || s.bytes > MAX_BYTES
                    || !valid_media(kind, &s.media_type, &asset.payload)
                    || s.sha256 != digest(&asset.payload)
                {
                    return Err("invalid canonical reference binding".into());
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_roundtrip_are_version_bound_and_independently_erasable() {
        let mut assets = ReferenceAssets::default();
        assets
            .replace(
                "persona".into(),
                2,
                ReferenceKind::Appearance,
                "image/png".into(),
                b"\x89PNG\r\n\x1a\nexample".to_vec(),
            )
            .unwrap();
        let raw = serde_json::to_string(&assets).unwrap();
        let mut restored: ReferenceAssets = serde_json::from_str(&raw).unwrap();
        assert_eq!(assets, restored);
        assert!(restored.validate("persona", 2).is_ok());
        assert!(restored.validate("other", 2).is_err());
        assert!(restored.validate("persona", 3).is_err());
        assert!(
            restored
                .replace(
                    "persona".into(),
                    2,
                    ReferenceKind::Voice,
                    "audio/wav".into(),
                    vec![1; 44]
                )
                .is_err()
        );
        restored.clear(ReferenceKind::Voice);
        assert_eq!(restored.summaries().len(), 1);
        restored.clear(ReferenceKind::Appearance);
        assert!(restored.is_empty());
    }
}
