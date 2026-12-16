use std::error::Error;
use std::fmt::{Display, Formatter};

use crate::{
    ClaimId, ClaimKind, ConstitutionBoundary, DerivationKind, MAX_OWNER_CLAIM_CHARS, OwnerClaim,
    PersonaIdentity, PersonaVersionExhausted, SourceKind, VerificationState,
};

mod history;
pub use history::{ClaimRevision, ClaimRevisionExhausted, OwnerClaimRecord, OwnerClaimRevision};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PersonaCaptureState {
    Draft,
    Captured,
    Reviewed,
}

#[derive(Debug, PartialEq, Eq)]
pub struct PersonaProfile {
    identity: PersonaIdentity,
    constitution: ConstitutionBoundary,
    capture_state: PersonaCaptureState,
    claims: Vec<OwnerClaimRecord>,
}

impl PersonaProfile {
    #[must_use]
    pub const fn new(identity: PersonaIdentity, constitution: ConstitutionBoundary) -> Self {
        Self {
            identity,
            constitution,
            capture_state: PersonaCaptureState::Draft,
            claims: Vec::new(),
        }
    }

    #[must_use]
    pub const fn identity(&self) -> &PersonaIdentity {
        &self.identity
    }

    #[must_use]
    pub const fn constitution(&self) -> ConstitutionBoundary {
        self.constitution
    }

    #[must_use]
    pub const fn capture_state(&self) -> PersonaCaptureState {
        self.capture_state
    }

    #[must_use]
    pub fn claims(&self) -> &[OwnerClaimRecord] {
        &self.claims
    }

    #[must_use]
    pub fn claim(&self, id: &ClaimId) -> Option<&OwnerClaimRecord> {
        self.claims.iter().find(|record| record.id() == id)
    }

    /// Restores a reviewed profile from validated retained claim histories.
    ///
    /// This constructor never replays or fabricates missing revisions. Partial legacy histories
    /// remain explicitly partial inside their `OwnerClaimRecord`.
    ///
    /// # Errors
    /// Returns `ProfileError` when the profile version cannot represent a reviewed profile, claims
    /// are empty or duplicated, or any current claim is not direct owner-verified material.
    pub fn restore_reviewed(
        identity: PersonaIdentity,
        constitution: ConstitutionBoundary,
        claims: Vec<OwnerClaimRecord>,
    ) -> Result<Self, ProfileError> {
        if identity.version().get() < 2 {
            return Err(ProfileError::InvalidReviewedProfileVersion);
        }
        if claims.is_empty() {
            return Err(ProfileError::EmptyCapture);
        }
        if claims.iter().any(|record| !record.is_owner_reviewed()) {
            return Err(ProfileError::ClaimsNotReviewed);
        }
        for (index, record) in claims.iter().enumerate() {
            if claims[..index]
                .iter()
                .any(|existing| existing.id() == record.id())
            {
                return Err(ProfileError::DuplicateClaimId);
            }
        }
        Ok(Self {
            identity,
            constitution,
            capture_state: PersonaCaptureState::Reviewed,
            claims,
        })
    }
    /// Appends one captured claim before capture is finalized.
    ///
    /// # Errors
    /// Returns `ProfileError` for invalid state or duplicate claim identity.
    pub fn add_captured_claim(&mut self, record: OwnerClaimRecord) -> Result<(), ProfileError> {
        self.require_state(PersonaCaptureState::Draft)?;
        if self.claim(record.id()).is_some() {
            return Err(ProfileError::DuplicateClaimId);
        }
        self.claims.push(record);
        Ok(())
    }

    /// Marks the guided capture as complete without silently verifying its claims.
    ///
    /// # Errors
    /// Returns `ProfileError` if capture is empty or the profile is not a draft.
    pub fn mark_capture_complete(&mut self) -> Result<(), ProfileError> {
        self.require_state(PersonaCaptureState::Draft)?;
        if self.claims.is_empty() {
            return Err(ProfileError::EmptyCapture);
        }
        self.capture_state = PersonaCaptureState::Captured;
        Ok(())
    }

    /// Records explicit owner approval of one captured claim.
    ///
    /// # Errors
    /// Returns `ProfileError` when review is unavailable or the claim does not exist.
    pub fn approve_claim(&mut self, id: &ClaimId) -> Result<(), ProfileError> {
        self.require_state(PersonaCaptureState::Captured)?;
        let record = self.claim_mut(id).ok_or(ProfileError::ClaimNotFound)?;
        record.approve()
    }

