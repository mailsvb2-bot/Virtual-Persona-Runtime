//! Pinned H3 graph shared by private preparation and owner preview.
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::io::Read;
use vpr_provider_local_open_source::h3_clip::H3Clip;
#[derive(Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    pub persona_id: String,
    pub persona_version: u64,
    pub representation: String,
    endpoint: String,
    workflow_path: String,
    workflow_sha256: String,
    pub job_journal_path: std::path::PathBuf,
    output_directory: std::path::PathBuf,
    #[serde(default)]
    input_directory: Option<std::path::PathBuf>,
}

use crate::{Rt1WorkspaceService, providers::ScopedPreparationProvider};
use vpr_integration::{
    CancellationProbe, PreparationBinding, PreparationInput, PreparationObservation,
    PreparationOperation, PreparationPort, ProviderDescriptor, ProviderError, ProviderErrorKind,
};
const UNAVAILABLE: &str = "H3_WORKFLOW_UNAVAILABLE";

fn hash(bytes: &[u8]) -> String {
    crate::rt1_reference_assets::digest(bytes)
}

impl Binding {
    fn clip(&self, job: String) -> Result<H3Clip, &'static str> {
        let mut bytes = Vec::new();
        std::fs::File::open(&self.workflow_path)
            .map_err(|_| UNAVAILABLE)?
            .take(1_048_577)
            .read_to_end(&mut bytes)
            .map_err(|_| UNAVAILABLE)?;
        if bytes.len() > 1_048_576 {
            return Err(UNAVAILABLE);
        }
        if hash(&bytes) != self.workflow_sha256 {
            return Err("H3_WORKFLOW_DIGEST_MISMATCH");
        }
        let graph = serde_json::from_slice(&bytes).map_err(|_| UNAVAILABLE)?;
        H3Clip::new(
            &self.endpoint,
            graph,
            self.representation.clone(),
            job,
            self.job_journal_path.clone(),
            self.output_directory.clone(),
        )
        .map_err(|_| UNAVAILABLE)
    }

    /// Build the same pinned graph for ordinary and personalized previews.
    /// # Errors
    /// Denies changed workflows, foreign owners and unprepared images.
    pub fn preview(&self, job: String) -> Result<H3Clip, &'static str> {
        let clip = self.clip(job)?;
        let Some(dir) = self.input_directory.clone() else {
            let token = std::env::var("VPR_H3_ACCOUNTING_OWNER_TOKEN").map_err(|_| UNAVAILABLE)?;
            let workspace = Rt1WorkspaceService::new();
            let references = workspace
                .reference_status(&token)
                .map_err(|_| UNAVAILABLE)?;
            if references
                .iter()
                .any(|reference| reference.kind == crate::ReferenceKind::Appearance)
            {
                return Err("H3_PERSONALIZED_INPUT_REQUIRED");
            }
            return Ok(clip);
        };
        let (adapter, config) = portrait_binding().map_err(|_| UNAVAILABLE)?;
        if &config != self {
            return Err(UNAVAILABLE);
        }
        let (job_id, resource) = adapter.ready_resource().ok_or("H3_PORTRAIT_NOT_PREPARED")?;
        clip.with_portrait(dir, move || {
            let (current, bytes) = adapter.source().ok()?;
            if !current.preview_prepared()
                || current.job_id != job_id
                || current.resource_id.as_ref() != Some(&resource)
                || current.configuration_sha256 != Some(adapter.configuration)
            {
                return None;
            }
            let png = normalize(&bytes, &current.reference.media_type)?;
            (hash(&png) == resource).then_some(png)
        })
        .map_err(|_| UNAVAILABLE)
    }
}

fn normalize(bytes: &[u8], media: &str) -> Option<Vec<u8>> {
    use image::{ImageDecoder, ImageFormat, ImageReader, Limits};
    use std::io::Cursor;
    let format = match media {
        "image/jpeg" => ImageFormat::Jpeg,
        "image/png" => ImageFormat::Png,
        _ => return None,
    };
    if bytes.len() > 2 * 1024 * 1024 {
        return None;
    }
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(4096);
    limits.max_alloc = Some(96 * 1024 * 1024);
    reader.limits(limits);
    let decoder = reader.into_decoder().ok()?;

    let (w, h) = decoder.dimensions();
    if w.min(h) < 128 || u64::from(w) * u64::from(h) > 8_388_608 {
        return None;
    }
    let mut decoder = decoder;
    let orientation = decoder.orientation().ok()?;
    let mut image = image::DynamicImage::from_decoder(decoder).ok()?;
    image.apply_orientation(orientation);
    if image.color().has_alpha() && image.to_rgba8().pixels().any(|p| p[3] != 255) {
        return None;
    }
    let mut png = Cursor::new(Vec::new());
    if w.max(h) > 1536 {
        image = image.thumbnail(1536, 1536);
    }
    image.to_rgb8().write_to(&mut png, ImageFormat::Png).ok()?;
    Some(png.into_inner())
}

struct PortraitAdapter {
    token: String,
    owner: String,
    digest: String,
    configuration: [u8; 32],
}

