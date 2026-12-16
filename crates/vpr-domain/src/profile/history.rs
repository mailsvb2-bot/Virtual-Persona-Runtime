use std::error::Error;
use std::fmt::{Display, Formatter};

use crate::{
    ClaimId, ClaimKind, DerivationKind, MAX_OWNER_CLAIM_CHARS, OwnerClaim, SourceKind,
    VerificationState,
};

use super::{ProfileError, validate_captured_claim, validate_restored_claim};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ClaimRevision(u64);

impl ClaimRevision {
    #[must_use]
    pub const fn initial() -> Self {
        Self(1)
    }

    #[must_use]
    pub fn new(value: u64) -> Option<Self> {
        (value > 0).then_some(Self(value))
    }

    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    /// Returns the next canonical claim revision.
    ///
    /// # Errors
    /// Returns `ClaimRevisionExhausted` if the revision cannot advance.
    pub fn next(self) -> Result<Self, ClaimRevisionExhausted> {
        self.0
            .checked_add(1)
            .map(Self)
            .ok_or(ClaimRevisionExhausted)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClaimRevisionExhausted;

impl Display for ClaimRevisionExhausted {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("claim revision exhausted")
    }
}

impl Error for ClaimRevisionExhausted {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnerClaimRevision {
    revision: ClaimRevision,
    claim: OwnerClaim,
    pub(super) hidden: bool,
}

impl OwnerClaimRevision {
    #[must_use]
    pub const fn revision(&self) -> ClaimRevision {
        self.revision
    }

    #[must_use]
    pub const fn claim(&self) -> &OwnerClaim {
        &self.claim
    }

    #[must_use]
    pub const fn is_hidden(&self) -> bool {
        self.hidden
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnerClaimRecord {
    id: ClaimId,
    pub(super) previous_revisions: Vec<OwnerClaimRevision>,
    pub(super) current: OwnerClaimRevision,
}

impl OwnerClaimRecord {
    /// Captures one direct, still-unreviewed owner claim.
    ///
    /// # Errors
    /// Returns `ProfileError` when provenance is not direct owner input or the statement is blank.
    pub fn capture(id: ClaimId, claim: OwnerClaim) -> Result<Self, ProfileError> {
        validate_captured_claim(&claim)?;
        Ok(Self {
            id,
            previous_revisions: Vec::new(),
            current: OwnerClaimRevision {
                revision: ClaimRevision::initial(),
                claim,
                hidden: false,
            },
        })
    }

    #[must_use]
    pub const fn id(&self) -> &ClaimId {
        &self.id
    }

    #[must_use]
    pub const fn current(&self) -> &OwnerClaimRevision {
        &self.current
    }

    #[must_use]
    pub fn previous_revisions(&self) -> &[OwnerClaimRevision] {
        &self.previous_revisions
    }

    #[must_use]
    pub fn is_owner_reviewed(&self) -> bool {
        let claim = self.current.claim();
        claim.source == SourceKind::Owner
            && claim.verification == VerificationState::OwnerVerified
            && claim.derivation == DerivationKind::Direct
    }

    pub fn retained_revisions(&self) -> impl Iterator<Item = &OwnerClaimRevision> {
        self.previous_revisions
            .iter()
            .chain(std::iter::once(&self.current))
    }

    #[must_use]
    pub fn has_complete_history(&self) -> bool {
        self.retained_revisions()
            .next()
            .is_some_and(|revision| revision.revision() == ClaimRevision::initial())
    }

    /// Restores retained claim history without fabricating revisions that are not present.
    ///
    /// A complete history starts at revision 1 with direct unverified owner material. A partial
    /// legacy history may start later, but every retained revision must be contiguous direct owner
    /// material and the current revision must be owner-verified.
    ///
    /// # Errors
    /// Returns `ProfileError` when history is empty, non-contiguous, malformed, or not reviewed.
    pub fn restore_retained_history(
        id: ClaimId,
        revisions: Vec<(u64, OwnerClaim)>,
    ) -> Result<Self, ProfileError> {
        Self::restore_visibility_history(
            id,
            revisions.into_iter().map(|(r, c)| (r, c, false)).collect(),
        )
    }

    /// Restore the same retained history with explicit revision visibility.
    ///
    /// # Errors
    /// Rejects invalid history or hidden unreviewed content.
    pub fn restore_visibility_history(
        id: ClaimId,
        revisions: Vec<(u64, OwnerClaim, bool)>,
    ) -> Result<Self, ProfileError> {
        let mut restored = Vec::with_capacity(revisions.len());
        let mut previous_revision: Option<ClaimRevision> = None;
        let starts_at_initial = revisions
            .first()
            .is_some_and(|(revision, _, _)| *revision == ClaimRevision::initial().get());

        for (index, (revision_number, claim, hidden)) in revisions.into_iter().enumerate() {
            let revision =
                ClaimRevision::new(revision_number).ok_or(ProfileError::InvalidClaimHistory)?;
            if let Some(previous) = previous_revision
                && previous.next()? != revision
            {
                return Err(ProfileError::InvalidClaimHistory);
            }
            validate_restored_claim(&claim, index, starts_at_initial)?;
            previous_revision = Some(revision);
            if hidden && claim.verification != VerificationState::OwnerVerified {
                return Err(ProfileError::InvalidClaimHistory);
            }
            restored.push(OwnerClaimRevision {
                revision,
                claim,
                hidden,
            });
        }

        let current = restored.pop().ok_or(ProfileError::InvalidClaimHistory)?;
        if current.claim.verification != VerificationState::OwnerVerified {
            return Err(ProfileError::InvalidClaimHistory);
        }
        Ok(Self {
            id,
            previous_revisions: restored,
            current,
        })
    }
    /// Records explicit owner approval as a new claim revision.
    ///
    /// # Errors
    /// Returns `ProfileError` when the claim is not direct owner material or revisions are exhausted.
    pub fn approve(&mut self) -> Result<(), ProfileError> {
        if self.current.claim.source != SourceKind::Owner
            || self.current.claim.derivation != DerivationKind::Direct
        {
            return Err(ProfileError::InvalidClaimProvenance);
        }
        if self.current.claim.verification == VerificationState::OwnerVerified {
            return Ok(());
        }
        let mut approved = self.current.claim.clone();
        approved.verification = VerificationState::OwnerVerified;
        self.replace_current(approved)
    }

    /// Records an explicit owner correction as a new owner-verified revision.
    ///
    /// # Errors
    /// Returns `ProfileError` when the corrected statement is blank or revisions are exhausted.
    pub fn correct(
        &mut self,
        statement: impl Into<String>,
        kind: ClaimKind,
    ) -> Result<(), ProfileError> {
        let statement = statement.into();
        if statement.trim().is_empty() {
            return Err(ProfileError::BlankClaimStatement);
        }
        if statement.chars().count() > MAX_OWNER_CLAIM_CHARS {
            return Err(ProfileError::ClaimStatementTooLong);
        }
        let corrected = OwnerClaim {
            statement,
            kind,
            source: SourceKind::Owner,
            verification: VerificationState::OwnerVerified,
            derivation: DerivationKind::Direct,
        };
        self.replace_current(corrected)
    }

    pub(super) fn replace_current(&mut self, claim: OwnerClaim) -> Result<(), ProfileError> {
        let next_revision = self.current.revision.next()?;
        let replacement = OwnerClaimRevision {
            revision: next_revision,
            claim,
            hidden: false,
        };
        let previous = std::mem::replace(&mut self.current, replacement);
        self.previous_revisions.push(previous);
        Ok(())
    }
}