    /// Records an owner correction while preserving prior claim revisions.
    ///
    /// # Errors
    /// Returns `ProfileError` for an invalid state, missing claim, blank correction, or exhausted version.
    pub fn correct_claim(
        &mut self,
        id: &ClaimId,
        statement: impl Into<String>,
        kind: ClaimKind,
    ) -> Result<(), ProfileError> {
        if !matches!(
            self.capture_state,
            PersonaCaptureState::Captured | PersonaCaptureState::Reviewed
        ) {
            return Err(ProfileError::InvalidCaptureState);
        }
        let was_reviewed = self.capture_state == PersonaCaptureState::Reviewed;
        let next_version = if was_reviewed {
            Some(self.identity.version().next()?)
        } else {
            None
        };
        let record = self.claim_mut(id).ok_or(ProfileError::ClaimNotFound)?;
        record.correct(statement, kind)?;
        if let Some(version) = next_version {
            self.identity.apply_version(version);
        }
        Ok(())
    }

    /// Corrects one claim and lets the caller atomically commit the resulting profile.
    ///
    /// Only the touched current revision, its prior history length, and previous `PersonaVersion`
    /// are retained for rollback; history is never cloned. The canonical `PersonaProfile` itself
    /// remains non-cloneable. If the commit callback fails, the exact claim revision history and
    /// `PersonaVersion` are restored before the error returns.
    ///
    /// # Errors
    /// Returns a correction error when the mutation is invalid, or the caller's commit error after
    /// restoring the exact pre-correction domain state.
    pub fn correct_claim_transactional<E>(
        &mut self,
        id: &ClaimId,
        statement: impl Into<String>,
        kind: ClaimKind,
        commit: impl FnOnce(&Self) -> Result<(), E>,
    ) -> Result<(), TransactionalCorrectionError<E>> {
        let record_index = self
            .claims
            .iter()
            .position(|record| record.id() == id)
            .ok_or(TransactionalCorrectionError::Correction(
                ProfileError::ClaimNotFound,
            ))?;
        let previous_current = self.claims[record_index].current.clone();
        let previous_history_len = self.claims[record_index].previous_revisions.len();
        let previous_version = self.identity.version();

        self.correct_claim(id, statement, kind)
            .map_err(TransactionalCorrectionError::Correction)?;

        if let Err(error) = commit(self) {
            let record = &mut self.claims[record_index];
            record.current = previous_current;
            record.previous_revisions.truncate(previous_history_len);
            self.identity.apply_version(previous_version);
            return Err(TransactionalCorrectionError::Commit(error));
        }
        Ok(())
    }

    /// Append explicitly confirmed owner material to an already reviewed Persona.
    /// The original capture and approval remain separate retained revisions.
    ///
    /// # Errors
    /// Rejects invalid material, duplicate IDs, exhausted versions or failed persistence.
    pub fn add_reviewed_claim_transactional<E>(
        &mut self,
        id: ClaimId,
        statement: String,
        kind: ClaimKind,
        commit: impl FnOnce(&Self) -> Result<(), E>,
    ) -> Result<(), TransactionalCorrectionError<E>> {
        let prepare = || {
            self.require_state(PersonaCaptureState::Reviewed)?;
            if self.claim(&id).is_some() {
                return Err(ProfileError::DuplicateClaimId);
            }
            let version = self.identity.version().next()?;
            let mut record = OwnerClaimRecord::capture(
                id,
                OwnerClaim {
                    statement,
                    kind,
                    source: SourceKind::Owner,
                    verification: VerificationState::Unverified,
                    derivation: DerivationKind::Direct,
                },
            )?;
            record.approve()?;
            Ok((version, record))
        };
        let (version, record) = prepare().map_err(TransactionalCorrectionError::Correction)?;
        let previous = self.identity.version();
        self.claims.push(record);
        self.identity.apply_version(version);
        if let Err(error) = commit(self) {
            self.claims.pop();
            self.identity.apply_version(previous);
            return Err(TransactionalCorrectionError::Commit(error));
        }
        Ok(())
    }

    /// Hide or erase a reviewed claim in the same versioned transaction.
    ///
    /// # Errors
    /// Rejects missing claims, invalid state, deletion of the last retained
    /// claim, exhausted revisions, or failed persistence.
    pub fn change_claim_visibility_transactional<E>(
        &mut self,
        id: &ClaimId,
        delete: bool,
        commit: impl FnOnce(&Self) -> Result<(), E>,
    ) -> Result<(), TransactionalCorrectionError<E>> {
        let deny = TransactionalCorrectionError::Correction;
        self.require_state(PersonaCaptureState::Reviewed)
            .map_err(deny)?;
        let index = self
            .claims
            .iter()
            .position(|record| record.id() == id)
            .ok_or(deny(ProfileError::ClaimNotFound))?;
        let previous = self.identity.version();
        let version = previous.next().map_err(|error| deny(error.into()))?;
        if delete {
            if self.claims.len() == 1 {
                return Err(deny(ProfileError::EmptyCapture));
            }
            let removed = self.claims.remove(index);
            self.identity.apply_version(version);
            if let Err(error) = commit(self) {
                self.claims.insert(index, removed);
                self.identity.apply_version(previous);
                return Err(TransactionalCorrectionError::Commit(error));
            }
        } else {
            let record = &mut self.claims[index];
            if record.current().is_hidden() {
                return Err(deny(ProfileError::InvalidCaptureState));
            }
            let claim = record.current().claim().clone();
            let old = record.current.clone();
            record.replace_current(claim).map_err(deny)?;
            record.current.hidden = true;
            self.identity.apply_version(version);
            if let Err(error) = commit(self) {
                let record = &mut self.claims[index];
                record.current = old;
                record.previous_revisions.pop();
                self.identity.apply_version(previous);
                return Err(TransactionalCorrectionError::Commit(error));
            }
        }
        Ok(())
    }

