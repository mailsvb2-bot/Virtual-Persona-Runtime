mod evidence;
mod memory_port;
pub use memory_port::prune_owner_dialogue_store;
mod owner_capture;
mod owner_context;
mod persona_file_io;
#[cfg(target_os = "linux")]
mod persona_linux_crypto;
mod persona_persistence;
#[cfg(target_os = "linux")]
pub use persona_persistence::migrate_linux_persona_encryption;
mod persona_store_lease;
mod persona_transaction;
mod provider_credentials;
mod providers;
pub mod rt1_h3;
mod rt1_owner_controller;
mod rt1_owner_enrollment;
mod rt1_owner_provider_profile;
mod rt1_preparation;
mod rt1_reference_assets;
pub use rt1_preparation::PreparationStatus;
mod rt1_remote_media_revocation;
mod rt1_visitor_conversation;
mod rt1_visitor_session;
mod rt1_visitor_session_manager;
pub use rt1_reference_assets::{ReferenceKind, ReferenceSummary};
mod rt1_workspace;
mod rt1_workspace_service;
mod state;
pub use state::native_clip::NativeClipInput;
mod voice_diagnostic;
mod voice_profile;
#[cfg(windows)]
mod windows_secure_store;
#[cfg(windows)]
pub use windows_secure_store::{import_rt1_receipt, load_rt1_receipt};

pub use evidence::{
    LabAvSyncDiagnosticInput, LabAvSyncEvidenceInput, LabAvSyncReference, LabAvSyncTrackIssue,
    LabEvidenceError, LabMediaEvidenceInput, LabMediaEvidenceKind, LabSessionEvidenceRecorder,
    LabSessionEvidenceSnapshot, LabTextAttemptEvidence, LabTextAttemptStatus,
    LabVoiceAttemptEvidence, LabVoiceAttemptStatus, ParticipantRole,
    RT0_OWNER_LAB_MAX_AV_SYNC_SAMPLES, RT0_OWNER_LAB_MAX_MEDIA_EVENTS,
    RT0_OWNER_LAB_MAX_SESSION_ATTEMPTS, RT0_OWNER_LAB_SESSION_EVIDENCE_SCHEMA,
};
pub use memory_port::MemoryContextPort;

pub use owner_capture::{
    OwnerCaptureClaim, OwnerCaptureError, OwnerCaptureQuestion, OwnerCaptureSnapshot,
    Rt0OwnerCapture,
};

pub use owner_context::{ReviewedOwnerClaimSnapshot, ReviewedOwnerContextSnapshot};

pub use persona_persistence::{
    persist_reviewed_capture, restore_reviewed_persona, restore_reviewed_persona_for_visitor,
};
pub use persona_store_lease::acquire_persona_store_lease;
pub use rt1_owner_controller::Rt1OwnerController;
pub use rt1_owner_provider_profile::{
    AppearancePreparationModel, MuseTalkPreparationProfile, OwnerProviderProfile,
};
#[cfg(windows)]
pub use rt1_owner_provider_profile::{
    delete_owner_provider_profile, load_owner_provider_profile, save_owner_provider_profile,
};
pub use rt1_remote_media_revocation::Rt1RemoteMediaRevocation;
pub use rt1_visitor_conversation::{Rt1BrowserDeliveryGuard, Rt1VisitorConversation};
pub use rt1_visitor_session::Rt1VisitorSession;
pub use rt1_visitor_session_manager::VisitorSessionManager;
pub use rt1_workspace_service::{
    BudgetRecoveryReport, PreparationAdmission, Rt1WorkspaceService, VerifiedProviderPricing,
    VerifiedProviderQuote, VisitorOwnerBinding, WorkspaceStatus,
};

pub use provider_credentials::{ProviderCredentialProfile, StoredTtsCredential};
#[cfg(windows)]
pub use provider_credentials::{
    delete_provider_profile, load_provider_profile, save_provider_profile,
};

