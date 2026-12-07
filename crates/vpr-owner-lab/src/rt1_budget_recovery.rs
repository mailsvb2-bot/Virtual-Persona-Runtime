//! Reconcile durable reservations without re-dispatching provider operations.
use super::{Rt1WorkspaceService, load_current_record, persona_transaction};
use vpr_policy::session_budget::ReservationContext;

#[derive(Debug, Default)]
pub struct BudgetRecoveryReport {
    pub settled: usize,
    pub unresolved: usize,
}

impl Rt1WorkspaceService {
    pub(super) fn confirmed_budget_charge(
        &self,
        owner: &str,
        operation: &str,
    ) -> Result<Option<u64>, String> {
        crate::persona_store_lease::require_live_runtime_owner()?;
        let _transaction = persona_transaction::begin_workspace(self.transaction)?;
        let record = super::required_persona()?;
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
            .ok_or("provider owner not found")?;
        workspace
            .session_budget
            .as_ref()
            .ok_or("RT1_BUDGET_REQUIRED")?
            .confirmed_charge(operation)
            .map_err(|_| "RT1_BUDGET_SETTLEMENT_DENIED".into())
    }

    pub(super) fn require_recoverable_budget_hold(
        &self,
        owner: &str,
        operation: &str,
    ) -> Result<(), String> {
        crate::persona_store_lease::require_live_runtime_owner()?;
        let _transaction = persona_transaction::begin_workspace(self.transaction)?;
        let record = super::required_persona()?;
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
            .ok_or("provider owner not found")?;
        workspace
            .session_budget
            .as_ref()
            .ok_or("RT1_BUDGET_REQUIRED")?
            .require_recoverable_hold(operation)
            .map_err(|_| "RT1_BUDGET_RECOVERY_DENIED".into())
    }

    /// Recover exact reservations using a trusted final-receipt verifier.
    /// No provider calls occur while the canonical transaction is held.
    ///
    /// # Errors
    /// Returns storage or settlement conflicts without releasing unknown funds.
    pub fn reconcile_pending_budget(
        &self,
        verify: impl Fn(&str, &str, u64, &ReservationContext) -> Option<u64>,
    ) -> Result<BudgetRecoveryReport, String> {
        crate::persona_store_lease::require_live_runtime_owner()?;
        let (pending, unbound) = {
            let _transaction = persona_transaction::begin_workspace(self.transaction)?;
            let Some(record) = load_current_record()? else {
                return Ok(BudgetRecoveryReport::default());
            };
            let mut pending = Vec::new();
            let mut unbound = 0_usize;
            for workspace in record.workspace.iter().chain(
                record
                    .additional_owner_personas
                    .values()
                    .map(|entry| &entry.workspace),
            ) {
                if let Some(budget) = &workspace.session_budget {
                    unbound = unbound.saturating_add(budget.unbound_pending_count());
                    pending.extend(budget.pending_contexts().map(|(id, maximum, context)| {
                        (
                            budget.settlement_ready(id).unwrap_or(false),
                            workspace.owner_id.clone(),
                            id.to_owned(),
                            maximum,
                            context.clone(),
                        )
                    }));
                }
            }
            (pending, unbound)
        };
        let mut report = BudgetRecoveryReport {
            settled: 0,
            unresolved: unbound,
        };
        for (ready, owner, operation, maximum, context) in pending {
            if ready
                && let Some(amount) = verify(&owner, &operation, maximum, &context)
                && amount <= maximum
            {
                self.settle_provider_charge(&owner, &operation, amount)?;
                report.settled += 1;
            } else {
                report.unresolved += 1;
            }
        }
        Ok(report)
    }
}
