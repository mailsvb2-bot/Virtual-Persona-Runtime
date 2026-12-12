//! Preparation recovery using the existing canonical workspace and financial ledger.
use super::{Rt1WorkspaceService, required_persona};
use crate::persona_persistence::commit_current_record;
use crate::persona_transaction;
use crate::providers::scoped_preparation_provider;
use vpr_integration::{PreparationObservation, PreparationOperation};

impl Rt1WorkspaceService {
    /// Recover scoped provider operations without a new biometric upload.
    pub(super) fn recover_scoped_preparation(
        &self,
        owner: &str,
        operation: &str,
    ) -> Result<bool, String> {
        let status = {
            let _transaction = persona_transaction::begin_workspace(self.transaction)?;
            let record = required_persona()?;
            let workspace = record
                .workspace
                .iter()
                .chain(
                    record
                        .additional_owner_personas
                        .values()
                        .map(|entry| &entry.workspace),
                )
                .find(|workspace| workspace.owner_id == owner)
                .ok_or("preparation owner missing")?;
            workspace
                .session_budget
                .as_ref()
                .ok_or("RT1_BUDGET_REQUIRED")?
                .require_recoverable_hold(operation)
                .map_err(|_| "preparation reserve unavailable")?;
            workspace
                .preparation
                .find(operation)
                .ok_or("preparation missing")?
        };
        if !status.dispatch_unresolved {
            return Ok(true);
        }
        let provider =
            scoped_preparation_provider(owner, status.reference.kind, &status.reference.sha256)?;
        if status.configuration_sha256 != Some(provider.configuration) {
            return Ok(false);
        }
        let observation =
            self.reconcile_preparation_for_owner(owner, &status, provider.port.as_ref())?;
        let local_operation_prefix = match provider.descriptor.provider.as_str() {
            "minimax-h3-comfyui" => Some("h3"),
            "metrotrance-qwen" | "metrotrance-chatterbox" => Some("local-voice"),
            _ => None,
        };
        if let Some(prefix) = local_operation_prefix
            && let PreparationObservation::Created { resource_id } = &observation
        {
            let _transaction = persona_transaction::begin_workspace(self.transaction)?;
            let mut record = required_persona()?;
            let workspace = record
                .workspace
                .iter_mut()
                .chain(
                    record
                        .additional_owner_personas
                        .values_mut()
                        .map(|entry| &mut entry.workspace),
                )
                .find(|w| w.owner_id == owner)
                .ok_or("portrait owner changed")?;
            let operation = PreparationOperation {
                binding: status.binding(provider.configuration)?,
                external_id: format!("{prefix}:{}", status.job_id),
            };
            // Cancellation or reference replacement may have won the race
            // while the provider observation was outside the transaction.
            // Retain its dispatch fence for the next cleanup reconciliation.
            if workspace
                .preparation
                .find(operation.binding.job_id.as_str())
                .is_none_or(|current| current.state != "validating")
            {
                return Ok(false);
            }
            workspace
                .preparation
                .confirm_local_preview(&operation, resource_id)?;
            commit_current_record(&record)?;
            return Ok(true);
        }
        // A completed external generation can be billed on verified receipt;
        // the external cleanup fence remains in the canonical preparation job.
        Ok(matches!(
            observation,
            PreparationObservation::Cancelled | PreparationObservation::Failed
        ) || (matches!(
            provider.descriptor.provider.as_str(),
            "musetalk-v15" | "elevenlabs"
        ) && status.state != "cancelled"
            && matches!(observation, PreparationObservation::Created { .. })))
    }
}