fn portrait_binding() -> Result<(PortraitAdapter, Binding), String> {
    let raw = std::env::var("VPR_H3_OWNER_PREVIEW").map_err(|_| UNAVAILABLE)?;
    let config: Binding = serde_json::from_str(&raw).map_err(|_| UNAVAILABLE)?;
    let token = std::env::var("VPR_H3_ACCOUNTING_OWNER_TOKEN").map_err(|_| UNAVAILABLE)?;
    let identity = Rt1WorkspaceService::new().private_owner_binding(&token)?;
    if config.input_directory.is_none()
        || identity.persona_id != config.persona_id
        || identity.persona_version != config.persona_version
    {
        return Err(UNAVAILABLE.into());
    }
    let mut sha = Sha256::new();
    sha.update(b"vpr-h3-rgb-png-v1");
    sha.update(identity.owner_id.as_bytes());
    sha.update(raw.as_bytes());
    Ok((
        PortraitAdapter {
            token,
            owner: identity.owner_id,
            digest: config.representation.clone(),
            configuration: sha.finalize().into(),
        },
        config,
    ))
}

pub(crate) fn scoped(owner: &str, digest: &str) -> Result<ScopedPreparationProvider, String> {
    let (adapter, config) = portrait_binding()?;
    if adapter.owner != owner || adapter.digest != digest {
        return Err(UNAVAILABLE.into());
    }
    config
        .clip("00000000-0000-0000-0000-000000000000".into())?
        .with_portrait(config.input_directory.ok_or(UNAVAILABLE)?, || None)
        .map_err(|_| UNAVAILABLE)?;
    Ok(ScopedPreparationProvider {
        descriptor: ProviderDescriptor {
            provider: "minimax-h3-comfyui".into(),
            model: "h3-ref2va".into(),
            representation: Some(digest.into()),
        },
        configuration: adapter.configuration,
        port: Box::new(adapter),
    })
}

fn denied() -> ProviderError {
    ProviderError {
        kind: ProviderErrorKind::InvalidResponse,
        retryable: false,
    }
}
impl PortraitAdapter {
    fn source(&self) -> Result<(crate::PreparationStatus, Vec<u8>), ProviderError> {
        Rt1WorkspaceService::new()
            .portrait_source(&self.token, &self.digest)
            .map_err(|_| denied())
    }
    fn ready_resource(&self) -> Option<(String, String)> {
        let (s, _) = self.source().ok()?;
        if !s.preview_prepared() || s.configuration_sha256 != Some(self.configuration) {
            return None;
        }
        Some((s.job_id, s.resource_id?))
    }
    fn operation(&self, b: &PreparationBinding) -> Result<PreparationOperation, ProviderError> {
        if b.configuration_sha256 != self.configuration || b.modality != vpr_domain::Modality::Video
        {
            return Err(denied());
        }
        Ok(PreparationOperation {
            binding: b.clone(),
            external_id: format!("h3:{}", b.job_id.as_str()),
        })
    }
}
impl PreparationPort for PortraitAdapter {
    fn start(
        &self,
        input: &PreparationInput<'_>,
        cancel: &dyn CancellationProbe,
    ) -> Result<PreparationOperation, ProviderError> {
        if cancel.is_cancelled()
            || hash(input.bytes) != self.digest
            || input.binding.reference_sha256 != <[u8; 32]>::from(Sha256::digest(input.bytes))
        {
            return Err(denied());
        }
        self.operation(input.binding)
    }
    fn observe(&self, op: &PreparationOperation) -> Result<PreparationObservation, ProviderError> {
        if &self.operation(&op.binding)? != op {
            return Err(denied());
        }
        let (s, bytes) = self.source()?;
        if s.binding(self.configuration).map_err(|_| denied())? != op.binding {
            return Err(denied());
        }
        Ok(normalize(&bytes, &s.reference.media_type).map_or(
            PreparationObservation::Failed,
            |png| PreparationObservation::Created {
                resource_id: hash(&png),
            },
        ))
    }
    fn cancel(&self, op: &PreparationOperation) -> Result<PreparationObservation, ProviderError> {
        if &self.operation(&op.binding)? != op {
            return Err(denied());
        }
        // Preparation is deterministic and has no external side effects.
        Ok(PreparationObservation::Cancelled)
    }
    fn reconcile(
        &self,
        b: &PreparationBinding,
    ) -> Result<Option<PreparationOperation>, ProviderError> {
        self.operation(b).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageFormat, RgbImage};
    use std::io::Cursor;
    #[test]
    fn rejects_fake_tiny_or_mislabeled_images_and_strips_extra_bytes() {
        assert!(normalize(b"\x89PNG\r\n\x1a\n", "image/png").is_none());
        for size in [32, 128] {
            let mut out = Cursor::new(Vec::new());
            RgbImage::new(size, size)
                .write_to(&mut out, ImageFormat::Png)
                .unwrap();
            let mut bytes = out.into_inner();
            assert!(normalize(&bytes, "image/jpeg").is_none());
            if size == 32 {
                assert!(normalize(&bytes, "image/png").is_none());
                continue;
            }
            let clean = normalize(&bytes, "image/png").unwrap();
            bytes.extend_from_slice(b"private-metadata");
            assert_eq!(normalize(&bytes, "image/png").unwrap(), clean);
            assert_eq!(image::load_from_memory(&clean).unwrap().width(), 128);
        }
    }
}
