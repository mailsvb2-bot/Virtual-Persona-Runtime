//! Durable projection of the canonical domain attempt. No separate queue or readiness authority.
use serde::{Deserialize, Serialize};
use vpr_domain::{
    Modality, PersonaId, PersonaVersion, PreparationJob, PreparationJobId, PreparationJobState,
};

use crate::rt1_reference_assets::{ReferenceAssets, ReferenceKind, ReferenceSummary};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PreparationStatus {
    pub job_id: String,
    pub reference: ReferenceSummary,
    pub state: String,
    #[serde(default)]
    pub dispatch_unresolved: bool,
}

impl PreparationStatus {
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
}

impl PreparationAttempts {
    pub(crate) fn is_empty(&self) -> bool {
        self.voice.is_none() && self.appearance.is_none() && self.unresolved.is_empty()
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
        if let Some(mut attempt) = self.slot(kind).take()
            && is_unresolved(&attempt)
        {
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
        };
        *self.slot(kind) = Some(status.clone());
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
    ) -> Result<PreparationStatus, String> {
        let attempt = self.slot(kind).as_mut().ok_or("preparation missing")?;
        if attempt.job_id != id {
            return Err("stale preparation attempt".into());
        }
        let mut job = attempt.job()?;
        job.begin().map_err(|e| e.to_string())?;
        attempt.state = "preparing".into();
        attempt.dispatch_unresolved = true;
        Ok(attempt.clone())
    }

    // Only undispatched queued attempts are automatically recoverable.
    // Unknown external outcomes are retained, never silently retried.
    pub(crate) fn recover(&self) -> Result<(), String> {
        for attempt in self.statuses() {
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
