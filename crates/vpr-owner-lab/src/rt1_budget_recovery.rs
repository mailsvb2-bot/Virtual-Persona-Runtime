//! Reconcile durable reservations without re-dispatching provider operations.
use super::{Rt1WorkspaceService, load_current_record, persona_transaction};
use vpr_policy::session_budget::ReservationContext;

#[derive(Debug, Default)]
pub struct BudgetRecoveryReport {
    pub settled: usize,
    pub unresolved: usize,
}

impl Rt1WorkspaceService {
    /// Record verified avatar STOP in the same canonical owner transaction.
    pub(super) fn confirm_avatar_budget_stop(
        &self,
        owner_id: &str,
        operation: &str,
    ) -> Result<(), String> {
        crate::persona_store_lease::require_live_runtime_owner()?;
        let _transaction = persona_transaction::begin_workspace(self.transaction)?;
        let mut record = super::required_persona()?;
        let workspace = if record
            .workspace
            .as_ref()
            .is_some_and(|w| w.owner_id == owner_id)
        {
            record
                .workspace
                .as_mut()
                .ok_or("provider owner not found")?
        } else {
            &mut record
                .additional_owner_personas
                .get_mut(owner_id)
                .ok_or("provider owner not found")?
                .workspace
        };
        workspace
            .session_budget
            .as_mut()
            .ok_or("RT1_BUDGET_REQUIRED")?
            .confirm_avatar_stop(operation)
            .map_err(|_| "RT1_AVATAR_STOP_RECORD_DENIED".to_owned())?;
        super::commit_current_record(&record)
    }

    pub(super) fn bind_avatar_budget_session(
        &self,
        owner_id: &str,
        operation: &str,
        session_id: &str,
    ) -> Result<(), String> {
        crate::persona_store_lease::require_live_runtime_owner()?;
        let _transaction = persona_transaction::begin_workspace(self.transaction)?;
        let mut record = super::required_persona()?;
        let workspace = if record
            .workspace
            .as_ref()
            .is_some_and(|w| w.owner_id == owner_id)
        {
            record
                .workspace
                .as_mut()
                .ok_or("provider owner not found")?
        } else {
            &mut record
                .additional_owner_personas
                .get_mut(owner_id)
                .ok_or("provider owner not found")?
                .workspace
        };
        workspace
            .session_budget
            .as_mut()
            .ok_or("RT1_BUDGET_REQUIRED")?
            .bind_avatar_session(operation, session_id)
            .map_err(|_| "RT1_AVATAR_SESSION_BIND_DENIED".to_owned())?;
        super::commit_current_record(&record)
    }

    fn record_recovered_worker_stop(
        &self,
        owner_id: &str,
        operation: &str,
        session_id: &str,
    ) -> Result<(), String> {
        crate::persona_store_lease::require_live_runtime_owner()?;
        let _transaction = persona_transaction::begin_workspace(self.transaction)?;
        let mut record = super::required_persona()?;
        let workspace = if record
            .workspace
            .as_ref()
            .is_some_and(|w| w.owner_id == owner_id)
        {
            record
                .workspace
                .as_mut()
                .ok_or("provider owner not found")?
        } else {
            &mut record
                .additional_owner_personas
                .get_mut(owner_id)
                .ok_or("provider owner not found")?
                .workspace
        };
        let budget = workspace
            .session_budget
            .as_mut()
            .ok_or("RT1_BUDGET_REQUIRED")?;
        if let Some(previous) = budget
            .avatar_session_id(operation)
            .map_err(|_| "RT1_AVATAR_SESSION_BIND_DENIED")?
        {
            if previous != session_id {
                return Err("RT1_AVATAR_SESSION_BIND_DENIED".into());
            }
        } else {
            budget
                .bind_avatar_session(operation, session_id)
                .map_err(|_| "RT1_AVATAR_SESSION_BIND_DENIED")?;
        }
        budget
            .confirm_avatar_stop(operation)
            .map_err(|_| "RT1_AVATAR_STOP_RECORD_DENIED")?;
        super::commit_current_record(&record)
    }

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