    /// Approves the initial reviewed identity/attribution boundary and advances Persona version.
    ///
    /// # Errors
    /// Returns `ProfileError` unless every captured claim is explicitly owner-reviewed.
    pub fn approve_initial_review(&mut self) -> Result<(), ProfileError> {
        self.require_state(PersonaCaptureState::Captured)?;
        if !self.claims.iter().all(OwnerClaimRecord::is_owner_reviewed) {
            return Err(ProfileError::ClaimsNotReviewed);
        }
        let next_version = self.identity.version().next()?;
        self.identity.apply_version(next_version);
        self.capture_state = PersonaCaptureState::Reviewed;
        Ok(())
    }

    fn claim_mut(&mut self, id: &ClaimId) -> Option<&mut OwnerClaimRecord> {
        self.claims.iter_mut().find(|record| record.id() == id)
    }

    fn require_state(&self, expected: PersonaCaptureState) -> Result<(), ProfileError> {
        if self.capture_state != expected {
            return Err(ProfileError::InvalidCaptureState);
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum TransactionalCorrectionError<E> {
    Correction(ProfileError),
    Commit(E),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileError {
    InvalidClaimProvenance,
    BlankClaimStatement,
    ClaimStatementTooLong,
    DuplicateClaimId,
    EmptyCapture,
    ClaimNotFound,
    ClaimsNotReviewed,
    InvalidCaptureState,
    InvalidClaimHistory,
    InvalidReviewedProfileVersion,
    ClaimRevisionExhausted,
    PersonaVersionExhausted,
}

impl Display for ProfileError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::InvalidClaimProvenance => "captured claim must be direct owner material",
            Self::BlankClaimStatement => "owner claim statement must not be blank",
            Self::ClaimStatementTooLong => "owner claim statement exceeds the canonical size limit",
            Self::DuplicateClaimId => "claim identity already exists in this persona",
            Self::EmptyCapture => "guided capture cannot be completed without claims",
            Self::ClaimNotFound => "claim was not found in this persona",
            Self::ClaimsNotReviewed => "all captured claims must be explicitly owner-reviewed",
            Self::InvalidCaptureState => "operation is not allowed in the current capture state",
            Self::InvalidClaimHistory => "retained claim history is invalid",
            Self::InvalidReviewedProfileVersion => "reviewed persona version is invalid",
            Self::ClaimRevisionExhausted => "claim revision exhausted",
            Self::PersonaVersionExhausted => "persona version exhausted",
        })
    }
}

impl Error for ProfileError {}

impl From<ClaimRevisionExhausted> for ProfileError {
    fn from(_: ClaimRevisionExhausted) -> Self {
        Self::ClaimRevisionExhausted
    }
}

impl From<PersonaVersionExhausted> for ProfileError {
    fn from(_: PersonaVersionExhausted) -> Self {
        Self::PersonaVersionExhausted
    }
}

fn validate_restored_claim(
    claim: &OwnerClaim,
    index: usize,
    starts_at_initial: bool,
) -> Result<(), ProfileError> {
    if claim.statement.trim().is_empty()
        || claim.statement.chars().count() > MAX_OWNER_CLAIM_CHARS
        || claim.source != SourceKind::Owner
        || claim.derivation != DerivationKind::Direct
    {
        return Err(ProfileError::InvalidClaimHistory);
    }
    let expected_verification = if starts_at_initial && index == 0 {
        VerificationState::Unverified
    } else {
        VerificationState::OwnerVerified
    };
    if claim.verification != expected_verification {
        return Err(ProfileError::InvalidClaimHistory);
    }
    Ok(())
}
fn validate_captured_claim(claim: &OwnerClaim) -> Result<(), ProfileError> {
    if claim.statement.trim().is_empty() {
        return Err(ProfileError::BlankClaimStatement);
    }
    if claim.statement.chars().count() > MAX_OWNER_CLAIM_CHARS {
        return Err(ProfileError::ClaimStatementTooLong);
    }
    if claim.source != SourceKind::Owner
        || claim.verification != VerificationState::Unverified
        || claim.derivation != DerivationKind::Direct
    {
        return Err(ProfileError::InvalidClaimProvenance);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
