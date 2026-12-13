//! Provider-neutral preparation boundary. The canonical owner authorizes and
//! reserves each operation before dispatch. Observations never grant authority.
use crate::{CancellationProbe, ProviderError};
use vpr_domain::{Modality, PersonaId, PersonaVersion, PreparationJobId};

/// Immutable identity retained before any external side effect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparationBinding {
    pub job_id: PreparationJobId,
    pub persona_id: PersonaId,
    pub persona_version: PersonaVersion,
    pub modality: Modality,
    pub reference_sha256: [u8; 32],
    pub configuration_sha256: [u8; 32],
}

/// A reference may contain biometric data. Do not implement Debug or log it.
pub struct PreparationInput<'a> {
    pub binding: &'a PreparationBinding,
    pub media_type: &'a str,
    pub bytes: &'a [u8],
}

/// Provider-owned identifier, scoped to the exact configuration and attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparationOperation {
    pub binding: PreparationBinding,
    pub external_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreparationObservation {
    Pending,
    /// A resource exists; this is not yet a quality or readiness certificate.
    Created {
        resource_id: String,
    },
    /// A confirmed failure with no surviving resource or pending operation.
    Failed,
    /// The provider confirmed cancellation and cleanup, not just receipt of STOP.
    Cancelled,
    /// No authoritative conclusion. Never retry CREATE based on this alone.
    Unknown,
}

/// Implementations must authenticate observations and bind them to the
/// operation, not merely return the requested resource identifier.
pub trait PreparationPort: Send + Sync {
    /// Start exactly one operation. An ambiguous error requires reconciliation.
    ///
    /// # Errors
    /// Returns provider errors; retryability alone is not safe CREATE evidence.
    fn start(
        &self,
        input: &PreparationInput<'_>,
        cancellation: &dyn CancellationProbe,
    ) -> Result<PreparationOperation, ProviderError>;

    /// # Errors
    /// Returns an error when the operation cannot be authenticated or queried.
    fn observe(
        &self,
        operation: &PreparationOperation,
    ) -> Result<PreparationObservation, ProviderError>;

    /// # Errors
    /// Returns an error when cancellation cannot be requested or confirmed.
    fn cancel(
        &self,
        operation: &PreparationOperation,
    ) -> Result<PreparationObservation, ProviderError>;

    /// Recover an ambiguous CREATE using the original durable binding.
    /// Must not perform a new CREATE. None does not prove absence.
    ///
    /// # Errors
    /// Returns an error when authoritative lookup is unavailable.
    fn reconcile(
        &self,
        binding: &PreparationBinding,
    ) -> Result<Option<PreparationOperation>, ProviderError>;
}

impl PreparationBinding {
    #[must_use]
    pub fn is_voice(&self) -> bool {
        self.modality == Modality::Voice
    }
}

impl PreparationOperation {
    /// Check exact identity before persisting a returned operation.
    #[must_use]
    pub fn matches(&self, expected: &PreparationBinding) -> bool {
        &self.binding == expected
            && !self.external_id.trim().is_empty()
            && self.external_id.len() <= 512
            && !self.external_id.chars().any(char::is_control)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operation_binding_rejects_foreign_revision_and_empty_id() {
        let binding = PreparationBinding {
            job_id: PreparationJobId::new("job-1").unwrap(),
            persona_id: PersonaId::new("persona-1").unwrap(),
            persona_version: PersonaVersion::new(1).unwrap(),
            modality: Modality::Voice,
            reference_sha256: [1; 32],
            configuration_sha256: [2; 32],
        };
        let mut operation = PreparationOperation {
            binding: binding.clone(),
            external_id: "external-1".into(),
        };
        assert!(operation.matches(&binding));
        operation.binding.persona_version = PersonaVersion::new(2).unwrap();
        assert!(!operation.matches(&binding));
        operation.binding = binding.clone();
        operation.external_id.clear();
        assert!(!operation.matches(&binding));
    }
}