    // Only the canonical owner's authenticated worker can supply durable
    // dual-track STOP evidence. Active or unknown sessions keep the reserve.
    fn recover_verified_worker_stop(
        &self,
        owner: &str,
        operation: &str,
        after_restart: bool,
        expected_session_id: Option<&str>,
    ) -> Result<bool, String> {
        use std::time::Duration;
        use vpr_provider_local_open_source::operation_client::RemoteOperationClient;

        if operation.len() != 32 || !operation.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Ok(false);
        }
        let credentials = match crate::rt1_owner_provider_profile::profile_for_owner(owner) {
            Ok(Some(profile)) => (profile.worker_endpoint, profile.worker_token),
            Ok(None) => {
                let primary = {
                    let _transaction = persona_transaction::begin_workspace(self.transaction)?;
                    super::required_persona()?
                        .workspace
                        .as_ref()
                        .is_some_and(|workspace| workspace.owner_id == owner)
                };
                if !primary {
                    return Ok(false);
                }
                let (Ok(endpoint), Ok(token)) = (
                    std::env::var("RT1_WORKER_ENDPOINT"),
                    std::env::var("RT1_WORKER_TOKEN"),
                ) else {
                    return Ok(false);
                };
                (endpoint, token)
            }
            Err(_) => return Ok(false),
        };
        let Ok(worker) =
            RemoteOperationClient::new(&credentials.0, &credentials.1, Duration::from_secs(3))
        else {
            return Ok(false);
        };
        let Ok(status) = worker.status(operation) else {
            return Ok(false);
        };
        if status.generation != 1
            || expected_session_id.is_some_and(|id| {
                status
                    .session_id
                    .as_deref()
                    .is_some_and(|actual| actual != id)
            })
        {
            return Ok(false);
        }
        // Only startup, after all old visitor leases were invalidated, may
        // cancel a still-active scoped worker operation. Periodic billing
        // reconciliation must never interrupt a live paid conversation.
        if !after_restart && (status.phase != "stopped" || !status.stop_confirmed) {
            return Ok(false);
        }
        let Ok(receipt_id) = worker.cancel_confirmed(operation, 1) else {
            return Ok(false);
        };
        // A CREATE may have allocated a sender after our status snapshot.
        // The authenticated STOP receipt identifies the exact operation and
        // generation even when the earlier snapshot had no session identity.
        if expected_session_id.is_some_and(|id| id != receipt_id)
            || status
                .session_id
                .as_deref()
                .is_some_and(|id| id != receipt_id)
        {
            return Ok(false);
        }
        self.record_recovered_worker_stop(owner, operation, &receipt_id)?;
        Ok(true)
    }

    // The local H3 worker is configured only for the primary owner. Recovery
    // uses its existing journal and supervisor, never a new financial ledger.
    fn recover_h3_stop(
        &self,
        owner: &str,
        operation: &str,
        session_id: Option<&str>,
    ) -> Result<bool, String> {
        let Some(job_id) = session_id else {
            return Ok(false);
        };
        if job_id.replace('-', "") != operation {
            return Ok(false);
        }
        let primary = {
            let _transaction = persona_transaction::begin_workspace(self.transaction)?;
            super::required_persona()?
                .workspace
                .as_ref()
                .is_some_and(|workspace| workspace.owner_id == owner)
        };
        if !primary {
            return Ok(false);
        }
        if vpr_provider_local_open_source::h3_clip::recover_h3_job_stop(job_id).is_err() {
            return Ok(false);
        }
        self.record_recovered_worker_stop(owner, operation, job_id)?;
        Ok(true)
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
        self.reconcile_budget_inner(verify, false)
    }

    /// Recover scoped workers after old visitor leases have been invalidated.
    /// Call exclusively during startup, before accepting new visitor sessions.
    ///
    /// # Errors
    /// Returns storage or settlement conflicts without releasing unknown funds.
    pub fn reconcile_pending_budget_after_restart(
        &self,
        verify: impl Fn(&str, &str, u64, &ReservationContext) -> Option<u64>,
    ) -> Result<BudgetRecoveryReport, String> {
        self.reconcile_budget_inner(verify, true)
    }

    fn reconcile_budget_inner(
        &self,
        verify: impl Fn(&str, &str, u64, &ReservationContext) -> Option<u64>,
        after_restart: bool,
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
                            budget
                                .avatar_session_id(id)
                                .ok()
                                .flatten()
                                .map(str::to_owned),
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
        for (ready, session_id, owner, operation, maximum, context) in pending {
            let ready = if !ready
                && context.operation_kind == "avatar"
                && context.provider == "rt1-operation-worker"
            {
                let Ok(confirmed) = self.recover_verified_worker_stop(
                    &owner,
                    &operation,
                    after_restart,
                    session_id.as_deref(),
                ) else {
                    eprintln!("RT1 budget STOP recovery failed; reserve retained");
                    report.unresolved += 1;
                    continue;
                };
                confirmed
            } else if !ready
                && after_restart
                && context.operation_kind == "avatar"
                && context.provider == "minimax-h3-comfyui"
                && context.model == "h3-ref2va"
            {
                let Ok(confirmed) =
                    self.recover_h3_stop(&owner, &operation, session_id.as_deref())
                else {
                    eprintln!("H3 STOP recovery failed; reserve retained");
                    report.unresolved += 1;
                    continue;
                };
                confirmed
            } else {
                ready
            };
            if ready
                && let Some(amount) = verify(&owner, &operation, maximum, &context)
                && amount <= maximum
            {
                if self
                    .settle_provider_charge(&owner, &operation, amount)
                    .is_ok()
                {
                    report.settled += 1;
                } else {
                    eprintln!("RT1 budget settlement failed; reserve retained");
                    report.unresolved += 1;
                }
            } else {
                report.unresolved += 1;
            }
        }
        Ok(report)
    }
}
