//! Durable projection of the canonical domain attempt. No separate queue or readiness authority.
use serde::{Deserialize, Serialize};
use vpr_domain::{
    Modality, PersonaId, PersonaVersion, PreparationJob, PreparationJobId, PreparationJobState,
};
use vpr_integration::{PreparationBinding, PreparationObservation, PreparationOperation};

use crate::rt1_reference_assets::{ReferenceAssets, ReferenceKind, ReferenceSummary};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PreparationStatus {
    pub job_id: String,
    pub reference: ReferenceSummary,
    pub state: String,
    #[serde(default)]
    pub dispatch_unresolved: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configuration_sha256: Option<[u8; 32]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_operation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_id: Option<String>,
}

impl PreparationStatus {
    pub(crate) fn binding(
        &self,
        configuration_sha256: [u8; 32],
    ) -> Result<PreparationBinding, String> {
        let job = self.job()?;
        let mut reference_sha256 = [0_u8; 32];
        let digest = self.reference.sha256.as_bytes();
        if digest.len() != 64 || !digest.iter().all(u8::is_ascii_hexdigit) {
            return Err("invalid reference digest".into());
        }
        for (index, byte) in reference_sha256.iter_mut().enumerate() {
            let pair = std::str::from_utf8(&digest[index * 2..index * 2 + 2])
                .map_err(|_| "invalid reference digest")?;
            *byte = u8::from_str_radix(pair, 16).map_err(|_| "invalid reference digest")?;
        }
        Ok(PreparationBinding {
            job_id: job.id().clone(),
            persona_id: job.persona_id().clone(),
            persona_version: job.persona_version(),
            modality: job.modality(),
            reference_sha256,
            configuration_sha256,
        })
    }

    fn job(&self) -> Result<PreparationJob, String> {
        let state = match self.state.as_str() {
            "queued" => PreparationJobState::Queued,
            "preparing" => PreparationJobState::Preparing,
            "validating" => PreparationJobState::Validating,
            "failed" => PreparationJobState::Failed,
            "cancelled" => PreparationJobState::Cancelled,
            // No provider result can be promoted until a verified adapter exists.
            _ => return Err("unsupported persisted preparation state".into()),
        };
        if self.dispatch_unresolved
            && !matches!(
                state,
                PreparationJobState::Preparing
                    | PreparationJobState::Validating
                    | PreparationJobState::Cancelled
            )
        {
            return Err("invalid unresolved dispatch state".into());
        }
        if self.external_operation_id.as_ref().is_some_and(|id| {
            self.configuration_sha256.is_none()
                || id.trim().is_empty()
                || id.len() > 512
                || id.chars().any(char::is_control)
        }) || (self.configuration_sha256.is_some() && state == PreparationJobState::Queued)
        {
            return Err("invalid preparation operation binding".into());
        }
        if self.resource_id.as_ref().is_some_and(|id| {
            self.external_operation_id.is_none()
                || id.trim().is_empty()
                || id.len() > 512
                || id.chars().any(char::is_control)
                || matches!(
                    state,
                    PreparationJobState::Queued | PreparationJobState::Preparing
                )
        }) {
            return Err("invalid preparation resource binding".into());
        }
        PreparationJob::restore(
            PreparationJobId::new(&self.job_id).map_err(|e| e.to_string())?,
            PersonaId::new(&self.reference.persona_id).map_err(|e| e.to_string())?,
            PersonaVersion::new(self.reference.persona_version).ok_or("invalid Persona version")?,
            modality(self.reference.kind),
            state,
        )
        .map_err(|e| e.to_string())
    }
}

fn is_unresolved(attempt: &PreparationStatus) -> bool {
    attempt.dispatch_unresolved || matches!(attempt.state.as_str(), "preparing" | "validating")
}