pub use state::{
    ConversationReadiness, LabClientCommand, LabClientControl, LabClientEvent, LabClientRoute,
    LabError, LabModalityState, LabProviderUsage, LabRealtimeTransport, LabSessionAudience,
    LabSignalBundle, LabStatus, LabTextResult, LabVoiceInput, LabVoicePlaybackRegistry,
    LabVoiceResult, LabVoiceSegment, LabVoiceUsage, OwnerContextState, OwnerLabEngine,
    OwnerLabStartRequest, OwnerLabTurnInput,
};

pub use providers::{ProviderBundle, ProviderDescriptor};
pub use state::browser_audio::{BrowserAudio, synthesize_browser_audio};
pub use voice_diagnostic::event as voice_trace_event;
pub use voice_profile::{VoiceProfile, VoiceProfileStatus};

#[cfg(all(test, windows))]
mod windows_restart_script_tests {
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;

    fn script_path() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../scripts/windows-owner-lab-restart.ps1")
    }

    #[test]
    fn safe_restart_script_parses_in_windows_powershell() {
        let script = script_path();
        let escaped = script.to_string_lossy().replace('\'', "''");
        let command = format!(
            "$tokens=$null; $errors=$null; [System.Management.Automation.Language.Parser]::ParseFile('{escaped}',[ref]$tokens,[ref]$errors) | Out-Null; if($errors.Count -gt 0) {{ $errors | ForEach-Object {{ Write-Error $_.Message }}; exit 1 }}"
        );
        let status = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", &command])
            .status()
            .expect("Windows PowerShell must be available on the Windows RT0 operator path");
        assert!(
            status.success(),
            "Owner Lab restart script must parse cleanly"
        );
    }

    #[test]
    fn restart_script_pins_port_and_egress_for_the_launched_binary() {
        let script = fs::read_to_string(script_path()).expect("restart script must be readable");
        assert!(script.contains("VPR_OWNER_LAB_ALLOW_EGRESS=$egressValue"));
        assert!(script.contains("$egressValue = if ($providerEgress) { 'true' } else { 'false' }"));
        assert!(
            script
                .contains("$launchArgs = if ($providerEgress) { '--allow-egress' } else { $null }")
        );
        assert!(script.contains("$env:VPR_OWNER_LAB_ALLOW_EGRESS = $egressValue"));
        assert!(script.contains("-ExpectedEgress $providerEgress"));
        assert!(script.contains("$bootstrap.egress_enabled -ne $providerEgress"));
        assert!(script.contains("$status.egress_enabled -ne $providerEgress"));
        assert!(script.contains("VPR_OWNER_LAB_PORT=$Port"));
        assert!(script.contains("VPR_OWNER_LAB_RT0_EVIDENCE=$rt0EvidenceValue"));
        assert!(script.contains("--allow-egress"));
        assert!(script.contains("Assert-ExpectedListener"));
        assert!(script.contains("Clear-ProviderEnvironmentOverrides"));
        assert!(script.contains("Remove-Item -Path \"Env:$name\""));
        assert!(script.contains("VPR_DID_API_KEY"));
        assert!(script.contains("VPR_DID_AGENT_ID"));
        assert!(script.contains("VPR_OWNER_LAB_AVATAR_PROVIDER"));
        assert!(script.contains("VPR_LOCAL_AVATAR_ENDPOINT"));
        assert!(script.contains("VPR_LOCAL_AVATAR_API_TOKEN"));
        assert!(script.contains("VPR_OWNER_LAB_STT_API_KEY"));
        assert!(script.contains("VPR_OWNER_LAB_LLM_API_KEY"));
        assert!(script.contains("VPR_OWNER_LAB_RT0_EVIDENCE"));
        assert!(script.contains("bootstrap.rt0_evidence_mode"));
        assert!(script.contains("vpr-provider-credentials.exe"));
        assert!(script.contains("probe-avatar"));
        assert!(script.contains("bootstrap.egress_enabled"));
        assert!(script.contains("status.egress_enabled"));
        assert!(script.contains("Assert-SafeToRestart"));
        assert!(!script.contains("Export-ReviewedPersonaIfPresent"));
        assert!(!script.contains("Restore-ReviewedPersona"));
        assert!(!script.contains("/api/persona/create"));
        assert!(!script.contains("/api/persona/reviewed"));
    }
}