pub(crate) const fn modality(kind: ReferenceKind) -> Modality {
    match kind {
        ReferenceKind::Voice => Modality::Voice,
        ReferenceKind::Appearance => Modality::Video,
    }
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PreparationAttempts {
    voice: Option<PreparationStatus>,
    appearance: Option<PreparationStatus>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    unresolved: Vec<PreparationStatus>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    completed: Vec<PreparationStatus>,
}

impl PreparationAttempts {
    pub(crate) fn is_empty(&self) -> bool {
        self.voice.is_none()
            && self.appearance.is_none()
            && self.unresolved.is_empty()
            && self.completed.is_empty()
    }

    fn slot(&mut self, kind: ReferenceKind) -> &mut Option<PreparationStatus> {
        match kind {
            ReferenceKind::Voice => &mut self.voice,
            ReferenceKind::Appearance => &mut self.appearance,
        }
    }

    pub(crate) fn statuses(&self) -> Vec<PreparationStatus> {
        self.voice
            .iter()
            .chain(self.appearance.iter())
            .chain(self.unresolved.iter())
            .cloned()
            .collect()
    }

    pub(crate) fn find(&self, id: &str) -> Option<PreparationStatus> {
        self.voice
            .iter()
            .chain(self.appearance.iter())
            .chain(self.unresolved.iter())
            .chain(self.completed.iter())
            .find(|attempt| attempt.job_id == id)
            .cloned()
    }

    pub(crate) fn require_resolved(&self, kind: ReferenceKind) -> Result<(), String> {
        let attempt = match kind {
            ReferenceKind::Voice => &self.voice,
            ReferenceKind::Appearance => &self.appearance,
        };
        if attempt.as_ref().is_some_and(is_unresolved)
            || self
                .unresolved
                .iter()
                .any(|attempt| attempt.reference.kind == kind)
        {
            return Err("preparation dispatch requires reconciliation".into());
        }
        Ok(())
    }

    pub(crate) fn invalidate(&mut self, kind: ReferenceKind) -> Result<(), String> {
        if let Some(mut attempt) = self.slot(kind).take() {
            if !is_unresolved(&attempt) {
                if attempt.configuration_sha256.is_some() {
                    self.completed.push(attempt);
                }
                return Ok(());
            }
            let mut job = attempt.job()?;
            if job.state() != PreparationJobState::Cancelled {
                job.cancel().map_err(|e| e.to_string())?;
            }
            attempt.state = "cancelled".into();
            attempt.dispatch_unresolved = true;
            self.unresolved.push(attempt);
        }
        Ok(())
    }

    pub(crate) fn revoke_reference(&mut self, digest: &str) -> Result<(), String> {
        for kind in [ReferenceKind::Voice, ReferenceKind::Appearance] {
            let matches = self
                .slot(kind)
                .as_ref()
                .is_some_and(|attempt| attempt.reference.sha256 == digest);
            if matches {
                self.invalidate(kind)?;
            }
        }
        Ok(())
    }

    pub(crate) fn validate(
        &self,
        references: &ReferenceAssets,
        persona: &str,
        version: u64,
    ) -> Result<(), String> {
        for (kind, attempt) in [
            (ReferenceKind::Voice, &self.voice),
            (ReferenceKind::Appearance, &self.appearance),
        ] {
            if let Some(attempt) = attempt {
                if attempt.reference.kind != kind
                    || attempt.reference.persona_id != persona
                    || attempt.reference.persona_version != version
                    || references.summary(kind) != Some(&attempt.reference)
                {
                    return Err("stale preparation reference binding".into());
                }
                attempt.job()?;
            }
        }
        for attempt in &self.unresolved {
            if !attempt.dispatch_unresolved
                || attempt.state != "cancelled"
                || attempt.reference.persona_id != persona
                || attempt.reference.persona_version > version
            {
                return Err("invalid detached preparation dispatch".into());
            }
            attempt.job()?;
        }
        for attempt in &self.completed {
            if is_unresolved(attempt)
                || !matches!(attempt.state.as_str(), "cancelled" | "failed")
                || attempt.configuration_sha256.is_none()
                || attempt.reference.persona_id != persona
                || attempt.reference.persona_version > version
            {
                return Err("invalid terminal preparation evidence".into());
            }
            attempt.job()?;
        }
        Ok(())
    }

    pub(crate) fn queue(
        &mut self,
        reference: ReferenceSummary,
        profile: &vpr_domain::PersonaProfile,
        id: PreparationJobId,
    ) -> Result<PreparationStatus, String> {
        self.require_resolved(reference.kind)?;
        let jobs = self
            .voice
            .iter()
            .chain(self.appearance.iter())
            .map(PreparationStatus::job)
            .collect::<Result<Vec<_>, _>>()?;
        let mut readiness = vpr_domain::PersonaReadiness::from_reviewed_jobs(profile, &jobs)
            .map_err(|e| e.to_string())?;
        let job = readiness
            .start_preparation(id, modality(reference.kind))
            .map_err(|e| e.to_string())?;
        let kind = reference.kind;
        let status = PreparationStatus {
            job_id: job.id().as_str().to_owned(),
            reference,
            state: "queued".into(),
            dispatch_unresolved: false,
            configuration_sha256: None,
            external_operation_id: None,
            resource_id: None,
        };
        if let Some(previous) = self.slot(kind).replace(status.clone())
            && previous.configuration_sha256.is_some()
        {
            self.completed.push(previous);
        }
        Ok(status)
    }

    pub(crate) fn cancel(&mut self, kind: ReferenceKind, id: &str) -> Result<(), String> {
        let attempt = self.slot(kind).as_mut().ok_or("preparation missing")?;
        if attempt.job_id != id {
            return Err("stale preparation attempt".into());
        }
        let mut job = attempt.job()?;
        if matches!(
            job.state(),
            PreparationJobState::Preparing | PreparationJobState::Validating
        ) {
            attempt.dispatch_unresolved = true;
        }
        if job.state() != PreparationJobState::Cancelled {
            job.cancel().map_err(|e| e.to_string())?;
            attempt.state = "cancelled".into();
        }
        Ok(())
    }

    // A durable dispatch marker must precede any provider side effect.
    // Unknown outcomes cannot be replaced by a new attempt.
    pub(crate) fn begin_dispatch(
        &mut self,
        kind: ReferenceKind,
        id: &str,
        binding: &PreparationBinding,
    ) -> Result<PreparationStatus, String> {
        let attempt = self.slot(kind).as_mut().ok_or("preparation missing")?;
        if attempt.job_id != id {
            return Err("stale preparation attempt".into());
        }
        let mut job = attempt.job()?;
        if &attempt.binding(binding.configuration_sha256)? != binding {
            return Err("foreign preparation dispatch binding".into());
        }
        job.begin().map_err(|e| e.to_string())?;
        attempt.configuration_sha256 = Some(binding.configuration_sha256);
        attempt.state = "preparing".into();
        attempt.dispatch_unresolved = true;
        Ok(attempt.clone())
    }

    // Persist an authenticated provider operation even if the owner cancelled
    // or replaced its reference during CREATE. Detached operations stay fenced.
    pub(crate) fn bind_operation(
        &mut self,
        operation: &PreparationOperation,
    ) -> Result<(), String> {
        let kind = match operation.binding.modality {
            Modality::Voice => ReferenceKind::Voice,
            Modality::Video => ReferenceKind::Appearance,
            Modality::Text => return Err("invalid preparation modality".into()),
        };
        let id = operation.binding.job_id.as_str();
        let attempt = if self.slot(kind).as_ref().is_some_and(|a| a.job_id == id) {
            self.slot(kind).as_mut()
        } else {
            self.unresolved.iter_mut().find(|a| a.job_id == id)
        }
        .ok_or("preparation missing")?;
        let configuration = attempt.configuration_sha256.ok_or("dispatch not bound")?;
        let expected = attempt.binding(configuration)?;
        if !is_unresolved(attempt) || !operation.matches(&expected) {
            return Err("foreign preparation operation".into());
        }
        if attempt
            .external_operation_id
            .as_ref()
            .is_some_and(|existing| existing != &operation.external_id)
        {
            return Err("conflicting preparation operation".into());
        }
        attempt.external_operation_id = Some(operation.external_id.clone());
        Ok(())
    }

    pub(crate) fn apply_observation(
        &mut self,
        operation: &PreparationOperation,
        observation: &PreparationObservation,
    ) -> Result<(), String> {
        self.bind_operation(operation)?;
        let kind = match operation.binding.modality {
            Modality::Voice => ReferenceKind::Voice,
            Modality::Video => ReferenceKind::Appearance,
            Modality::Text => return Err("invalid preparation modality".into()),
        };
        let id = operation.binding.job_id.as_str();
        let detached = self.unresolved.iter().any(|attempt| attempt.job_id == id);
        let attempt = if detached {
            self.unresolved
                .iter_mut()
                .find(|attempt| attempt.job_id == id)
        } else {
            self.slot(kind).as_mut()
        }
        .ok_or("preparation missing")?;
        let mut job = attempt.job()?;
        match observation {
            PreparationObservation::Created { resource_id } => {
                if resource_id.trim().is_empty()
                    || resource_id.len() > 512
                    || resource_id.chars().any(char::is_control)
                    || attempt
                        .resource_id
                        .as_ref()
                        .is_some_and(|existing| existing != resource_id)
                {
                    return Err("conflicting preparation resource".into());
                }
                attempt.resource_id = Some(resource_id.clone());
                if job.state() == PreparationJobState::Preparing {
                    job.begin_validation().map_err(|error| error.to_string())?;
                    attempt.state = "validating".into();
                }
            }
            PreparationObservation::Cancelled | PreparationObservation::Failed => {
                if job.state() == PreparationJobState::Cancelled {
                    attempt.dispatch_unresolved = false;
                } else {
                    if *observation == PreparationObservation::Cancelled {
                        job.cancel().map_err(|error| error.to_string())?;
                        attempt.state = "cancelled".into();
                    } else {
                        job.fail().map_err(|error| error.to_string())?;
                        attempt.state = "failed".into();
                    }
                    attempt.dispatch_unresolved = false;
                }
                if detached {
                    let terminal = attempt.clone();
                    self.unresolved.retain(|entry| entry.job_id != id);
                    self.completed.push(terminal);
                }
            }
            PreparationObservation::Pending | PreparationObservation::Unknown => {}
        }
        Ok(())
    }

    // Only undispatched queued attempts are automatically recoverable.
    // Unknown external outcomes are retained, never silently retried.
    pub(crate) fn recover(&self) -> Result<(), String> {
        for attempt in self.statuses().iter().chain(self.completed.iter()) {
            attempt.job()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn validating_attempt() -> PreparationStatus {
        PreparationStatus {
            job_id: "job-1".into(),
            reference: ReferenceSummary {
                kind: ReferenceKind::Voice,
                persona_id: "persona-1".into(),
                persona_version: 1,
                media_type: "audio/wav".into(),
                sha256: "a".repeat(64),
                bytes: 44,
            },
            state: "validating".into(),
            dispatch_unresolved: false,
            configuration_sha256: None,
            external_operation_id: None,
            resource_id: None,
        }
    }

    #[test]
    fn validating_attempt_cancellation_preserves_dispatch_fence() {
        let mut attempts = PreparationAttempts {
            voice: Some(validating_attempt()),
            ..PreparationAttempts::default()
        };
        attempts.cancel(ReferenceKind::Voice, "job-1").unwrap();
        assert!(attempts.require_resolved(ReferenceKind::Voice).is_err());
        assert!(attempts.statuses()[0].dispatch_unresolved);
        assert!(attempts.recover().is_ok());
    }

    #[test]
    fn revocation_cancels_only_matching_reference_and_retains_dispatch() {
        let mut status = validating_attempt();
        status.configuration_sha256 = Some([3; 32]);
        let digest = status.reference.sha256.clone();
        let mut attempts = PreparationAttempts {
            voice: Some(status),
            ..PreparationAttempts::default()
        };
        attempts.revoke_reference("unrelated").unwrap();
        assert_eq!(attempts.statuses()[0].state, "validating");
        attempts.revoke_reference(&digest).unwrap();
        assert_eq!(attempts.statuses()[0].state, "cancelled");
        assert!(attempts.require_resolved(ReferenceKind::Voice).is_err());
    }

    #[test]
    fn detached_cleanup_retains_financial_correlation() {
        let mut status = validating_attempt();
        status.configuration_sha256 = Some([3; 32]);
        let operation = PreparationOperation {
            binding: status.binding([3; 32]).unwrap(),
            external_id: "voice-1".into(),
        };
        let mut attempts = PreparationAttempts {
            voice: Some(status),
            ..PreparationAttempts::default()
        };
        attempts.invalidate(ReferenceKind::Voice).unwrap();
        attempts
            .apply_observation(&operation, &PreparationObservation::Cancelled)
            .unwrap();
        assert!(attempts.require_resolved(ReferenceKind::Voice).is_ok());
        let terminal = attempts.find("job-1").unwrap();
        assert_eq!(terminal.state, "cancelled");
        assert!(!terminal.dispatch_unresolved);
        assert_eq!(terminal.external_operation_id.as_deref(), Some("voice-1"));
        let restored: PreparationAttempts =
            serde_json::from_str(&serde_json::to_string(&attempts).unwrap()).unwrap();
        assert_eq!(restored.find("job-1"), Some(terminal));
        assert!(restored.recover().is_ok());
    }

    #[test]
    fn asynchronous_resource_identity_is_durable_and_immutable() {
        let mut status = validating_attempt();
        status.configuration_sha256 = Some([3; 32]);
        let operation = PreparationOperation {
            binding: status.binding([3; 32]).unwrap(),
            external_id: "operation-1".into(),
        };
        let mut attempts = PreparationAttempts {
            voice: Some(status),
            ..PreparationAttempts::default()
        };
        let created = PreparationObservation::Created {
            resource_id: "resource-1".into(),
        };
        attempts.apply_observation(&operation, &created).unwrap();
        let restored: PreparationAttempts =
            serde_json::from_str(&serde_json::to_string(&attempts).unwrap()).unwrap();
        let status = restored.find("job-1").unwrap();
        assert_eq!(status.resource_id.as_deref(), Some("resource-1"));
        assert_eq!(status.external_operation_id.as_deref(), Some("operation-1"));
        assert_eq!(status.state, "validating");
        assert!(
            attempts
                .apply_observation(
                    &operation,
                    &PreparationObservation::Created {
                        resource_id: "resource-2".into(),
                    },
                )
                .is_err()
        );
    }

    #[test]
    fn invalidating_validating_attempt_retains_detached_dispatch() {
        let mut attempts = PreparationAttempts {
            voice: Some(validating_attempt()),
            ..PreparationAttempts::default()
        };
        attempts.invalidate(ReferenceKind::Voice).unwrap();
        assert!(attempts.voice.is_none());
        assert!(attempts.require_resolved(ReferenceKind::Voice).is_err());
        assert!(attempts.require_resolved(ReferenceKind::Appearance).is_ok());
        assert!(attempts.recover().is_ok());
    }
}
