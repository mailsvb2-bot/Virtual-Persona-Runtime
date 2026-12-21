import { publishBootstrap } from "./bootstrap-context.js";
import { downloadSessionEvidence } from "./evidence-export.js";
import { authorizedSpeakText, replayTextFrom, resumeSentences, resumeWordOffset, suggestedResumeSentence } from "./interrupted-answer.js";
import { mountOwnerCapture } from "./owner-capture.js";
import { providerEventStillCurrent } from "./provider-event-fence.js";
import { awaitBrowserVoiceReceipt, PlaybackAwareCommandScheduler, resumeBrowserVoice } from "./voice-command-scheduler.js";
import { createRuntimeAudioContext, ensureRuntimeAudioContext, createRuntimeAudioWorkletNode, createRuntimeMediaStream, createRuntimePeerConnection, mediaRuntime, requestVideoFrame, runtimeFetch, runtimeMediaDevices, setMediaSrcObject, } from "./media-runtime.js";
import { SessionRuntimeState, } from "./session-runtime-state.js";
const LIVEKIT_CLIENT_URL = "/vendor/livekit-client.umd.js";
let liveKitLoader = null;
const loadLiveKitSdk = async () => {
    const injectedSdk = mediaRuntime()?.liveKitSdk;
    if (injectedSdk)
        return injectedSdk;
    const existing = window.LivekitClient;
    if (existing)
        return existing;
    liveKitLoader ??= new Promise((resolve, reject) => {
        const script = document.createElement("script");
        script.src = LIVEKIT_CLIENT_URL;
        script.async = true;
        script.onload = () => {
            const sdk = window.LivekitClient;
            if (sdk)
                resolve(sdk);
            else
                reject(new Error("LIVEKIT_CLIENT_UNAVAILABLE"));
        };
        script.onerror = () => reject(new Error("LIVEKIT_CLIENT_LOAD_FAILED"));
        document.head.append(script);
    });
    return liveKitLoader;
};
const byId = (id) => {
    const element = document.getElementById(id);
    if (!element)
        throw new Error(`missing element ${id}`);
    return element;
};
const video = byId("avatar");
const avatarAudio = byId("avatar-audio");
const stage = document.querySelector(".stage");
const personaPanel = byId("persona-panel");
const audienceSelect = byId("session-audience");
const visitorOption = audienceSelect.querySelector('option[value="visitor"]');
const consent = byId("consent");
const message = byId("message");
const connectButton = byId("connect");
const textConnectButton = byId("connect-text");
let localTextSession = false;
let localVoiceSession = false;
let browserPlaybackContext = null;
let browserPlaybackSource = null;
let browserPlaybackDetach = null;
const voiceConnectButton = byId("connect-voice");
const audioUnlockButton = byId("audio-unlock");
const speakButton = byId("speak");
const interruptButton = byId("interrupt");
const resumeAnswerRow = byId("resume-answer-row");
const resumeAnswerButton = byId("resume-answer");
const resumeAnswerFrom = byId("resume-answer-from");
const resumeAnswerCursor = byId("resume-answer-cursor");
const revokeButton = byId("revoke");
const closeButton = byId("close");
const voiceButton = byId("voice");
const microphoneSelect = byId("microphone-device");
const microphoneRefreshButton = byId("microphone-refresh");
const microphoneLevel = byId("microphone-level");
const microphoneLevelText = byId("microphone-level-text");
const statusNode = byId("status");
const evidenceNode = byId("evidence");
const metricStt = byId("metric-stt");
const metricLlm = byId("metric-llm");
const metricLlmFirst = byId("metric-llm-first");
const metricServerTotal = byId("metric-server-total");
const metricBackendComplete = byId("metric-backend-complete");
const metricClientDelivery = byId("metric-client-delivery");
const metricProviderAudioDelay = byId("metric-provider-audio-delay");
const metricTextFirst = byId("metric-text-first");
const metricFirstAudio = byId("metric-first-audio");
const metricVideoReady = byId("metric-video-ready");
const metricAvSync = byId("metric-av-sync");
const metricPlayback = byId("metric-playback");
const metricCost = byId("metric-cost");
const readinessText = byId("readiness-text");
const readinessVoice = byId("readiness-voice");
const readinessVideo = byId("readiness-video");
let csrfToken = "";
let egressEnabled = false;
let rt0EvidenceMode = false;
let rt0PlaybackPending = false;
let providerPlaybackInFlight = false;
const sessionState = new SessionRuntimeState();
let ownerCaptureReviewed = false;
const workflowState = byId("workflow-state");
const workflowNext = byId("workflow-next");
const workflowNextHint = byId("workflow-next-hint");
const rt1LocalEntry = byId("rt1-local-entry");
const rt1LocalEntryHint = byId("rt1-local-entry-hint");
let rt1LocalExperimentEnabled = false;
const workflowSteps = ["workflow-create", "workflow-prepare", "workflow-preview", "workflow-revoke"]
    .map((id) => byId(id));
let workflowBackendKnown = false;
let workflowPreviewVersion = null;
let workflowPreparationVisited = false;
let workflowObservedPersonaVersion = null;
const renderOwnerWorkflow = () => {
    const backend = sessionState.backend;
    const reviewed = ownerCaptureReviewed;
    const rt1EntryVisible = rt1LocalExperimentEnabled && reviewed;
    rt1LocalEntry.hidden = !rt1EntryVisible;
    rt1LocalEntryHint.hidden = !rt1EntryVisible;
    const session = backend.session_state;
    const active = session === "active";
    if (workflowObservedPersonaVersion !== backend.persona_version) {
        workflowObservedPersonaVersion = backend.persona_version;
        workflowPreparationVisited = false;
    }
    if (workflowPreviewVersion !== backend.persona_version) {
        workflowPreviewVersion = null;
    }
    if (reviewed && active) {
        workflowPreviewVersion = backend.persona_version;
    }
    const closed = session === "closed" || session === "revoked";
    const currentPreview = reviewed && workflowPreviewVersion === backend.persona_version;
    const mediaReady = reviewed && backend.modality_readiness.voice === "ready"
        && backend.modality_readiness.video === "ready";
    const steps = [
        reviewed,
        mediaReady,
        currentPreview && (active || closed),
        currentPreview && closed,
    ];
    workflowSteps.forEach((node, index) => {
        node.dataset.state = steps[index] ? "complete" : "pending";
        node.setAttribute("aria-current", !steps[index] && steps.slice(0, index).every(Boolean) ? "step" : "false");
    });
    const target = !reviewed ? "persona-panel"
        : !steps[1] && !steps[2] && !workflowPreparationVisited ? "readiness-heading"
            : !steps[2] ? "session-audience"
                : active ? "revoke"
                    : "session-audience";
    workflowNext.dataset.target = target;
    workflowNext.disabled = !workflowBackendKnown;
    workflowState.textContent = !workflowBackendKnown ? "Получение состояния…"
        : !reviewed ? "Ожидает проверки владельцем"
            : active ? "Локальная сессия активна"
                : closed && currentPreview ? "Сессия завершена или отозвана"
                    : "Persona подтверждена · доступен локальный preview";
    workflowNextHint.textContent = !reviewed
        ? "Создайте Persona и подтвердите каждое утверждение."
        : !steps[1] ? "Проверьте готовность модальностей ниже. Ни одна reference-загрузка сама по себе не публикует Persona."
            : active ? "После проверки отзовите доступ либо закройте сессию."
                : "Выберите владельца или посетителя, подтвердите согласие и подключите аватар. Публичной ссылки нет.";
};
workflowNext.addEventListener("click", () => {
    const target = document.getElementById(workflowNext.dataset.target ?? "persona-panel");
    target?.scrollIntoView({ behavior: "smooth", block: "start" });
    target?.focus({ preventScroll: true });
    if (target?.id === "readiness-heading") {
        workflowPreparationVisited = true;
        renderOwnerWorkflow();
    }
});
let bootstrapComplete = false;
let microphoneDeviceListenerInstalled = false;
let microphoneSwitchGeneration = 0;
let microphoneStarting = false;
let statusSyncTail = Promise.resolve();
let peer = null;
let liveKitRoom = null;
let liveKitAudioTrack = null;
let liveKitVideoTrack = null;
let providerDataChannel = null;
let activeClientControl = null;
let answerSubmitted = false;
let pendingIce = [];
let capabilities = new Set();
let micStream = null;
let audioContext = null;
let micSource = null;
let micWorklet = null;
let micRequestSequence = null;
let micSessionSequence = null;
let micSamplesSent = 0;
let voiceDeliveryGeneration = 0;
let micPendingPcm = new Uint8Array(0);
let micChunkTail = Promise.resolve();
let micUploadFailure = null;
let recording = false;
let bufferedMicrophone = null;
let recordingTimer = null;
let textRequestInFlight = false;
let voiceRequestInFlight = false;
let interruptOperation = null;
let manualInterruptActionInFlight = false;
let evidenceSessionSequence = 0;
let greetingRequestedSequence = 0;
let greetingPlaybackPending = false;
let audioUnlockRequired = false;
let audioUnlockInFlight = false;
const SESSION_EGRESS_FENCE_CHANNEL = "vpr.owner-lab.session-egress-fence.v1";
const sessionEgressFence = typeof BroadcastChannel === "undefined"
    ? null : new BroadcastChannel(SESSION_EGRESS_FENCE_CHANNEL);
let locallyFencedSessionSequence = 0;
let observedBackendSessionSequence = 0;
let nextTextRequestSequence = 0;
let nextVoiceRequestSequence = 0;
let connectEvidenceStartedAt = 0;
let connectJourneyStartedAt = 0;
let videoEvidencePosted = false;
let videoTrackReceivedEvidencePosted = false;
let videoAttachedEvidencePosted = false;
let reconnectStartedAt = null;
let connectionEvidenceTail = Promise.resolve();
let connectionEvidenceFailure = null;
let remoteMediaStream = null;
let remoteEvidenceAudioContext = null;
let remoteAudioSource = null;
let remoteAudioAnalyser = null;
let remoteSilentGain = null;
let remoteEvidenceFrame = null;
let baselineRms = 0.002;
let activeVoiceEvidence = null;
let resumeSourceRequest = null;
const authorizedDeliveredParts = new Map();
let completedAuthorizedReply = null;
let interruptedAnswerSentences = [];
let resumeFromIndex = 0;
let resumeCursorEdited = false;
let resumedSpeechStartedAt = null;
let resumeRequestInFlight = false;
const RESUME_BUTTON_IDLE_LABEL = "Продолжить ответ";
let interruptEvidenceWatch = null;
let avSyncCollectionPending = false;
let pendingAvSyncEvidence = null;
const MAX_VOICE_SAMPLES = 480_000;
const VOICE_UPLOAD_CHUNK_BYTES = 3_200;
const AUTO_STOP_MILLIS = 29_500;
const MICROPHONE_STORAGE_KEY = "vpr.owner-lab.microphone-device-id";
const AV_SYNC_RTP_REFERENCE = "web_rtc_estimated_playout_timestamp";
const AV_SYNC_MEDIA_ELEMENT_REFERENCE = "html_media_element_current_time";
const AV_SYNC_SAMPLE_COUNT = 3;
const AV_SYNC_SAMPLE_INTERVAL_MILLIS = 100;
const AV_SYNC_MAX_ATTEMPTS = 50;
const UNCONFIRMED_PLAYBACK_SILENCE_RECOVERY_MILLIS = 3_000;
const clearInterruptedAnswer = () => {
    resumeSourceRequest = null;
    authorizedDeliveredParts.clear();
    completedAuthorizedReply = null;
    interruptedAnswerSentences = [];
    resumeFromIndex = 0;
    resumeCursorEdited = false;
    resumeAnswerCursor.value = "";
    resumedSpeechStartedAt = null;
    resumeAnswerFrom.replaceChildren();
    resumeAnswerRow.hidden = true;
    resumeAnswerButton.disabled = true;
};
const offerInterruptedAnswer = (sentences, elapsedMillis, offset = 0) => {
    if (sentences.length === 0 || offset >= sentences.length)
        return;
    interruptedAnswerSentences = sentences;
    resumeAnswerFrom.replaceChildren();
    sentences.forEach((sentence, index) => {
        const preview = sentence.length > 110 ? `${sentence.slice(0, 107)}…` : sentence;
        resumeAnswerFrom.add(new Option(`${index + 1}. ${preview}`, String(index)));
    });
    resumeFromIndex = Math.min(sentences.length - 1, offset + suggestedResumeSentence(sentences.slice(offset), elapsedMillis));
    resumeAnswerFrom.value = String(resumeFromIndex);
    resumeAnswerCursor.value = sentences.join(" ");
    const guessedPosition = Math.min(Math.max(0, resumeAnswerCursor.value.length - 1), Math.max(0, Math.round(elapsedMillis / 1000 * 11 - 10)));
    const guessedOffset = resumeWordOffset(resumeAnswerCursor.value, guessedPosition) ?? 0;
    const utf16Cursor = Array.from(resumeAnswerCursor.value).slice(0, guessedOffset).join("").length;
    resumeAnswerCursor.setSelectionRange(utf16Cursor, utf16Cursor);
    resumeCursorEdited = guessedOffset > 0;
    resumeAnswerRow.hidden = false;
    resumeAnswerButton.disabled = false;
};
const setStatus = (text, state = "idle") => {
    statusNode.textContent = text;
    statusNode.dataset.state = state;
};
const formatMillis = (value) => value === null || value === undefined ? "—" : `${Math.round(value)} мс`;
const isSessionEvidenceSnapshot = (value) => {
    if (typeof value !== "object" || value === null)
        return false;
    const candidate = value;
    return typeof candidate.schema_version === "string"
        && candidate.schema_version.startsWith("rt0-owner-lab-session-evidence-")
        && Array.isArray(candidate.text_attempts)
        && Array.isArray(candidate.voice_attempts)
        && Array.isArray(candidate.media_events)
        && Array.isArray(candidate.av_sync_samples)
        && Array.isArray(candidate.av_sync_diagnostics);
};
const lastCompleted = (items) => [...items].reverse().find((item) => item.status === "completed");
const lastMediaEvent = (events, kind, requestSequence) => [...events].reverse().find((event) => event.kind === kind
    && (requestSequence === undefined || event.request_sequence === requestSequence));
const sumKnownCost = (usages, key) => {
    const values = usages
        .map((usage) => usage?.[key] ?? null)
        .filter((value) => value !== null && Number.isFinite(value));
    return values.length === 0 ? null : values.reduce((sum, value) => sum + value, 0);
};
const resetTelemetry = () => {
    metricStt.textContent = "—";
    metricLlm.textContent = "—";
    metricLlmFirst.textContent = "—";
    metricServerTotal.textContent = "—";
    metricBackendComplete.textContent = "—";
    metricClientDelivery.textContent = "—";
    metricProviderAudioDelay.textContent = "—";
    metricTextFirst.textContent = "—";
    metricFirstAudio.textContent = "—";
    metricVideoReady.textContent = "—";
    metricAvSync.textContent = "—";
    metricPlayback.textContent = "—";
    metricCost.textContent = "нет измеренных данных";
};
const renderTelemetry = (snapshot) => {
    const voice = lastCompleted(snapshot.voice_attempts);
    const text = lastCompleted(snapshot.text_attempts);
    metricStt.textContent = formatMillis(voice?.stt_millis);
    metricLlm.textContent = formatMillis(voice?.llm_millis);
    metricLlmFirst.textContent = formatMillis(voice?.llm_first_meaningful_millis);
    metricServerTotal.textContent = formatMillis(voice?.server_total_millis ?? text?.server_total_millis);
    metricTextFirst.textContent = formatMillis(text?.first_meaningful_response_millis);
    const firstAudio = voice
        ? lastMediaEvent(snapshot.media_events, "audio_started", voice.request_sequence)
        : lastMediaEvent(snapshot.media_events, "audio_started");
    const backendComplete = voice
        ? lastMediaEvent(snapshot.media_events, "backend_complete_received", voice.request_sequence)
        : undefined;
    const clientDelivery = voice
        ? lastMediaEvent(snapshot.media_events, "client_delivery_sent", voice.request_sequence)
        : undefined;
    metricBackendComplete.textContent = formatMillis(backendComplete?.elapsed_millis);
    metricClientDelivery.textContent = formatMillis(clientDelivery?.elapsed_millis);
    metricProviderAudioDelay.textContent =
        firstAudio && clientDelivery
            ? formatMillis(Math.max(0, firstAudio.elapsed_millis - clientDelivery.elapsed_millis))
            : "—";
    metricFirstAudio.textContent = formatMillis(firstAudio?.elapsed_millis);
    metricVideoReady.textContent = formatMillis(lastMediaEvent(snapshot.media_events, "video_ready")?.elapsed_millis);
    const avSamples = voice
        ? snapshot.av_sync_samples.filter((sample) => sample.request_sequence === voice.request_sequence)
        : snapshot.av_sync_samples;
    const avDiagnostic = voice
        ? snapshot.av_sync_diagnostics.find((item) => item.request_sequence === voice.request_sequence)
        : undefined;
    if (snapshot.av_sync_proven && avSamples.length > 0) {
        const maxOffset = Math.max(...avSamples.map((sample) => sample.absolute_offset_millis));
        metricAvSync.textContent = `${maxOffset} мс · ${avSamples.length} изм.`;
    }
    else if (avDiagnostic) {
        const audioIssue = avDiagnostic.audio_issue ?? "ok";
        const videoIssue = avDiagnostic.video_issue ?? "ok";
        metricAvSync.textContent =
            `не доказан · audio=${audioIssue}, video=${videoIssue}, ${avDiagnostic.attempts} попыток`;
    }
    else {
        metricAvSync.textContent = voice ? "ещё не доказан" : "—";
    }
    metricPlayback.textContent = snapshot.canonical_playback_proven
        ? "подтверждён"
        : voice && snapshot.media_events.some((event) => event.request_sequence === voice.request_sequence && event.kind === "playback_recovery_triggered") ? "конец слышимого звука обнаружен; подтверждения D-ID нет" : voice ? "ожидание" : "—";
    const usages = [
        ...snapshot.text_attempts.map((attempt) => attempt.llm_usage),
        ...snapshot.voice_attempts.flatMap((attempt) => [attempt.stt_usage, attempt.llm_usage]),
    ];
    const estimated = sumKnownCost(usages, "estimated_cost_microunits");
    const charged = sumKnownCost(usages, "provider_charge_microunits");
    const parts = [];
    if (estimated !== null)
        parts.push(`оценка: ${estimated} μunits`);
    if (charged !== null)
        parts.push(`провайдер: ${charged} μunits`);
    metricCost.textContent = parts.length > 0
        ? parts.join(" · ")
        : "провайдер не сообщил стоимость";
};
const showEvidence = (value) => {
    evidenceNode.textContent = JSON.stringify(value, null, 2);
    if (isSessionEvidenceSnapshot(value))
        renderTelemetry(value);
};
const api = async (path, body, signal) => {
    const init = body === undefined
        ? { method: "GET", credentials: "same-origin", cache: "no-store" }
        : {
            method: "POST",
            headers: {
                "Content-Type": "application/json",
                "X-VPR-CSRF": csrfToken,
            },
            body: JSON.stringify(body),
            credentials: "same-origin",
            cache: "no-store",
        };
    const response = await runtimeFetch(path, signal ? { ...init, signal } : init);
    const payload = await response.json();
    if (!response.ok) {
        const code = payload.code ?? `HTTP_${response.status}`;
        throw new Error(code);
    }
    return payload;
};
const apiEvidenceJson = async (path, body, requestSequence, sessionSequence = evidenceSessionSequence) => {
    const response = await runtimeFetch(path, {
        method: "POST",
        headers: {
            "Content-Type": "application/json",
            "X-VPR-CSRF": csrfToken,
            "X-VPR-Evidence-Request": String(requestSequence),
            "X-VPR-Session-Sequence": String(sessionSequence),
        },
        body: JSON.stringify(body),
        credentials: "same-origin",
        cache: "no-store",
    });
    const payload = await response.json();
    if (!response.ok) {
        const code = payload.code ?? `HTTP_${response.status}`;
        throw new Error(code);
    }
    return payload;
};
const apiBinary = async (path, body, requestSequence, sessionSequence = evidenceSessionSequence) => {
    const response = await runtimeFetch(path, {
        method: "POST",
        headers: {
            "Content-Type": "application/octet-stream",
            "X-VPR-CSRF": csrfToken,
            "X-VPR-Evidence-Request": String(requestSequence),
            "X-VPR-Session-Sequence": String(sessionSequence),
        },
        body,
        credentials: "same-origin",
        cache: "no-store",
    });
    const payload = await response.json();
    if (!response.ok) {
        const code = payload.code ?? `HTTP_${response.status}`;
        throw new Error(code);
    }
    return payload;
};
const waitForVoiceEvents = async (requestSequence, sessionSequence, onSegment) => {
    let finalResult = null;
    while (true) {
        const batch = await api("/api/voice/events", {
            request_sequence: requestSequence,
            session_sequence: sessionSequence,
        });
        for (const event of batch.events) {
            if (event.kind === "segment") {
                onSegment(event.segment);
            }
            else if (event.kind === "complete") {
                finalResult = event.result;
            }
            else {
                if (event.diagnostic === "STT_NO_FINAL_TRANSCRIPT") {
                    throw new Error("STT_NO_FINAL_TRANSCRIPT: Распознавание завершилось без текста. Проверьте микрофон, говорите 2–3 секунды отчётливо и завершите запись.");
                }
                throw new Error(event.code === "INVALID_INPUT"
                    ? "INVALID_INPUT: голосовой фрагмент пустой, слишком короткий или неверного формата; попробуйте записать вопрос ещё раз."
                    : event.code);
            }
        }
        if (batch.terminal) {
            if (!finalResult)
                throw new Error("VOICE_STREAM_INCOMPLETE");
            return finalResult;
        }
    }
};
const refreshSessionEvidence = async () => {
    if (evidenceSessionSequence === 0)
        return;
    try {
        showEvidence(await api("/api/evidence/session"));
    }
    catch {
    }
};
const recordMediaEvidence = async (kind, elapsedMillis, requestSequence = null) => {
    if (evidenceSessionSequence === 0)
        return;
    await api("/api/evidence/media", {
        session_sequence: evidenceSessionSequence,
        request_sequence: requestSequence,
        kind,
        elapsed_millis: Math.max(0, Math.round(elapsedMillis)),
    });
};
const postMediaEvidence = async (kind, elapsedMillis, requestSequence = null) => {
    await recordMediaEvidence(kind, elapsedMillis, requestSequence);
    await refreshSessionEvidence();
};
const queueConnectionMediaEvidence = (kind, elapsedMillis) => {
    connectionEvidenceTail = connectionEvidenceTail.then(async () => {
        try {
            await recordMediaEvidence(kind, elapsedMillis);
        }
        catch (error) {
            connectionEvidenceFailure ??= error instanceof Error
                ? error
                : new Error("CONNECTION_EVIDENCE_WRITE_FAILED");
        }
    });
};
const flushConnectionMediaEvidence = async () => {
    while (true) {
        const observedTail = connectionEvidenceTail;
        await observedTail;
        if (observedTail === connectionEvidenceTail)
            break;
    }
    if (connectionEvidenceFailure)
        throw connectionEvidenceFailure;
};
const tryFlushConnectionMediaEvidence = async () => {
    try {
        await flushConnectionMediaEvidence();
        return null;
    }
    catch (error) {
        return error instanceof Error ? error : new Error("CONNECTION_EVIDENCE_FLUSH_FAILED");
    }
};
const selectPlayoutTimestamp = (stats, expectedKind, previousPackets) => {
    const packetCounts = new Map();
    if (!stats) {
        return {
            timestamp: null,
            packetCounts,
            issue: "stats_unavailable",
            diagnostic: `${expectedKind}: stats unavailable`,
        };
    }
    let inboundForKind = 0;
    let excludedRtx = 0;
    let missingTimestamp = 0;
    let missingSenderReportMapping = 0;
    const candidates = [];
    stats.forEach((raw, key) => {
        const stat = raw;
        if (stat.type !== "inbound-rtp")
            return;
        const kind = stat.kind ?? stat.mediaType;
        if (kind !== undefined && kind !== expectedKind)
            return;
        inboundForKind += 1;
        const packetsReceived = stat.packetsReceived;
        if (packetsReceived === undefined || !Number.isFinite(packetsReceived) || packetsReceived <= 0) {
            return;
        }
        if (stat.codecId) {
            const codec = stats.get(stat.codecId);
            if (codec?.mimeType?.toLowerCase().endsWith("/rtx")) {
                excludedRtx += 1;
                return;
            }
        }
        const id = String(key);
        packetCounts.set(id, packetsReceived);
        if (!Number.isFinite(stat.estimatedPlayoutTimestamp)) {
            missingTimestamp += 1;
            const remote = stat.remoteId
                ? stats.get(stat.remoteId)
                : undefined;
            if (!remote
                || remote.type !== "remote-outbound-rtp"
                || !Number.isFinite(remote.remoteTimestamp)) {
                missingSenderReportMapping += 1;
            }
            return;
        }
        candidates.push({
            id,
            timestamp: stat.estimatedPlayoutTimestamp,
            packetsReceived,
        });
    });
    if (candidates.length === 1) {
        const only = candidates[0];
        const previous = previousPackets?.get(only.id);
        if (previousPackets !== null && (previous === undefined || only.packetsReceived <= previous)) {
            return {
                timestamp: null,
                packetCounts,
                issue: "no_unique_active_stream",
                diagnostic: `${expectedKind}: sole RTP stream not advancing`,
            };
        }
        return {
            timestamp: only.timestamp,
            packetCounts,
            issue: null,
            diagnostic: `${expectedKind}: one advancing RTP timestamp candidate`,
        };
    }
    if (candidates.length > 1 && previousPackets) {
        const advancing = candidates.filter((candidate) => {
            const previous = previousPackets.get(candidate.id);
            return previous !== undefined && candidate.packetsReceived > previous;
        });
        if (advancing.length === 1) {
            return {
                timestamp: advancing[0]?.timestamp ?? null,
                packetCounts,
                issue: null,
                diagnostic: `${expectedKind}: selected sole advancing RTP stream`,
            };
        }
        if (advancing.length > 1) {
            return {
                timestamp: null,
                packetCounts,
                issue: "no_unique_active_stream",
                diagnostic: `${expectedKind}: ${advancing.length} advancing RTP streams`,
            };
        }
    }
    if (candidates.length === 0) {
        const issue = missingTimestamp > 0
            ? missingSenderReportMapping === missingTimestamp
                ? "sender_report_timing_unavailable"
                : "timestamp_unavailable"
            : "stats_unavailable";
        return {
            timestamp: null,
            packetCounts,
            issue,
            diagnostic: `${expectedKind}: inbound=${inboundForKind}, timestamp-missing=${missingTimestamp}, sender-report-timing-missing=${missingSenderReportMapping}, rtx=${excludedRtx}`,
        };
    }
    return {
        timestamp: null,
        packetCounts,
        issue: previousPackets ? "no_unique_active_stream" : "ambiguous_streams",
        diagnostic: `${expectedKind}: ${candidates.length} RTP timestamp candidates awaiting unique activity`,
    };
};
const requireAdvancingPlayoutClock = (selected, previouslyAccepted, kind) => {
    if (selected.timestamp === null || previouslyAccepted === null || selected.timestamp > previouslyAccepted) {
        return selected;
    }
    return {
        ...selected,
        timestamp: null,
        issue: "no_unique_active_stream",
        diagnostic: `${kind}: RTP packets advanced but estimated playout clock stalled or reset`,
    };
};
const mediaElementAvSyncFallback = (diagnostic, audioIssue, videoIssue) => {
    if (rt0EvidenceMode) {
        return {
            offsetMillis: null,
            reference: null,
            diagnostic: `${diagnostic}; strict-rt0=rtp-playout-timestamp-only`,
            audioIssue,
            videoIssue,
        };
    }
    const audioTime = avatarAudio.currentTime;
    const videoTime = video.currentTime;
    if (Number.isFinite(audioTime)
        && Number.isFinite(videoTime)
        && audioTime > 0
        && videoTime > 0) {
        return {
            offsetMillis: Math.round(Math.abs(audioTime - videoTime) * 1_000),
            reference: AV_SYNC_MEDIA_ELEMENT_REFERENCE,
            diagnostic: `${diagnostic}; fallback=media-element-current-time`,
            audioIssue: null,
            videoIssue: null,
        };
    }
    return {
        offsetMillis: null,
        reference: null,
        diagnostic: `${diagnostic}; media-element-current-time unavailable`,
        audioIssue,
        videoIssue,
    };
};
const readLiveKitTrackPlayout = async (track, kind, previousPackets) => {
    const methods = [];
    const sdkReport = track?.getRTCStatsReport;
    const receiver = track?.receiver;
    if (sdkReport && track)
        methods.push(() => sdkReport.call(track));
    if (receiver)
        methods.push(() => receiver.getStats());
    let best = selectPlayoutTimestamp(undefined, kind, previousPackets);
    for (const method of methods) {
        try {
            const candidate = selectPlayoutTimestamp(await method(), kind, previousPackets);
            if (candidate.timestamp !== null)
                return candidate;
            if (candidate.issue !== "stats_unavailable")
                best = candidate;
        }
        catch { }
    }
    return best;
};
const readAvSyncOffsetMillis = async (state) => {
    const currentPeer = peer;
    let audioSelection;
    let videoSelection;
    audioSelection = selectPlayoutTimestamp(undefined, "audio", state.audioPackets);
    videoSelection = selectPlayoutTimestamp(undefined, "video", state.videoPackets);
    if (currentPeer) {
        try {
            const stats = await currentPeer.getStats();
            audioSelection = selectPlayoutTimestamp(stats, "audio", state.audioPackets);
            videoSelection = selectPlayoutTimestamp(stats, "video", state.videoPackets);
        }
        catch {
        }
    }
    if (audioSelection.timestamp === null || videoSelection.timestamp === null) {
        const [audio, videoStats] = await Promise.all([
            readLiveKitTrackPlayout(liveKitAudioTrack, "audio", state.audioPackets),
            readLiveKitTrackPlayout(liveKitVideoTrack, "video", state.videoPackets),
        ]);
        if (audioSelection.timestamp === null
            && (audio.timestamp !== null || audioSelection.issue === "stats_unavailable")) {
            audioSelection = audio;
        }
        if (videoSelection.timestamp === null
            && (videoStats.timestamp !== null || videoSelection.issue === "stats_unavailable")) {
            videoSelection = videoStats;
        }
    }
    audioSelection = requireAdvancingPlayoutClock(audioSelection, state.lastAudioPlayoutTimestamp, "audio");
    videoSelection = requireAdvancingPlayoutClock(videoSelection, state.lastVideoPlayoutTimestamp, "video");
    state.audioPackets = audioSelection.packetCounts;
    state.videoPackets = videoSelection.packetCounts;
    if (audioSelection.timestamp !== null)
        state.lastAudioPlayoutTimestamp = audioSelection.timestamp;
    if (videoSelection.timestamp !== null)
        state.lastVideoPlayoutTimestamp = videoSelection.timestamp;
    if (audioSelection.timestamp === null || videoSelection.timestamp === null) {
        return mediaElementAvSyncFallback(`${audioSelection.diagnostic}; ${videoSelection.diagnostic}`, audioSelection.issue, videoSelection.issue);
    }
    return {
        offsetMillis: Math.round(Math.abs(audioSelection.timestamp - videoSelection.timestamp)),
        reference: AV_SYNC_RTP_REFERENCE,
        diagnostic: "audio/video playout timestamps available",
        audioIssue: null,
        videoIssue: null,
    };
};
const collectAvSyncEvidence = async (requestSequence) => {
    const collectingSessionSequence = evidenceSessionSequence;
    const isActiveRequest = () => evidenceSessionSequence === collectingSessionSequence
        && activeVoiceEvidence?.requestSequence === requestSequence
        && !activeVoiceEvidence.interrupted;
    let sampleSequence = 1;
    let attempts = 0;
    const readState = {
        audioPackets: null,
        videoPackets: null,
        lastAudioPlayoutTimestamp: null,
        lastVideoPlayoutTimestamp: null,
    };
    let lastAudioIssue = "stats_unavailable";
    let lastVideoIssue = "stats_unavailable";
    while (sampleSequence <= AV_SYNC_SAMPLE_COUNT && attempts < AV_SYNC_MAX_ATTEMPTS) {
        if (!isActiveRequest())
            return;
        attempts += 1;
        let reading;
        try {
            reading = await readAvSyncOffsetMillis(readState);
        }
        catch {
            lastAudioIssue = "stats_unavailable";
            lastVideoIssue = "stats_unavailable";
            break;
        }
        if (!isActiveRequest())
            return;
        if (reading.audioIssue !== null)
            lastAudioIssue = reading.audioIssue;
        if (reading.videoIssue !== null)
            lastVideoIssue = reading.videoIssue;
        if (reading.offsetMillis !== null && reading.reference !== null) {
            await api("/api/evidence/av-sync", {
                session_sequence: collectingSessionSequence,
                request_sequence: requestSequence,
                sample_sequence: sampleSequence,
                reference: reading.reference,
                absolute_offset_millis: reading.offsetMillis,
            });
            sampleSequence += 1;
        }
        if (sampleSequence <= AV_SYNC_SAMPLE_COUNT && attempts < AV_SYNC_MAX_ATTEMPTS) {
            await new Promise((resolve) => window.setTimeout(resolve, AV_SYNC_SAMPLE_INTERVAL_MILLIS));
        }
    }
    if (!isActiveRequest())
        return;
    if (sampleSequence <= AV_SYNC_SAMPLE_COUNT) {
        await api("/api/evidence/av-sync-diagnostic", {
            session_sequence: collectingSessionSequence,
            request_sequence: requestSequence,
            attempts,
            audio_issue: lastAudioIssue,
            video_issue: lastVideoIssue,
        });
    }
    await refreshSessionEvidence();
};
const ensureAvSyncEvidence = (voice) => {
    if (!voice.audioStarted || voice.audioStartedElapsed === null || voice.interrupted)
        return null;
    if (!voice.avSyncEvidence) {
        avSyncCollectionPending = true;
        updateControls();
        const collection = collectAvSyncEvidence(voice.requestSequence).finally(() => {
            if (pendingAvSyncEvidence === collection) {
                pendingAvSyncEvidence = null;
                avSyncCollectionPending = false;
                updateControls();
            }
        });
        pendingAvSyncEvidence = collection;
        voice.avSyncEvidence = collection;
    }
    return voice.avSyncEvidence;
};
const ensurePlaybackCompletionEvidence = (voice) => {
    if (!voice.providerPlaybackDone || !voice.audioStarted || voice.interrupted)
        return null;
    if (!voice.playbackCompletionEvidence) {
        voice.playbackCompletionEvidence = (async () => {
            if (voice.audioStartedEvidence)
                await voice.audioStartedEvidence;
            await postMediaEvidence("playback_completed", performance.now() - voice.startedAt, voice.requestSequence);
            await refreshSessionEvidence();
        })();
    }
    return voice.playbackCompletionEvidence;
};
const rms = (samples) => {
    let sum = 0;
    for (const sample of samples)
        sum += sample * sample;
    return Math.sqrt(sum / Math.max(1, samples.length));
};
const stopRemoteEvidence = () => {
    if (remoteEvidenceFrame !== null)
        cancelAnimationFrame(remoteEvidenceFrame);
    remoteEvidenceFrame = null;
    remoteAudioSource?.disconnect();
    remoteAudioAnalyser?.disconnect();
    remoteSilentGain?.disconnect();
    void remoteEvidenceAudioContext?.close();
    remoteAudioSource = null;
    remoteAudioAnalyser = null;
    remoteSilentGain = null;
    remoteEvidenceAudioContext = null;
    remoteMediaStream = null;
    activeVoiceEvidence = null;
    interruptEvidenceWatch = null;
    baselineRms = 0.002;
};
const setLocalAudioMuted = (muted) => {
    avatarAudio.muted = muted;
    video.muted = muted;
};
const monitorRemoteAudio = () => {
    const analyser = remoteAudioAnalyser;
    if (!analyser)
        return;
    const samples = new Float32Array(analyser.fftSize);
    const tick = () => {
        const current = remoteAudioAnalyser;
        if (!current)
            return;
        current.getFloatTimeDomainData(samples);
        const level = rms(samples);
        if (!activeVoiceEvidence)
            baselineRms = baselineRms * 0.95 + level * 0.05;
        const voice = activeVoiceEvidence;
        const speechThreshold = Math.max(0.015, baselineRms * 3 + 0.003);
        if (voice && level > speechThreshold) {
            const now = performance.now();
            if (voice.lastAudioTickAt !== null) {
                voice.audibleDurationMillis += Math.min(100, Math.max(0, now - voice.lastAudioTickAt));
            }
            voice.lastAudioTickAt = now;
            voice.speaking = true;
            voice.silentFrames = 0;
            voice.playbackSilenceStartedAt = null;
            if (!voice.audioStarted) {
                voice.audioStarted = true;
                voice.audioStartedElapsed = performance.now() - voice.startedAt;
                const audioStartedEvidence = postMediaEvidence("audio_started", voice.audioStartedElapsed, voice.requestSequence).then(async () => {
                    await syncStatus().catch(() => undefined);
                    const avSyncEvidence = ensureAvSyncEvidence(voice);
                    if (avSyncEvidence)
                        void avSyncEvidence.catch(() => undefined);
                });
                voice.audioStartedEvidence = audioStartedEvidence;
                void audioStartedEvidence
                    .then(() => {
                    const completion = ensurePlaybackCompletionEvidence(voice);
                    if (completion)
                        void completion.catch(() => undefined);
                })
                    .catch(() => undefined);
            }
        }
        else if (voice?.speaking) {
            voice.lastAudioTickAt = null;
            voice.silentFrames += 1;
            if (voice.silentFrames >= 6) {
                voice.speaking = false;
                voice.playbackSilenceStartedAt = performance.now();
            }
        }
        if (voice
            && rt0EvidenceMode
            && rt0PlaybackPending
            && voice.responseComplete
            && voice.audioStarted
            && !voice.providerPlaybackDone
            && !voice.interrupted
            && !voice.speaking
            && voice.playbackSilenceStartedAt !== null
            && !voice.playbackRecoveryTriggered
            && !avatarAudio.muted && !video.muted
            && voice.audibleDurationMillis >= 500
            && performance.now() - voice.playbackSilenceStartedAt
                >= UNCONFIRMED_PLAYBACK_SILENCE_RECOVERY_MILLIS) {
            voice.playbackRecoveryTriggered = true;
            void postMediaEvidence("browser_audio_tail_observed", performance.now() - voice.startedAt, voice.requestSequence).catch(() => undefined);
            void postMediaEvidence("playback_recovery_triggered", performance.now() - voice.startedAt, voice.requestSequence).catch(() => undefined);
            const recoveringSession = evidenceSessionSequence;
            const recoveringRequest = voice.requestSequence;
            void interruptAvatar(false).then((recovered) => {
                if (recovered && evidenceSessionSequence === recoveringSession
                    && activeVoiceEvidence?.requestSequence === recoveringRequest) {
                    setStatus("Ответ прозвучал. Следующий вопрос доступен; D-ID playback ACK отсутствует.", "ready");
                    updateControls();
                }
            });
        }
        if (interruptEvidenceWatch) {
            const silenceThreshold = Math.max(0.008, baselineRms * 1.8 + 0.002);
            interruptEvidenceWatch.silentFrames = level < silenceThreshold
                ? interruptEvidenceWatch.silentFrames + 1
                : 0;
            if (interruptEvidenceWatch.silentFrames >= 4) {
                const watch = interruptEvidenceWatch;
                interruptEvidenceWatch = null;
                void postMediaEvidence("interruption_stopped", performance.now() - watch.startedAt, watch.requestSequence).catch(() => undefined);
            }
        }
        remoteEvidenceFrame = requestAnimationFrame(tick);
    };
    remoteEvidenceFrame = requestAnimationFrame(tick);
};
const attachRemoteAudioEvidence = async (track) => {
    if (!remoteEvidenceAudioContext)
        remoteEvidenceAudioContext = createRuntimeAudioContext();
    await remoteEvidenceAudioContext.resume();
    remoteAudioSource?.disconnect();
    remoteAudioAnalyser?.disconnect();
    remoteSilentGain?.disconnect();
    remoteAudioSource = remoteEvidenceAudioContext.createMediaStreamSource(createRuntimeMediaStream([track]));
    remoteAudioAnalyser = remoteEvidenceAudioContext.createAnalyser();
    remoteAudioAnalyser.fftSize = 256;
    remoteSilentGain = remoteEvidenceAudioContext.createGain();
    remoteSilentGain.gain.value = 0;
    remoteAudioSource.connect(remoteAudioAnalyser);
    remoteAudioAnalyser.connect(remoteSilentGain);
    remoteSilentGain.connect(remoteEvidenceAudioContext.destination);
    if (remoteEvidenceFrame === null)
        monitorRemoteAudio();
};
const greetAfterFirstVideoFrame = async () => {
    const sequence = evidenceSessionSequence;
    if (!videoEvidencePosted || !sessionState.realtime.control
        || audioUnlockRequired
        || sessionState.backend.greeting_available !== true
        || sessionState.backend.session_state !== "active" || sequence <= 0
        || greetingRequestedSequence === sequence || textRequestInFlight
        || voiceRequestInFlight || recording)
        return;
    greetingRequestedSequence = sequence;
    greetingPlaybackPending = true;
    const generation = voiceDeliveryGeneration;
    providerPlaybackInFlight = true;
    if (rt0EvidenceMode)
        rt0PlaybackPending = true;
    updateControls();
    try {
        const result = await api("/api/avatar/greeting", {
            expected_session_sequence: sequence,
        });
        if (result.client_command !== null)
            throw new Error("GREETING_MUST_USE_PRIVATE_PCM");
        if (generation !== voiceDeliveryGeneration || evidenceSessionSequence !== sequence
            || sessionState.backend.session_state !== "active")
            return;
        setStatus("Аватар приветствует вас", "ready");
    }
    catch {
        if (generation !== voiceDeliveryGeneration || evidenceSessionSequence !== sequence)
            return;
        const stopped = await confirmCanonicalStop()
            .then(() => true, () => false);
        providerPlaybackInFlight = false;
        greetingPlaybackPending = false;
        rt0PlaybackPending = false;
        if (!stopped) {
            broadcastSessionEgressFence();
            closePeerTransport();
            await api("/api/session/revoke", sessionEndRequest()).catch(() => undefined);
            await syncStatus().catch(() => undefined);
            setStatus("Приветствие: STOP Echo не подтверждён, сессия отозвана", "error");
        }
        else {
            setStatus("Сессия подключена, приветствие недоступно", "idle");
        }
        updateControls();
    }
};
const recordFirstVideoFrame = () => {
    if (videoEvidencePosted || connectEvidenceStartedAt === 0)
        return;
    videoEvidencePosted = true;
    const now = performance.now();
    queueConnectionMediaEvidence("video_ready", now - connectEvidenceStartedAt);
    if (connectJourneyStartedAt > 0) {
        queueConnectionMediaEvidence("end_to_end_video_ready", now - connectJourneyStartedAt);
    }
    const expectedSequence = evidenceSessionSequence;
    void connectionEvidenceTail
        .then(() => syncStatus())
        .then(() => {
        if (expectedSequence === evidenceSessionSequence) {
            return greetAfterFirstVideoFrame();
        }
        return undefined;
    })
        .catch(() => undefined);
};
const modalityLabel = (state) => {
    switch (state) {
        case "ready": return "Готов";
        case "preparing": return "Подготовка…";
        case "failed": return "Ошибка подготовки";
        default: return "Не готов";
    }
};
const renderModalityReadiness = (readiness) => {
    const entries = [
        [readinessText, readiness.text],
        [readinessVoice, readiness.voice],
        [readinessVideo, readiness.video],
    ];
    entries.forEach(([node, state]) => {
        node.textContent = modalityLabel(state);
        node.dataset.state = state;
    });
};
let resolveInitialOwnerStatus;
export const initialOwnerStatus = new Promise((resolve) => {
    resolveInitialOwnerStatus = resolve;
});
export const syncStatus = () => {
    const run = statusSyncTail
        .catch(() => undefined)
        .then(async () => {
        const status = await api("/api/status");
        sessionState.applyBackend(status);
        workflowBackendKnown = true;
        renderOwnerWorkflow();
        if (status.session_state === "active" && evidenceSessionSequence === 0) {
            const snapshot = await runtimeFetch("/api/evidence/session", {
                method: "GET", credentials: "same-origin", cache: "no-store",
            }).then(async (response) => response.ok
                ? await response.json()
                : null).catch(() => null);
            observedBackendSessionSequence = snapshot
                && typeof snapshot.session_sequence === "number"
                && Number.isSafeInteger(snapshot.session_sequence)
                && snapshot.session_sequence > 0
                ? snapshot.session_sequence : 0;
        }
        if (evidenceSessionSequence > 0 && ["revoked", "closed"].includes(status.session_state)
            && locallyFencedSessionSequence !== evidenceSessionSequence) {
            broadcastSessionEgressFence();
            closePeerTransport();
        }
        renderModalityReadiness(status.modality_readiness);
        updateControls();
        showEvidence(status);
        return status;
    });
    statusSyncTail = run.then(() => undefined, () => undefined);
    return run;
};
const postIce = async (candidate) => {
    await api("/api/avatar/ice", {
        candidate: candidate.candidate ?? null,
        sdp_mid: candidate.sdpMid ?? null,
        sdp_mline_index: candidate.sdpMLineIndex ?? null,
    });
};
const flushIce = async () => {
    const queued = pendingIce;
    pendingIce = [];
    for (const candidate of queued)
        await postIce(candidate);
};
const backendSessionPresent = () => !["none", "closed"].includes(sessionState.backend.session_state);
const selectedAudience = () => sessionState.backend.session_audience ?? audienceSelect.value;
const updateAudienceMode = () => {
    personaPanel.hidden = selectedAudience() === "visitor";
};
const serverEchoStopAvailable = () => sessionState.backend.session_state === "active"
    && sessionState.realtime.control
    && activeClientControl?.interrupt === false
    && activeClientControl?.text_input === false;
const updateControls = () => {
    const transportReady = sessionState.realtime.control && sessionState.backend.session_state === "active";
    const textReady = sessionState.backend.conversation_readiness !== "none";
    const voiceReady = sessionState.backend.conversation_readiness === "text_and_voice";
    const playbackReady = activeClientControl?.interrupt_requires_playback_id
        ? sessionState.playbackId !== null
        : true;
    const clientInterruptReady = transportReady
        && activeClientControl?.interrupt === true
        && playbackReady
        && providerPlaybackInFlight;
    const strictPlaybackBlocked = rt0EvidenceMode && rt0PlaybackPending;
    const textSessionReady = localTextSession && sessionState.backend.session_state === "active"
        && locallyFencedSessionSequence !== evidenceSessionSequence;
    speakButton.disabled = bufferedMicrophone !== null || !(transportReady || textSessionReady) || !textReady || textRequestInFlight || voiceRequestInFlight || strictPlaybackBlocked || audioUnlockRequired;
    const protectedServerStopReady = transportReady && serverEchoStopAvailable();
    interruptButton.disabled = manualInterruptActionInFlight || interruptOperation !== null
        || (!voiceRequestInFlight && !clientInterruptReady && !protectedServerStopReady && !(localVoiceSession && voiceCommandScheduler.hasPendingPlayback));
    resumeAnswerButton.disabled = resumeAnswerRow.hidden || !transportReady
        || voiceRequestInFlight || textRequestInFlight || recording || !liveKitRoom
        || resumeRequestInFlight;
    voiceButton.disabled = bufferedMicrophone !== null || microphoneStarting || (recording
        ? false
        : !(transportReady || (localVoiceSession && textSessionReady)) || !voiceReady || textRequestInFlight || voiceRequestInFlight
            || (strictPlaybackBlocked && !greetingPlaybackPending) || audioUnlockRequired);
    voiceButton.textContent = recording ? "Остановить и отправить" : "Начать говорить";
    revokeButton.disabled = !backendSessionPresent()
        || (sessionState.backend.session_state === "revoked" && !sessionState.backend.avatar_open);
    closeButton.disabled = !backendSessionPresent()
        || (rt0EvidenceMode && avSyncCollectionPending);
    connectButton.disabled = !egressEnabled || backendSessionPresent() || !ownerCaptureReviewed;
    textConnectButton.disabled = !(egressEnabled || sessionState.backend.text_egress === "permitted")
        || backendSessionPresent() || !ownerCaptureReviewed || rt0EvidenceMode || !textReady
        || audienceSelect.value !== "owner";
    voiceConnectButton.disabled = textConnectButton.disabled || !voiceReady;
    renderOwnerWorkflow();
    audioUnlockButton.hidden = !transportReady || !audioUnlockRequired;
    audioUnlockButton.disabled = audioUnlockInFlight;
    audienceSelect.disabled = backendSessionPresent();
    if (visitorOption)
        visitorOption.disabled = !ownerCaptureReviewed;
    updateAudienceMode();
};
const requireManualAudioUnlock = () => {
    if (sessionState.backend.session_state !== "active" || evidenceSessionSequence <= 0
        || locallyFencedSessionSequence === evidenceSessionSequence)
        return;
    audioUnlockRequired = true;
    setStatus("Браузер не разрешил воспроизведение. Нажмите «Включить звук аватара», затем начнётся приветствие.", "error");
    updateControls();
};
const unlockAudioPlayback = async () => {
    if (audioUnlockInFlight || !audioUnlockRequired
        || sessionState.backend.session_state !== "active"
        || !sessionState.realtime.control
        || locallyFencedSessionSequence === evidenceSessionSequence)
        return;
    audioUnlockInFlight = true;
    const sequence = evidenceSessionSequence;
    const room = liveKitRoom;
    updateControls();
    try {
        const audioStart = room?.startAudio?.();
        const element = room ? avatarAudio : video;
        const playResult = (element.srcObject || element.readyState >= HTMLMediaElement.HAVE_CURRENT_DATA)
            ? element.play().then(() => true, () => false)
            : null;
        if (!audioStart && !playResult)
            throw new Error("AUDIO_TRACK_NOT_READY");
        if (audioStart) {
            await audioStart;
            if (playResult)
                void playResult.then((playing) => {
                    if (!playing && evidenceSessionSequence === sequence)
                        requireManualAudioUnlock();
                });
        }
        else if (!await playResult) {
            throw new Error("AUDIO_PLAYBACK_DENIED");
        }
        if (evidenceSessionSequence !== sequence || sessionState.backend.session_state !== "active"
            || locallyFencedSessionSequence === sequence)
            return;
        if (room?.canPlaybackAudio === false)
            throw new Error("AUDIO_PLAYBACK_STILL_BLOCKED");
        audioUnlockRequired = false;
        setStatus("Звук разрешён браузером. Ожидаю фактическое аудио и синхронизацию аватара.", "ready");
        await greetAfterFirstVideoFrame();
    }
    catch (error) {
        if (evidenceSessionSequence === sequence && sessionState.backend.session_state === "active") {
            audioUnlockRequired = true;
            setStatus(`Звук не включён: ${error instanceof Error ? error.message : "AUDIO_PLAYBACK_DENIED"}`, "error");
        }
    }
    finally {
        audioUnlockInFlight = false;
        updateControls();
    }
};
const ownerCapture = mountOwnerCapture({
    api,
    onStateChange: (state) => {
        ownerCaptureReviewed = state.reviewed;
        renderOwnerWorkflow();
        updateControls();
        if (bootstrapComplete) {
            void syncStatus().catch(() => undefined);
        }
    },
});
const handleProviderClientEvent = (raw) => {
    if (!raw)
        return;
    const receivingVoice = activeVoiceEvidence;
    const receivingSessionSequence = evidenceSessionSequence;
    void api("/api/avatar/client-event", { message: raw })
        .then(async (normalized) => {
        if (!providerEventStillCurrent(receivingVoice, activeVoiceEvidence, receivingSessionSequence, evidenceSessionSequence, locallyFencedSessionSequence))
            return;
        if (normalized?.kind === "playback_started") {
            sessionState.setPlaybackId(normalized.playback_id);
            providerPlaybackInFlight = true;
        }
        else if (normalized?.kind === "playback_done") {
            const voice = activeVoiceEvidence;
            sessionState.setPlaybackId(null);
            voiceCommandScheduler.playbackDone();
            if (voice) {
                voice.providerPlaybackDoneCount += 1;
                const completion = maybeFinalizeProviderPlayback(voice);
                syncRt0PlaybackPending(voice);
                providerPlaybackInFlight = !voice.interrupted && !voice.providerPlaybackDone;
                updateControls();
                await completion;
            }
            else {
                providerPlaybackInFlight = voiceCommandScheduler.hasPendingPlayback;
                if (rt0EvidenceMode)
                    rt0PlaybackPending = false;
            }
        }
        else if (normalized) {
            const voice = activeVoiceEvidence;
            if (voice && !voice.providerEventKindsPosted.has(normalized.kind)) {
                const kind = {
                    video_generation_started: "provider_video_generation_started",
                    video_generation_done: "provider_video_generation_done",
                    video_generation_failed: "provider_video_generation_failed",
                    informational: "provider_informational_event",
                    unknown_chat_event: "provider_unknown_chat_event",
                    unknown_video_event: "provider_unknown_video_event",
                    unknown_tool_event: "provider_unknown_tool_event",
                    unknown_other_event: "provider_unknown_other_event",
                }[normalized.kind];
                const saved = await postMediaEvidence(kind, performance.now() - voice.startedAt, voice.requestSequence)
                    .then(() => true, () => false);
                if (saved)
                    voice.providerEventKindsPosted.add(normalized.kind);
            }
        }
        else if (normalized === null) {
            const voice = activeVoiceEvidence;
            if (voice && !voice.providerIgnoredEventPosted) {
                const saved = await postMediaEvidence("provider_event_ignored", performance.now() - voice.startedAt, voice.requestSequence).then(() => true, () => false);
                if (saved)
                    voice.providerIgnoredEventPosted = true;
            }
        }
        updateControls();
    })
        .catch(async () => {
        if (!providerEventStillCurrent(receivingVoice, activeVoiceEvidence, receivingSessionSequence, evidenceSessionSequence, locallyFencedSessionSequence))
            return;
        const voice = receivingVoice;
        if (voice && !voice.providerParseFailurePosted) {
            voice.providerParseFailurePosted = true;
            await postMediaEvidence("provider_event_parse_failed", performance.now() - voice.startedAt, voice.requestSequence).catch(() => undefined);
        }
    });
};
const dispatchClientCommand = async (command) => {
    if (command.route.kind !== "web_rtc_data_channel"
        && command.route.topic === "did.speak") {
        throw new Error("BROWSER_SPEECH_EGRESS_DENIED");
    }
    if (evidenceSessionSequence > 0
        && locallyFencedSessionSequence === evidenceSessionSequence) {
        throw new Error("SESSION_EGRESS_FENCED");
    }
    if (command.route.kind === "web_rtc_data_channel") {
        const channel = providerDataChannel;
        if (!channel
            || channel.readyState !== "open"
            || channel.label !== command.route.label) {
            throw new Error("CLIENT_TRANSPORT_UNAVAILABLE");
        }
        channel.send(command.payload);
        return;
    }
    const room = liveKitRoom;
    if (!room)
        throw new Error("CLIENT_TRANSPORT_UNAVAILABLE");
    await room.localParticipant.sendText(command.payload, { topic: command.route.topic });
};
const stopBrowserPlayback = () => {
    browserPlaybackDetach?.();
    browserPlaybackDetach = null;
    const source = browserPlaybackSource;
    browserPlaybackSource = null;
    if (source) {
        source.onended = null;
        try {
            source.stop();
        }
        catch { }
        source.disconnect();
    }
};
const dispatchBrowserAudio = async (audio, signal) => {
    const generation = voiceDeliveryGeneration;
    if (!localVoiceSession || audio.channels < 1 || audio.channels > 2
        || audio.sample_rate_hz < 8000 || audio.sample_rate_hz > 48000
        || audio.pcm.length === 0 || audio.pcm.length > 960000
        || audio.pcm.length % (2 * audio.channels) !== 0)
        throw new Error("INVALID_BROWSER_AUDIO");
    const context = browserPlaybackContext = ensureRuntimeAudioContext(browserPlaybackContext);
    const retireOutput = () => {
        if (browserPlaybackContext !== context)
            return;
        browserPlaybackContext = null;
        if (context.state !== "closed")
            void context.close().catch(() => undefined);
    };
    try {
        if (!await resumeBrowserVoice(() => context.resume(), signal)
            || generation !== voiceDeliveryGeneration || !localVoiceSession)
            return;
        if (context.state !== "running")
            throw new Error("BROWSER_AUDIO_OUTPUT_UNAVAILABLE");
    }
    catch (error) {
        if (!signal.aborted && generation === voiceDeliveryGeneration)
            retireOutput();
        throw error;
    }
    let source;
    const duration = audio.pcm.length / (2 * audio.channels * audio.sample_rate_hz);
    try {
        const bytes = Uint8Array.from(audio.pcm);
        const view = new DataView(bytes.buffer);
        const frames = bytes.length / (2 * audio.channels);
        const buffer = context.createBuffer(audio.channels, frames, audio.sample_rate_hz);
        for (let channel = 0; channel < audio.channels; channel++) {
            const samples = buffer.getChannelData(channel);
            for (let frame = 0; frame < frames; frame++) {
                samples[frame] = view.getInt16((frame * audio.channels + channel) * 2, true) / 32768;
            }
        }
        source = context.createBufferSource();
        source.buffer = buffer;
    }
    catch (error) {
        retireOutput();
        throw error;
    }
    browserPlaybackSource = source;
    const receipt = {
        expected_session_sequence: audio.expected_session_sequence,
        evidence_turn_sequence: audio.evidence_turn_sequence,
        evidence_output_sequence: audio.evidence_output_sequence,
    };
    const isCurrent = () => browserPlaybackSource === source && generation === voiceDeliveryGeneration;
    let stallTimer = null;
    const cancelStall = () => {
        if (stallTimer !== null)
            clearTimeout(stallTimer);
        stallTimer = null;
    };
    const failOutput = (reason) => {
        if (!isCurrent())
            return;
        const stopped = interruptAvatar(false);
        retireOutput();
        void stopped.then((confirmed) => {
            if (confirmed && voiceDeliveryGeneration === generation + 1)
                setStatus(reason, "error");
        });
    };
    const onOutputState = () => {
        if (!isCurrent())
            return;
        if (context.state === "running") {
            cancelStall();
            return;
        }
        if (context.state === "closed") {
            failOutput("BROWSER_AUDIO_OUTPUT_CLOSED");
            return;
        }
        if (stallTimer === null)
            stallTimer = setTimeout(() => {
                stallTimer = null;
                if (context.state !== "running")
                    failOutput("BROWSER_AUDIO_OUTPUT_STALLED");
            }, 3_000);
    };
    let lastClock = context.currentTime, lastPoll = performance.now(), clockIdle = 0;
    let clockPoll = null;
    context.onstatechange = onOutputState;
    browserPlaybackDetach = () => {
        cancelStall();
        if (clockPoll !== null)
            clearInterval(clockPoll);
        clockPoll = null;
        if (context.onstatechange === onOutputState)
            context.onstatechange = null;
    };
    let sourceEndsAt = 0;
    try {
        source.connect(context.destination);
        const sourceStartsAt = context.currentTime;
        source.start(sourceStartsAt);
        sourceEndsAt = sourceStartsAt + duration;
    }
    catch (error) {
        stopBrowserPlayback();
        retireOutput();
        throw error;
    }
    clockPoll = setInterval(() => {
        if (!isCurrent())
            return;
        const now = performance.now(), media = context.currentTime, elapsed = now - lastPoll;
        clockIdle = context.state !== "running" || document.hidden || elapsed > 1_000 || media > lastClock
            ? 0 : clockIdle + elapsed;
        lastClock = media;
        lastPoll = now;
        if (clockIdle >= 3_000)
            failOutput("BROWSER_AUDIO_OUTPUT_STALLED");
    }, 250);
    const sent = awaitBrowserVoiceReceipt((receiptSignal) => api("/api/avatar/client-delivery-sent", {
        evidence_turn_sequence: receipt.evidence_turn_sequence,
        evidence_output_sequence: receipt.evidence_output_sequence,
    }, receiptSignal), signal);
    source.onended = () => {
        if (!isCurrent())
            return;
        if (context.state === "closed") {
            onOutputState();
            return;
        }
        if (context.currentTime + 128 / context.sampleRate < sourceEndsAt) {
            failOutput("BROWSER_AUDIO_ENDED_EARLY");
            return;
        }
        browserPlaybackDetach?.();
        browserPlaybackDetach = null;
        void (async () => {
            if (!await sent.catch(() => false) || !isCurrent())
                return;
            if (!await awaitBrowserVoiceReceipt((receiptSignal) => api("/api/avatar/browser-playback-ended", receipt, receiptSignal), signal) || !isCurrent())
                return;
            browserPlaybackSource = null;
            source.disconnect();
            voiceCommandScheduler.playbackDone();
            const voice = activeVoiceEvidence;
            if (voice && !voice.interrupted) {
                voice.providerPlaybackDoneCount += 1;
                await maybeFinalizeProviderPlayback(voice);
            }
            updateControls();
        })().catch(async (error) => {
            if (generation !== voiceDeliveryGeneration)
                return;
            await interruptAvatar(false);
            setStatus(error instanceof Error ? error.message : "BROWSER_PLAYBACK_RECEIPT_FAILED", "error");
        });
    };
    await sent;
};
const voiceCommandScheduler = new PlaybackAwareCommandScheduler((command, signal) => "pcm" in command ? dispatchBrowserAudio(command, signal) : dispatchClientCommand(command));
const syncRt0PlaybackPending = (voice) => {
    if (!rt0EvidenceMode)
        return;
    rt0PlaybackPending = voice !== null
        && !voice.interrupted
        && !voice.providerPlaybackDone
        && voice.providerPlaybackExpectedCount > 0
        && voice.providerPlaybackDoneCount !== voice.providerPlaybackExpectedCount;
};
const maybeFinalizeProviderPlayback = async (voice) => {
    if (voice.providerPlaybackDone
        || voice.interrupted
        || !voice.responseComplete
        || voice.providerPlaybackExpectedCount === 0
        || voice.providerPlaybackDoneCount !== voice.providerPlaybackExpectedCount
        || voiceCommandScheduler.hasPendingPlayback) {
        return;
    }
    if (localVoiceSession) {
        voice.providerPlaybackDone = true;
        await postMediaEvidence("playback_completed", performance.now() - voice.startedAt, voice.requestSequence);
        return;
    }
    voice.providerPlaybackDone = true;
    voice.playbackSilenceStartedAt = null;
    syncRt0PlaybackPending(voice);
    if (!voice.providerPlaybackDoneEvidencePosted) {
        voice.providerPlaybackDoneEvidencePosted = true;
        await postMediaEvidence("provider_playback_done_received", performance.now() - voice.startedAt, voice.requestSequence);
    }
    const completion = ensurePlaybackCompletionEvidence(voice);
    if (completion)
        await completion;
};
const attachLiveKitTrack = (track) => {
    if (track.kind === "video") {
        liveKitVideoTrack = track;
        if (!videoTrackReceivedEvidencePosted && connectJourneyStartedAt > 0) {
            videoTrackReceivedEvidencePosted = true;
            queueConnectionMediaEvidence("remote_video_track_received", performance.now() - connectJourneyStartedAt);
        }
        track.attach(video);
        if (!videoAttachedEvidencePosted && connectJourneyStartedAt > 0) {
            videoAttachedEvidencePosted = true;
            queueConnectionMediaEvidence("remote_video_attached", performance.now() - connectJourneyStartedAt);
        }
        sessionState.setRealtimeReadiness({ video: true });
        stage?.classList.add("has-video");
        if (!requestVideoFrame(video, recordFirstVideoFrame)) {
            video.addEventListener("playing", recordFirstVideoFrame, { once: true });
        }
        setStatus("Видео подключено", "ready");
        updateControls();
    }
    else if (track.kind === "audio") {
        liveKitAudioTrack = track;
        sessionState.setRealtimeReadiness({ audio: true });
        track.attach(avatarAudio);
        const sequence = evidenceSessionSequence;
        if (liveKitRoom?.canPlaybackAudio === false)
            requireManualAudioUnlock();
        if (avatarAudio.srcObject || avatarAudio.readyState >= HTMLMediaElement.HAVE_CURRENT_DATA) {
            void avatarAudio.play().catch(() => {
                if (evidenceSessionSequence === sequence)
                    requireManualAudioUnlock();
            });
        }
        if (track.mediaStreamTrack) {
            void attachRemoteAudioEvidence(track.mediaStreamTrack).catch(() => undefined);
        }
        updateControls();
    }
};
const detachLiveKitTrack = (track, element) => {
    try {
        track.detach?.(element);
    }
    catch {
    }
    setMediaSrcObject(element, null);
};
const handleLiveKitTrackUnsubscribed = (track) => {
    if (track === liveKitAudioTrack) {
        detachLiveKitTrack(track, avatarAudio);
        liveKitAudioTrack = null;
        sessionState.setRealtimeReadiness({ audio: false });
        setStatus("Аудиопоток аватара потерян. Микрофон и текст остаются доступны; ожидаю восстановление LiveKit…", "error");
        if (voiceRequestInFlight || voiceCommandScheduler.hasActivePlayback || providerPlaybackInFlight) {
            void interruptAvatar();
        }
    }
    if (track === liveKitVideoTrack) {
        detachLiveKitTrack(track, video);
        liveKitVideoTrack = null;
        sessionState.setRealtimeReadiness({ video: false });
        stage?.classList.remove("has-video");
        setStatus("Видео-поток аватара потерян. Голос остаётся доступен; ожидаю восстановление LiveKit…", "error");
    }
    updateControls();
};
const clearRealtimeMedia = () => {
    sessionState.resetRealtime();
    liveKitAudioTrack = null;
    liveKitVideoTrack = null;
    setMediaSrcObject(video, null);
    setMediaSrcObject(avatarAudio, null);
    stage?.classList.remove("has-video");
    updateControls();
};
const closePeerTransport = () => {
    localTextSession = false;
    localVoiceSession = false;
    if (browserPlaybackContext && browserPlaybackContext.state !== "closed")
        void browserPlaybackContext.close();
    browserPlaybackContext = null;
    clearInterruptedAnswer();
    voiceDeliveryGeneration += 1;
    stopBrowserPlayback();
    voiceCommandScheduler.interrupt();
    rt0PlaybackPending = false;
    greetingPlaybackPending = false;
    audioUnlockRequired = false;
    providerPlaybackInFlight = false;
    stopMicrophoneCapture();
    window.dispatchEvent(new Event("vpr-owner-session-fenced"));
    stopRemoteEvidence();
    providerDataChannel?.close();
    providerDataChannel = null;
    activeClientControl = null;
    peer?.close();
    peer = null;
    const room = liveKitRoom;
    liveKitRoom = null;
    void room?.disconnect().catch(() => undefined);
    clearRealtimeMedia();
    answerSubmitted = false;
    pendingIce = [];
    capabilities.clear();
};
const sessionEndRequest = () => {
    const sequence = evidenceSessionSequence > 0
        ? evidenceSessionSequence : observedBackendSessionSequence;
    return sequence > 0 ? { expected_session_sequence: sequence } : {};
};
const broadcastSessionEgressFence = () => {
    const sequence = evidenceSessionSequence > 0
        ? evidenceSessionSequence : observedBackendSessionSequence;
    if (sequence <= 0)
        return;
    locallyFencedSessionSequence = sequence;
    sessionEgressFence?.postMessage({
        kind: "session-egress-revoked",
        evidence_session_sequence: sequence,
    });
};
sessionEgressFence?.addEventListener("message", (event) => {
    const signal = event.data;
    if (!signal || signal.kind !== "session-egress-revoked"
        || typeof signal.evidence_session_sequence !== "number"
        || !Number.isSafeInteger(signal.evidence_session_sequence)
        || signal.evidence_session_sequence !== (evidenceSessionSequence > 0
            ? evidenceSessionSequence : observedBackendSessionSequence)
        || signal.evidence_session_sequence <= 0)
        return;
    locallyFencedSessionSequence = signal.evidence_session_sequence;
    closePeerTransport();
    setStatus("Доступ отозван в другой вкладке. Отправка речи остановлена.", "error");
    updateControls();
});
const waitForCanonicalTerminal = async (states, timeoutMillis) => {
    const deadline = performance.now() + timeoutMillis;
    do {
        const status = await syncStatus().catch(() => null);
        if (status && states.has(status.session_state))
            return true;
        if (performance.now() >= deadline)
            return false;
        await new Promise((resolve) => window.setTimeout(resolve, 250));
    } while (true);
};
const handleUnexpectedLiveKitDisconnect = async (room, reason) => {
    if (liveKitRoom !== room)
        return;
    const reasonSuffix = reason === undefined ? "" : ` (reason=${String(reason)})`;
    broadcastSessionEgressFence();
    closePeerTransport();
    setStatus(`LiveKit отключен${reasonSuffix}. Завершаю зависшую сессию…`, "error");
    if (!backendSessionPresent())
        return;
    const evidenceFlush = tryFlushConnectionMediaEvidence();
    let revokeError = null;
    try {
        await api("/api/session/revoke", sessionEndRequest());
    }
    catch (error) {
        revokeError = error;
    }
    const connectionEvidenceError = await evidenceFlush.catch((error) => error instanceof Error ? error : new Error(String(error)));
    const evidenceWarning = connectionEvidenceError
        ? `; connection evidence incomplete: ${connectionEvidenceError.message}`
        : "";
    try {
        await api("/api/session/close", sessionEndRequest());
        await syncStatus();
        await refreshSessionEvidence();
        try {
            await downloadSessionEvidence();
            setStatus(`LiveKit отключен${reasonSuffix}. Сессия закрыта, evidence snapshot сохранён${evidenceWarning}${revokeError ? "; первоначальный отзыв потребовал повторного закрытия" : ""}. Подключитесь снова.`, "error");
        }
        catch (exportError) {
            setStatus(exportError instanceof Error
                ? `LiveKit отключен${reasonSuffix}. Сессия закрыта${evidenceWarning}; evidence export: ${exportError.message}`
                : `LiveKit отключен${reasonSuffix}. Сессия закрыта${evidenceWarning}; evidence export failed`, "error");
        }
    }
    catch (error) {
        const terminal = await waitForCanonicalTerminal(new Set(["closed"]), 45_000);
        if (terminal && sessionState.backend.avatar_open === false) {
            await refreshSessionEvidence().catch(() => undefined);
            try {
                await downloadSessionEvidence();
                setStatus(`LiveKit отключен${reasonSuffix}. Сессия закрыта, evidence snapshot сохранён${evidenceWarning}. Подключитесь снова.`, "error");
            }
            catch (exportError) {
                setStatus(exportError instanceof Error
                    ? `LiveKit отключен${reasonSuffix}. Сессия закрыта; evidence export: ${exportError.message}`
                    : `LiveKit отключен${reasonSuffix}. Сессия закрыта; evidence export failed`, "error");
            }
        }
        else {
            setStatus(error instanceof Error
                ? `LiveKit отключен${reasonSuffix}; canonical cleanup pending: ${error.message}`
                : `LiveKit отключен${reasonSuffix}; canonical cleanup pending`, "error");
        }
    }
};
const connectWebRtcTransport = async (transport, clientControl) => {
    peer = createRuntimePeerConnection({
        iceServers: transport.ice_servers.map((server) => ({
            urls: server.urls,
            ...(server.username ? { username: server.username } : {}),
            ...(server.credential ? { credential: server.credential } : {}),
        })),
    });
    const eventRoute = clientControl?.event_route;
    if (eventRoute?.kind === "web_rtc_data_channel") {
        const channel = peer.createDataChannel(eventRoute.label);
        providerDataChannel = channel;
        channel.onopen = () => updateControls();
        channel.onclose = () => {
            sessionState.setPlaybackId(null);
            updateControls();
        };
        channel.onmessage = (event) => {
            const raw = typeof event.data === "string" ? event.data : "";
            handleProviderClientEvent(raw);
        };
    }
    peer.ontrack = (event) => {
        remoteMediaStream ??= createRuntimeMediaStream();
        if (!remoteMediaStream.getTracks().some((track) => track.id === event.track.id)) {
            remoteMediaStream.addTrack(event.track);
        }
        setMediaSrcObject(video, remoteMediaStream);
        if (event.track.kind === "video") {
            if (!videoTrackReceivedEvidencePosted && connectJourneyStartedAt > 0) {
                videoTrackReceivedEvidencePosted = true;
                queueConnectionMediaEvidence("remote_video_track_received", performance.now() - connectJourneyStartedAt);
            }
            if (!videoAttachedEvidencePosted && connectJourneyStartedAt > 0) {
                videoAttachedEvidencePosted = true;
                queueConnectionMediaEvidence("remote_video_attached", performance.now() - connectJourneyStartedAt);
            }
            sessionState.setRealtimeReadiness({ video: true });
            stage?.classList.add("has-video");
            if (!requestVideoFrame(video, recordFirstVideoFrame)) {
                video.addEventListener("playing", recordFirstVideoFrame, { once: true });
            }
            setStatus("Видео подключено", "ready");
        }
        else if (event.track.kind === "audio") {
            sessionState.setRealtimeReadiness({ audio: true });
            const sequence = evidenceSessionSequence;
            if (video.srcObject || video.readyState >= HTMLMediaElement.HAVE_CURRENT_DATA) {
                void video.play().catch(() => {
                    if (evidenceSessionSequence === sequence)
                        requireManualAudioUnlock();
                });
            }
            void attachRemoteAudioEvidence(event.track).catch(() => undefined);
        }
        updateControls();
    };
    peer.onconnectionstatechange = () => {
        if (!peer)
            return;
        const state = peer.connectionState;
        sessionState.setRealtimeReadiness({ control: state === "connected" });
        updateControls();
        if ((state === "disconnected" || state === "failed") && reconnectStartedAt === null) {
            reconnectStartedAt = performance.now();
        }
        else if (state === "connected" && reconnectStartedAt !== null) {
            const startedAt = reconnectStartedAt;
            reconnectStartedAt = null;
            void postMediaEvidence("reconnect_restored", performance.now() - startedAt)
                .catch(() => undefined);
        }
        if (state === "failed")
            setStatus("WebRTC connection failed", "error");
        void refreshSessionEvidence();
    };
    peer.onicecandidate = (event) => {
        const json = event.candidate?.toJSON();
        const candidate = {
            candidate: json?.candidate ?? null,
            sdpMid: json?.sdpMid ?? null,
            sdpMLineIndex: json?.sdpMLineIndex ?? null,
        };
        if (!answerSubmitted)
            pendingIce.push(candidate);
        else
            void postIce(candidate).catch((error) => setStatus(String(error), "error"));
    };
    await peer.setRemoteDescription({ type: transport.offer.kind, sdp: transport.offer.sdp });
    const answer = await peer.createAnswer();
    await peer.setLocalDescription(answer);
    await api("/api/avatar/answer", { kind: answer.type, sdp: answer.sdp ?? "" });
    answerSubmitted = true;
    await flushIce();
};
const connectLiveKitTransport = async (transport) => {
    const sdk = await loadLiveKitSdk();
    const room = new sdk.Room();
    liveKitRoom = room;
    room.on(sdk.RoomEvent.TrackSubscribed, (...args) => {
        const track = args[0];
        if (track)
            attachLiveKitTrack(track);
    });
    room.on(sdk.RoomEvent.TrackUnsubscribed, (...args) => {
        const track = args[0];
        if (track)
            handleLiveKitTrackUnsubscribed(track);
    });
    if (sdk.RoomEvent.AudioPlaybackStatusChanged) {
        room.on(sdk.RoomEvent.AudioPlaybackStatusChanged, () => {
            if (room === liveKitRoom && room.canPlaybackAudio === false)
                requireManualAudioUnlock();
        });
    }
    room.on(sdk.RoomEvent.DataReceived, (...args) => {
        const payload = args[0];
        if (!(payload instanceof Uint8Array))
            return;
        const voice = activeVoiceEvidence;
        if (voice && !voice.providerDataReceived) {
            voice.providerDataReceived = true;
            void postMediaEvidence("provider_data_received", performance.now() - voice.startedAt, voice.requestSequence).catch(() => undefined);
        }
        handleProviderClientEvent(new TextDecoder().decode(payload));
    });
    room.on(sdk.RoomEvent.Reconnecting, () => {
        reconnectStartedAt ??= performance.now();
    });
    room.on(sdk.RoomEvent.Reconnected, () => {
        if (reconnectStartedAt !== null) {
            const startedAt = reconnectStartedAt;
            reconnectStartedAt = null;
            void postMediaEvidence("reconnect_restored", performance.now() - startedAt)
                .catch(() => undefined);
        }
    });
    room.on(sdk.RoomEvent.Disconnected, (reason) => {
        void handleUnexpectedLiveKitDisconnect(room, reason);
    });
    await room.connect(transport.server_url, transport.token);
    if (room.canPlaybackAudio === false)
        requireManualAudioUnlock();
    sessionState.setRealtimeReadiness({ control: true });
    updateControls();
};
export const connectAvatar = async (textOnly = false, voiceOnly = false) => {
    if (!consent.checked) {
        setStatus("Нужно явное согласие", "error");
        return;
    }
    setLocalAudioMuted(false);
    connectButton.disabled = true;
    textConnectButton.disabled = true;
    voiceConnectButton.disabled = true;
    connectEvidenceStartedAt = 0;
    connectJourneyStartedAt = performance.now();
    resetTelemetry();
    videoEvidencePosted = false;
    videoTrackReceivedEvidencePosted = false;
    videoAttachedEvidencePosted = false;
    reconnectStartedAt = null;
    connectionEvidenceTail = Promise.resolve();
    connectionEvidenceFailure = null;
    evidenceSessionSequence = 0;
    greetingRequestedSequence = 0;
    greetingPlaybackPending = false;
    audioUnlockRequired = false;
    nextTextRequestSequence = 0;
    nextVoiceRequestSequence = 0;
    setStatus("Создаю защищённую сессию…");
    let backendSessionStarted = false;
    try {
        const audience = audienceSelect.value;
        const start = await api("/api/avatar/start", { consent: true, audience, text_only: textOnly, voice_only: voiceOnly });
        backendSessionStarted = true;
        const backendReadyAt = performance.now();
        evidenceSessionSequence = start.evidence_session_sequence;
        observedBackendSessionSequence = start.evidence_session_sequence;
        locallyFencedSessionSequence = 0;
        queueConnectionMediaEvidence("backend_start_ready", backendReadyAt - connectJourneyStartedAt);
        capabilities = new Set(start.capabilities);
        activeClientControl = start.client_control;
        const startedStatus = await syncStatus();
        if (startedStatus.session_state !== "active"
            || startedStatus.avatar_open !== !(textOnly || voiceOnly)
            || (start.transport.kind === "text_only") !== textOnly
            || (start.transport.kind === "voice_only") !== voiceOnly
            || startedStatus.session_audience !== audience) {
            throw new Error("SESSION_START_STATE_MISMATCH");
        }
        if (start.transport.kind === "text_only" || start.transport.kind === "voice_only") {
            localTextSession = true;
            localVoiceSession = voiceOnly;
            updateControls();
            setStatus(voiceOnly ? "Голосовая сессия без аватара готова" : "Текстовая сессия без аватара готова", "ready");
            return;
        }
        queueConnectionMediaEvidence("transport_connect_started", performance.now() - connectJourneyStartedAt);
        if (start.transport.kind === "web_rtc") {
            await connectWebRtcTransport(start.transport, start.client_control);
        }
        else {
            await connectLiveKitTransport(start.transport);
        }
        connectEvidenceStartedAt = performance.now();
        queueConnectionMediaEvidence("transport_connected", connectEvidenceStartedAt - connectJourneyStartedAt);
        if (!videoEvidencePosted) {
            if (video.readyState >= HTMLMediaElement.HAVE_CURRENT_DATA) {
                recordFirstVideoFrame();
            }
            else if (!requestVideoFrame(video, recordFirstVideoFrame)) {
                video.addEventListener("playing", recordFirstVideoFrame, { once: true });
            }
        }
        ensureMicrophoneDeviceMonitoring();
        await refreshMicrophoneDevices(storedMicrophoneDeviceId());
        await syncStatus();
        if (videoEvidencePosted)
            void greetAfterFirstVideoFrame();
        const transportName = start.transport.kind === "web_rtc" ? "WebRTC" : "LiveKit";
        setStatus(selectedAudience() === "visitor"
            ? `Visitor-сессия ${transportName} согласована`
            : `${transportName} согласован`, "ready");
        showEvidence({ transport: start.transport.kind, capabilities: [...capabilities] });
    }
    catch (error) {
        const messageText = error instanceof Error ? error.message : "Ошибка подключения";
        const connectionEvidenceError = await tryFlushConnectionMediaEvidence();
        const evidenceWarning = connectionEvidenceError
            ? `; connection evidence incomplete: ${connectionEvidenceError.message}`
            : "";
        closePeerTransport();
        if (backendSessionStarted || backendSessionPresent()) {
            try {
                await api("/api/session/close", sessionEndRequest());
                backendSessionStarted = false;
                await syncStatus();
            }
            catch (cleanupError) {
                await syncStatus().catch(() => undefined);
                const cleanupText = cleanupError instanceof Error ? cleanupError.message : "cleanup failed";
                setStatus(`${messageText}${evidenceWarning}; cleanup: ${cleanupText}`, "error");
                updateControls();
                return;
            }
        }
        setStatus(`${messageText}${evidenceWarning}`, "error");
        updateControls();
    }
};
const resetMicrophoneUpload = () => {
    micRequestSequence = null;
    micSessionSequence = null;
    micSamplesSent = 0;
    micPendingPcm = new Uint8Array(0);
    micChunkTail = Promise.resolve();
    micUploadFailure = null;
};
const cancelMicrophoneInput = async () => {
    const requestSequence = micRequestSequence;
    const sessionSequence = micSessionSequence;
    if (requestSequence !== null && sessionSequence !== null) {
        await apiEvidenceJson("/api/voice/input/cancel", {}, requestSequence, sessionSequence).catch(() => undefined);
    }
    resetMicrophoneUpload();
};
const stopMicrophoneCapture = () => {
    microphoneSwitchGeneration += 1;
    microphoneSelect.disabled = false;
    if (recordingTimer !== null)
        window.clearTimeout(recordingTimer);
    recordingTimer = null;
    micSource?.disconnect();
    micWorklet?.disconnect();
    if (micWorklet)
        micWorklet.port.onmessage = null;
    micStream?.getTracks().forEach((track) => track.stop());
    void audioContext?.close();
    micSource = null;
    micWorklet = null;
    micStream = null;
    audioContext = null;
    recording = false;
    const buffered = bufferedMicrophone;
    bufferedMicrophone = null;
    buffered?.complete(null);
    microphoneLevel.value = 0;
    microphoneLevelText.textContent = "Сигнал появится во время записи.";
    updateControls();
};
export const encodeS16Le = (input) => {
    const buffer = new ArrayBuffer(input.length * 2);
    const view = new DataView(buffer);
    input.forEach((sample, index) => {
        const clamped = Math.max(-1, Math.min(1, sample));
        const value = clamped < 0 ? clamped * 0x8000 : clamped * 0x7fff;
        view.setInt16(index * 2, Math.round(value), true);
    });
    return buffer;
};
const queueMicrophoneChunk = (chunk) => {
    const requestSequence = micRequestSequence;
    const sessionSequence = micSessionSequence;
    if (requestSequence === null || sessionSequence === null || chunk.length === 0 || micUploadFailure)
        return;
    const body = chunk.slice().buffer;
    micChunkTail = micChunkTail.then(async () => {
        if (micUploadFailure)
            return;
        try {
            await apiBinary("/api/voice/input/chunk", body, requestSequence, sessionSequence);
        }
        catch (error) {
            micUploadFailure = error instanceof Error ? error : new Error("VOICE_UPLOAD_FAILED");
        }
    });
};
const appendMicrophonePcm = (bytes) => {
    const combined = new Uint8Array(micPendingPcm.length + bytes.length);
    combined.set(micPendingPcm, 0);
    combined.set(bytes, micPendingPcm.length);
    micPendingPcm = combined;
    while (micPendingPcm.length >= VOICE_UPLOAD_CHUNK_BYTES) {
        queueMicrophoneChunk(micPendingPcm.slice(0, VOICE_UPLOAD_CHUNK_BYTES));
        micPendingPcm = micPendingPcm.slice(VOICE_UPLOAD_CHUNK_BYTES);
    }
};
const flushMicrophonePcm = () => {
    if (micPendingPcm.length === 0)
        return;
    queueMicrophoneChunk(micPendingPcm);
    micPendingPcm = new Uint8Array(0);
};
const storedMicrophoneDeviceId = () => {
    try {
        return window.localStorage.getItem(MICROPHONE_STORAGE_KEY)?.trim() ?? "";
    }
    catch {
        return "";
    }
};
const rememberMicrophoneDeviceId = (deviceId) => {
    try {
        if (deviceId)
            window.localStorage.setItem(MICROPHONE_STORAGE_KEY, deviceId);
        else
            window.localStorage.removeItem(MICROPHONE_STORAGE_KEY);
    }
    catch {
    }
};
const refreshMicrophoneDevices = async (preferredDeviceId) => {
    const mediaDevices = runtimeMediaDevices();
    if (!mediaDevices?.enumerateDevices)
        return;
    let devices;
    try {
        devices = (await mediaDevices.enumerateDevices())
            .filter((device) => device.kind === "audioinput");
    }
    catch {
        return;
    }
    const requested = (preferredDeviceId ?? microphoneSelect.value ?? storedMicrophoneDeviceId()).trim();
    microphoneSelect.replaceChildren();
    microphoneSelect.add(new Option("Системный микрофон по умолчанию", ""));
    devices.forEach((device, index) => {
        microphoneSelect.add(new Option(device.label || `Микрофон ${index + 1}`, device.deviceId));
    });
    if (requested && devices.some((device) => device.deviceId === requested)) {
        microphoneSelect.value = requested;
    }
    else {
        microphoneSelect.value = "";
        if (requested)
            rememberMicrophoneDeviceId("");
    }
};
const ensureMicrophoneDeviceMonitoring = () => {
    if (microphoneDeviceListenerInstalled)
        return;
    const mediaDevices = runtimeMediaDevices();
    mediaDevices?.addEventListener?.("devicechange", () => {
        if (backendSessionPresent())
            void refreshMicrophoneDevices();
    });
    microphoneDeviceListenerInstalled = true;
};
const microphoneCaptureError = (error) => {
    if (!(error instanceof DOMException)) {
        return error instanceof Error ? error : new Error("MIC_CAPTURE_FAILED");
    }
    switch (error.name) {
        case "NotAllowedError":
            return new Error("MIC_PERMISSION_DENIED");
        case "NotFoundError":
            return new Error("MIC_DEVICE_NOT_FOUND");
        case "NotReadableError":
            return new Error("MIC_DEVICE_UNAVAILABLE");
        case "SecurityError":
            return new Error("MIC_SECURITY_DENIED");
        default:
            return new Error(`MIC_CAPTURE_FAILED:${error.name}`);
    }
};
const discoverMicrophones = async () => {
    const devices = runtimeMediaDevices();
    if (!devices?.getUserMedia) {
        setStatus("Браузер не предоставляет доступ к микрофонам", "error");
        return;
    }
    if (recording) {
        await refreshMicrophoneDevices(microphoneSelect.value);
        return;
    }
    microphoneRefreshButton.disabled = true;
    try {
        const permissionStream = await devices.getUserMedia({ audio: true });
        try {
            await refreshMicrophoneDevices(microphoneSelect.value || storedMicrophoneDeviceId());
            setStatus("Микрофоны найдены. Выберите встроенный или системный.", "ready");
        }
        finally {
            permissionStream.getTracks().forEach((track) => track.stop());
        }
    }
    catch (error) {
        const failure = microphoneCaptureError(error);
        setStatus(`Список микрофонов: ${failure.message}`, "error");
    }
    finally {
        microphoneRefreshButton.disabled = false;
    }
};
const switchRecordingMicrophone = async (selectedDeviceId) => {
    rememberMicrophoneDeviceId(selectedDeviceId);
    if (!recording || !micStream || !micSource || !micWorklet || !audioContext)
        return;
    const devices = runtimeMediaDevices();
    if (!devices?.getUserMedia)
        return;
    const generation = ++microphoneSwitchGeneration;
    const previousStream = micStream;
    const previousSource = micSource;
    const previousId = previousStream.getAudioTracks()[0]?.getSettings().deviceId ?? "";
    microphoneSelect.disabled = true;
    let replacementStream = null;
    try {
        replacementStream = await devices.getUserMedia({
            audio: {
                ...(selectedDeviceId ? { deviceId: { exact: selectedDeviceId } } : {}),
                channelCount: 1, sampleRate: 16_000,
                echoCancellation: true, noiseSuppression: true, autoGainControl: true,
            },
        });
        if (generation !== microphoneSwitchGeneration || !recording
            || micStream !== previousStream || !audioContext || !micWorklet)
            return;
        const nextSource = audioContext.createMediaStreamSource(replacementStream);
        nextSource.connect(micWorklet);
        previousSource.disconnect();
        micStream = replacementStream;
        micSource = nextSource;
        replacementStream = null;
        previousStream.getTracks().forEach((track) => track.stop());
        await refreshMicrophoneDevices(selectedDeviceId);
        setStatus("Микрофон переключён без прерывания текущей реплики", "ready");
    }
    catch (error) {
        if (generation === microphoneSwitchGeneration && recording) {
            await refreshMicrophoneDevices(previousId);
            const failure = microphoneCaptureError(error);
            setStatus(`Не удалось сменить микрофон: ${failure.message}`, "error");
        }
    }
    finally {
        replacementStream?.getTracks().forEach((track) => track.stop());
        if (generation === microphoneSwitchGeneration)
            microphoneSelect.disabled = false;
    }
};
export const ownerMicrophoneConstraints = () => {
    const selectedDeviceId = microphoneSelect.value.trim();
    return {
        audio: {
            ...(selectedDeviceId ? { deviceId: { exact: selectedDeviceId } } : {}),
            channelCount: 1,
            sampleRate: 16_000,
            echoCancellation: true,
            noiseSuppression: true,
            autoGainControl: true,
        },
    };
};
const startMicrophone = async () => {
    const generation = microphoneSwitchGeneration;
    const assertCurrent = () => {
        if (generation !== microphoneSwitchGeneration || sessionState.backend.session_state !== "active" || locallyFencedSessionSequence === evidenceSessionSequence)
            throw new Error("MIC_CAPTURE_CANCELLED");
    };
    const mediaDevices = runtimeMediaDevices();
    if (!mediaDevices?.getUserMedia)
        throw new Error("MIC_UNAVAILABLE");
    microphoneSelect.disabled = true;
    try {
        const selectedDeviceId = microphoneSelect.value.trim();
        const stream = await mediaDevices.getUserMedia(ownerMicrophoneConstraints());
        try {
            assertCurrent();
        }
        catch (error) {
            stream.getTracks().forEach((track) => track.stop());
            throw error;
        }
        micStream = stream;
        await refreshMicrophoneDevices(selectedDeviceId);
        assertCurrent();
        if (selectedDeviceId)
            rememberMicrophoneDeviceId(selectedDeviceId);
    }
    catch (error) {
        throw microphoneCaptureError(error);
    }
    audioContext = createRuntimeAudioContext({ sampleRate: 16_000, latencyHint: "interactive" });
    if (audioContext.sampleRate !== 16_000) {
        stopMicrophoneCapture();
        throw new Error("MIC_SAMPLE_RATE_UNSUPPORTED");
    }
    await audioContext.audioWorklet.addModule("/mic-worklet.js");
    assertCurrent();
    micSource = audioContext.createMediaStreamSource(micStream);
    micWorklet = createRuntimeAudioWorkletNode(audioContext, "vpr-mic-capture");
    micSamplesSent = 0;
    if (!bufferedMicrophone) {
        nextVoiceRequestSequence += 1;
        const requestSequence = nextVoiceRequestSequence;
        const sessionSequence = evidenceSessionSequence;
        if (sessionSequence === 0)
            throw new Error("VOICE_SESSION_UNAVAILABLE");
        micRequestSequence = requestSequence;
        micSessionSequence = sessionSequence;
        micSamplesSent = 0;
        micPendingPcm = new Uint8Array(0);
        micChunkTail = Promise.resolve();
        micUploadFailure = null;
        const started = await apiEvidenceJson("/api/voice/input/start", {}, requestSequence, sessionSequence);
        assertCurrent();
        if (started.request_sequence !== requestSequence) {
            throw new Error("VOICE_STREAM_SEQUENCE_MISMATCH");
        }
    }
    micWorklet.port.onmessage = (event) => {
        if (!recording)
            return;
        const samples = new Float32Array(event.data);
        let energy = 0;
        for (const sample of samples)
            energy += sample * sample;
        const rms = samples.length === 0 ? 0 : Math.sqrt(energy / samples.length);
        microphoneLevel.value = Math.min(1, rms * 8);
        microphoneLevelText.textContent = rms < 0.001
            ? "Сигнал почти нулевой — браузер не получает слышимый звук с выбранного микрофона."
            : `Сигнал есть · RMS ${rms.toFixed(4)}`;
        const remaining = Math.min(MAX_VOICE_SAMPLES - micSamplesSent, bufferedMicrophone ? 160_000 - micSamplesSent : MAX_VOICE_SAMPLES);
        if (remaining <= 0) {
            void finishMicrophoneTurn();
            return;
        }
        const bounded = samples.length > remaining ? samples.subarray(0, remaining) : samples;
        if (bounded.length === 0)
            return;
        const bytes = new Uint8Array(encodeS16Le(bounded));
        if (bufferedMicrophone)
            bufferedMicrophone.chunks.push(bytes);
        else
            appendMicrophonePcm(bytes);
        micSamplesSent += bounded.length;
        if (micSamplesSent >= (bufferedMicrophone ? 160_000 : MAX_VOICE_SAMPLES))
            void finishMicrophoneTurn();
    };
    recording = true;
    microphoneSelect.disabled = false;
    micSource.connect(micWorklet);
    micWorklet.connect(audioContext.destination);
    recordingTimer = window.setTimeout(() => void finishMicrophoneTurn(), bufferedMicrophone ? 10_000 : AUTO_STOP_MILLIS);
    setStatus(bufferedMicrophone ? "Записываю вопрос для видеоответа…" : "Слушаю… PCM передаётся в распознавание во время речи; нажмите ещё раз, чтобы закончить", "ready");
    updateControls();
};
const finishMicrophoneTurn = async () => {
    if (!recording)
        return;
    if (bufferedMicrophone) {
        const capture = bufferedMicrophone;
        bufferedMicrophone = null;
        stopMicrophoneCapture();
        const pcm = new Uint8Array(capture.chunks.reduce((sum, chunk) => sum + chunk.length, 0));
        let offset = 0;
        for (const chunk of capture.chunks) {
            pcm.set(chunk, offset);
            offset += chunk.length;
        }
        capture.complete(pcm.length ? Array.from(pcm) : null);
        return;
    }
    const requestSequence = micRequestSequence;
    const sessionSequence = micSessionSequence;
    const samplesSent = micSamplesSent;
    stopMicrophoneCapture();
    if (requestSequence === null || sessionSequence === null) {
        resetMicrophoneUpload();
        setStatus("Поток микрофона не был создан", "error");
        return;
    }
    flushMicrophonePcm();
    await micChunkTail;
    if (micUploadFailure) {
        const failure = micUploadFailure;
        await cancelMicrophoneInput();
        setStatus(failure.message, "error");
        return;
    }
    if (samplesSent === 0) {
        await cancelMicrophoneInput();
        setStatus("Микрофон не записал звук", "error");
        return;
    }
    clearInterruptedAnswer();
    resumeSourceRequest = requestSequence;
    voiceRequestInFlight = true;
    const attemptedRequestSequence = requestSequence;
    const deliveryGeneration = ++voiceDeliveryGeneration;
    let finishAccepted = false;
    updateControls();
    setStatus("Завершаю распознавание и начинаю ответ…");
    activeVoiceEvidence = {
        requestSequence,
        startedAt: performance.now(),
        audioStarted: false,
        audioStartedElapsed: null,
        audioStartedEvidence: null,
        avSyncEvidence: null,
        playbackCompletionEvidence: null,
        providerDataReceived: false,
        providerIgnoredEventPosted: false,
        providerEventKindsPosted: new Set(),
        providerParseFailurePosted: false,
        providerPlaybackExpectedCount: 0,
        providerPlaybackDoneCount: 0,
        providerPlaybackDoneEvidencePosted: false,
        providerPlaybackDone: false,
        responseComplete: false,
        interrupted: false,
        speaking: false,
        silentFrames: 0,
        playbackSilenceStartedAt: null,
        playbackRecoveryTriggered: false,
        audibleDurationMillis: 0,
        lastAudioTickAt: null,
    };
    let terminalStatus = null;
    try {
        const started = await apiEvidenceJson("/api/voice/input/finish", {}, requestSequence, sessionSequence);
        if (started.request_sequence !== requestSequence)
            throw new Error("VOICE_STREAM_SEQUENCE_MISMATCH");
        finishAccepted = true;
        let deliveryFailure = null;
        let clientDeliverySentElapsed = null;
        const deliveryTasks = [];
        let liveKitSendTail = Promise.resolve();
        let serverDeliveredSpeechObserved = false;
        const scheduleSegmentDelivery = (segment) => {
            if (deliveryGeneration !== voiceDeliveryGeneration)
                return;
            if (segment.browser_audio) {
                if (activeVoiceEvidence?.requestSequence === requestSequence) {
                    activeVoiceEvidence.providerPlaybackExpectedCount += 1;
                }
                if (!localVoiceSession || segment.client_command)
                    throw new Error("INVALID_BROWSER_AUDIO_SCOPE");
                const task = voiceCommandScheduler.dispatch({
                    ...segment.browser_audio,
                    expected_session_sequence: sessionSequence,
                    evidence_turn_sequence: segment.evidence_turn_sequence,
                    evidence_output_sequence: segment.evidence_output_sequence,
                }).then(() => undefined).catch(async (error) => {
                    if (deliveryGeneration !== voiceDeliveryGeneration)
                        return;
                    await interruptAvatar(false);
                    throw error;
                });
                deliveryTasks.push(task);
                void task.catch(() => undefined);
                updateControls();
                return;
            }
            const command = segment.client_command;
            const voiceForSegment = activeVoiceEvidence;
            if (voiceForSegment?.requestSequence === requestSequence) {
                voiceForSegment.providerPlaybackExpectedCount += 1;
                providerPlaybackInFlight = true;
                syncRt0PlaybackPending(voiceForSegment);
                updateControls();
            }
            if (!command) {
                if (deliveryGeneration === voiceDeliveryGeneration)
                    setLocalAudioMuted(false);
                serverDeliveredSpeechObserved = true;
                return;
            }
            if (deliveryGeneration === voiceDeliveryGeneration)
                setLocalAudioMuted(false);
            let commandSent = false;
            const nativeLiveKitQueue = command.route.kind === "live_kit_text_topic";
            const dispatch = nativeLiveKitQueue
                ? (() => {
                    const generation = voiceDeliveryGeneration;
                    const send = liveKitSendTail.then(async () => {
                        if (generation !== voiceDeliveryGeneration)
                            return false;
                        await dispatchClientCommand(command);
                        return true;
                    });
                    liveKitSendTail = send.then(() => undefined, () => undefined);
                    return send;
                })()
                : voiceCommandScheduler.dispatch(command);
            const task = (async () => {
                const sent = await dispatch;
                if (deliveryGeneration !== voiceDeliveryGeneration)
                    return;
                if (!sent) {
                    syncRt0PlaybackPending(activeVoiceEvidence);
                    updateControls();
                    return;
                }
                commandSent = true;
                const voice = activeVoiceEvidence;
                const clientDeliveryElapsed = voice?.requestSequence === requestSequence
                    && clientDeliverySentElapsed === null
                    ? performance.now() - voice.startedAt
                    : null;
                if (clientDeliveryElapsed !== null) {
                    clientDeliverySentElapsed = clientDeliveryElapsed;
                }
                await api("/api/avatar/client-delivery-sent", {
                    evidence_turn_sequence: segment.evidence_turn_sequence,
                    evidence_output_sequence: segment.evidence_output_sequence,
                });
                if (deliveryGeneration !== voiceDeliveryGeneration)
                    return;
                if (nativeLiveKitQueue && resumeSourceRequest === requestSequence
                    && authorizedDeliveredParts.size < 32) {
                    const part = authorizedSpeakText(command);
                    if (part)
                        authorizedDeliveredParts.set(segment.evidence_output_sequence, part);
                }
                if (clientDeliveryElapsed !== null) {
                    const evidence = postMediaEvidence("client_delivery_sent", clientDeliveryElapsed, requestSequence);
                    if (rt0EvidenceMode)
                        await evidence;
                    else
                        void evidence.catch(() => undefined);
                }
            })().catch(async (error) => {
                if (deliveryGeneration !== voiceDeliveryGeneration)
                    return;
                deliveryFailure = error instanceof Error ? error : new Error("CLIENT_TRANSPORT_UNAVAILABLE");
                if (commandSent) {
                    const providerInterrupted = await interruptAvatar(false);
                    if (rt0EvidenceMode && !providerInterrupted) {
                        rt0PlaybackPending = true;
                        updateControls();
                    }
                }
                else {
                    voiceDeliveryGeneration += 1;
                    stopBrowserPlayback();
                    voiceCommandScheduler.interrupt();
                    rt0PlaybackPending = false;
                    updateControls();
                    await confirmCanonicalStop().catch(() => undefined);
                }
                if (activeVoiceEvidence?.requestSequence === requestSequence) {
                    setStatus(deliveryFailure.message, "error");
                }
                throw deliveryFailure;
            });
            deliveryTasks.push(task);
            if (!rt0EvidenceMode)
                void task.catch(() => undefined);
        };
        const result = await waitForVoiceEvents(requestSequence, sessionSequence, scheduleSegmentDelivery);
        const voiceAtBackendComplete = activeVoiceEvidence;
        const backendCompleteElapsed = voiceAtBackendComplete?.requestSequence === requestSequence
            ? performance.now() - voiceAtBackendComplete.startedAt
            : null;
        if (backendCompleteElapsed !== null) {
            const evidence = postMediaEvidence("backend_complete_received", backendCompleteElapsed, requestSequence);
            if (rt0EvidenceMode)
                await evidence;
            else
                void evidence.catch(() => undefined);
        }
        if (rt0EvidenceMode || localVoiceSession) {
            await Promise.all(deliveryTasks);
        }
        if (deliveryFailure)
            throw deliveryFailure;
        const voice = activeVoiceEvidence;
        if (voice?.requestSequence === requestSequence) {
            voice.responseComplete = true;
            if ((authorizedDeliveredParts.size > 0 || serverDeliveredSpeechObserved)
                && result.reply.trim().length <= 16_000)
                completedAuthorizedReply = result.reply.trim();
            await maybeFinalizeProviderPlayback(voice);
            if (voice.audioStartedEvidence) {
                await voice.audioStartedEvidence;
            }
            const avSyncEvidence = ensureAvSyncEvidence(voice);
            if (avSyncEvidence)
                void avSyncEvidence.catch(() => undefined);
        }
        await refreshSessionEvidence();
        terminalStatus = {
            text: `Вы: ${result.transcript} · Ответ: ${result.reply}`,
            kind: "ready",
        };
    }
    catch (error) {
        if (!finishAccepted) {
            await apiEvidenceJson("/api/voice/input/cancel", {}, requestSequence, sessionSequence).catch(() => undefined);
        }
        if (activeVoiceEvidence?.requestSequence === attemptedRequestSequence)
            activeVoiceEvidence = null;
        await refreshSessionEvidence();
        terminalStatus = {
            text: error instanceof Error ? error.message : "Ошибка голосового запроса",
            kind: "error",
        };
    }
    finally {
        resetMicrophoneUpload();
        voiceRequestInFlight = false;
        updateControls();
        if (terminalStatus && sessionState.backend.session_state === "active"
            && locallyFencedSessionSequence !== evidenceSessionSequence) {
            setStatus(terminalStatus.text, terminalStatus.kind);
        }
    }
};
export const captureOwnerPcm = async (complete) => {
    if (microphoneStarting || recording || voiceRequestInFlight || textRequestInFlight
        || sessionState.backend.session_state !== "active" || !localTextSession || localVoiceSession) {
        throw new Error("MIC_CAPTURE_UNAVAILABLE");
    }
    microphoneStarting = true;
    bufferedMicrophone = { chunks: [], complete };
    updateControls();
    try {
        await startMicrophone();
    }
    catch (error) {
        stopMicrophoneCapture();
        throw error;
    }
    finally {
        microphoneStarting = false;
        updateControls();
    }
};
export const finishOwnerPcm = () => {
    if (bufferedMicrophone) {
        if (recording)
            void finishMicrophoneTurn();
        else
            stopMicrophoneCapture();
    }
};
export const cancelOwnerPcm = () => {
    if (bufferedMicrophone)
        stopMicrophoneCapture();
};
export const ownerPcmSessionSequence = () => {
    return localTextSession && !localVoiceSession && sessionState.backend.session_state === "active"
        && locallyFencedSessionSequence !== evidenceSessionSequence ? evidenceSessionSequence : 0;
};
const toggleVoice = async () => {
    if (bufferedMicrophone || microphoneStarting)
        return;
    microphoneStarting = true;
    updateControls();
    try {
        if (recording) {
            await finishMicrophoneTurn();
        }
        else {
            if (rt0EvidenceMode && rt0PlaybackPending && !greetingPlaybackPending) {
                throw new Error("RT0_EVIDENCE_PLAYBACK_ACTIVE_USE_INTERRUPT");
            }
            clearInterruptedAnswer();
            if (voiceCommandScheduler.hasActivePlayback || providerPlaybackInFlight
                || greetingPlaybackPending) {
                if (!await interruptAvatar()) {
                    throw new Error("PROVIDER_STOP_UNCONFIRMED");
                }
                greetingPlaybackPending = false;
            }
            await startMicrophone();
        }
    }
    catch (error) {
        stopMicrophoneCapture();
        await cancelMicrophoneInput();
        if (sessionState.backend.session_state === "active") {
            setStatus(error instanceof Error ? error.message : "Ошибка микрофона", "error");
        }
    }
    finally {
        microphoneStarting = false;
        updateControls();
    }
};
const speak = async () => {
    const text = message.value.trim();
    if (!text)
        return;
    clearInterruptedAnswer();
    if (rt0EvidenceMode && rt0PlaybackPending) {
        setStatus("RT0 evidence: дождитесь окончания текущего playback или нажмите «Прервать».", "error");
        return;
    }
    const requestSequence = ++nextTextRequestSequence;
    textRequestInFlight = true;
    updateControls();
    let terminalStatus = null;
    try {
        const result = await apiEvidenceJson("/api/text/turn", { text }, requestSequence);
        message.value = "";
        await refreshSessionEvidence();
        terminalStatus = { text: `Ответ: ${result.reply}`, kind: "ready" };
    }
    catch (error) {
        terminalStatus = {
            text: error instanceof Error ? error.message : "Ошибка текстового разговора",
            kind: "error",
        };
    }
    finally {
        textRequestInFlight = false;
        updateControls();
        if (terminalStatus && sessionState.backend.session_state === "active"
            && locallyFencedSessionSequence !== evidenceSessionSequence) {
            setStatus(terminalStatus.text, terminalStatus.kind);
        }
    }
};
const confirmCanonicalStop = async () => {
    const acknowledgement = await api("/api/avatar/interrupt", sessionEndRequest());
    if (!acknowledgement || typeof acknowledgement !== "object"
        || !("ok" in acknowledgement) || acknowledgement.ok !== true) {
        throw new Error("CANONICAL_STOP_UNCONFIRMED");
    }
};
const performInterruptAvatar = async (recordEvidence = true) => {
    const voice = activeVoiceEvidence;
    const requestSequenceForEvidence = recordEvidence && voice?.audioStarted && !voice.interrupted
        ? voice.requestSequence : null;
    const interruptedAt = performance.now();
    if (voice)
        voice.interrupted = true;
    interruptEvidenceWatch = null;
    const observeConfirmedStop = () => {
        if (requestSequenceForEvidence !== null) {
            interruptEvidenceWatch = {
                requestSequence: requestSequenceForEvidence,
                startedAt: interruptedAt,
                silentFrames: 0,
            };
        }
    };
    setLocalAudioMuted(true);
    const playbackId = sessionState.playbackId;
    const playbackReady = activeClientControl?.interrupt_requires_playback_id
        ? playbackId !== null
        : true;
    const clientReady = !textRequestInFlight
        && sessionState.realtime.control
        && activeClientControl?.interrupt === true
        && playbackReady;
    const preparedInterrupt = activeClientControl?.prepared_interrupt ?? null;
    const providerStopRequired = providerPlaybackInFlight || voiceCommandScheduler.hasPendingPlayback;
    voiceDeliveryGeneration += 1;
    stopBrowserPlayback();
    voiceCommandScheduler.interrupt();
    providerPlaybackInFlight = false;
    const fastProviderStop = clientReady && preparedInterrupt
        ? dispatchClientCommand(preparedInterrupt)
        : null;
    try {
        if (serverEchoStopAvailable()) {
            await confirmCanonicalStop();
            rt0PlaybackPending = false;
            sessionState.setPlaybackId(null);
            greetingPlaybackPending = false;
            observeConfirmedStop();
            updateControls();
            await refreshSessionEvidence();
            return true;
        }
        if (providerStopRequired && !clientReady) {
            await confirmCanonicalStop();
            rt0PlaybackPending = false;
            sessionState.setPlaybackId(null);
            observeConfirmedStop();
            updateControls();
            await refreshSessionEvidence();
            return true;
        }
        const canonicalStop = voiceRequestInFlight
            ? confirmCanonicalStop()
            : null;
        void canonicalStop?.catch(() => undefined);
        if (fastProviderStop) {
            await fastProviderStop;
            if (canonicalStop)
                await canonicalStop;
            rt0PlaybackPending = false;
            sessionState.setPlaybackId(null);
            observeConfirmedStop();
            updateControls();
            await refreshSessionEvidence();
            return true;
        }
        if (canonicalStop)
            await canonicalStop;
        if (clientReady) {
            const command = await api("/api/avatar/client-interrupt", {
                playback_id: playbackId,
            });
            await dispatchClientCommand(command);
            rt0PlaybackPending = false;
            sessionState.setPlaybackId(null);
            observeConfirmedStop();
            updateControls();
            await refreshSessionEvidence();
            return true;
        }
        if (!voiceRequestInFlight) {
            await confirmCanonicalStop();
            rt0PlaybackPending = false;
            observeConfirmedStop();
            updateControls();
            await refreshSessionEvidence();
            return true;
        }
        if (canonicalStop) {
            rt0PlaybackPending = false;
            observeConfirmedStop();
            updateControls();
            await refreshSessionEvidence();
            return true;
        }
        await refreshSessionEvidence();
        return false;
    }
    catch (error) {
        interruptEvidenceWatch = null;
        broadcastSessionEgressFence();
        closePeerTransport();
        let cleanupFailed = false;
        try {
            await api("/api/session/revoke", sessionEndRequest());
        }
        catch {
            cleanupFailed = true;
        }
        if (cleanupFailed) {
            setStatus("PROVIDER_STOP_UNCONFIRMED: canonical cleanup pending", "error");
            await waitForCanonicalTerminal(new Set(["revoked", "closed"]), 45_000);
        }
        else {
            await syncStatus().catch(() => undefined);
        }
        const canonicalRevoked = ["revoked", "closed"].includes(sessionState.backend.session_state);
        const cause = error instanceof Error ? error.message : "PROVIDER_STOP_UNCONFIRMED";
        setStatus(!canonicalRevoked
            ? `PROVIDER_STOP_UNCONFIRMED_REVOKE_FAILED: ${cause}`
            : cleanupFailed
                ? `PROVIDER_STOP_UNCONFIRMED_CANONICAL_REVOKED_CLEANUP_PENDING: ${cause}`
                : `PROVIDER_STOP_UNCONFIRMED_SESSION_REVOKED: ${cause}`, "error");
        updateControls();
        return false;
    }
};
const interruptAvatar = (recordEvidence = true) => {
    if (interruptOperation)
        return interruptOperation;
    const operation = performInterruptAvatar(recordEvidence);
    interruptOperation = operation;
    updateControls();
    void operation.finally(() => {
        if (interruptOperation === operation) {
            interruptOperation = null;
            updateControls();
        }
    }).catch(() => undefined);
    return operation;
};
const interruptAndOfferResume = async () => {
    if (manualInterruptActionInFlight || interruptOperation)
        return;
    manualInterruptActionInFlight = true;
    interruptButton.textContent = "Останавливаю…";
    setStatus("Останавливаю звук: ожидаю подтверждённый STOP сервера Echo…");
    updateControls();
    try {
        const voice = activeVoiceEvidence;
        const replaying = resumedSpeechStartedAt !== null;
        const eligible = sessionState.backend.session_state === "active" && !!liveKitRoom && (replaying || (voice?.responseComplete === true && voice.audioStarted
            && resumeSourceRequest === voice.requestSequence && completedAuthorizedReply !== null));
        const sentences = replaying
            ? interruptedAnswerSentences
            : resumeSentences(completedAuthorizedReply ? [completedAuthorizedReply] : []);
        const elapsed = replaying
            ? performance.now() - (resumedSpeechStartedAt ?? performance.now())
            : voice?.audioStartedElapsed === null || voice?.audioStartedElapsed === undefined
                ? 0
                : voice.audibleDurationMillis;
        const offset = replaying ? resumeFromIndex : 0;
        const interrupted = await interruptAvatar();
        if (interrupted)
            greetingPlaybackPending = false;
        resumedSpeechStartedAt = null;
        if (interrupted && eligible && sentences.length > 0 && sessionState.backend.session_state === "active") {
            try {
                if (resumeSourceRequest === null)
                    throw new Error("RESUME_SOURCE_UNAVAILABLE");
                await api("/api/avatar/confirm-interruption", {
                    expected_session_sequence: evidenceSessionSequence,
                    request_sequence: resumeSourceRequest,
                });
                offerInterruptedAnswer(sentences, elapsed, offset);
                setStatus("Ответ остановлен. Можно продолжить сохранённый текст с выбранного предложения. "
                    + "Точное слово остановки D-ID не сообщает.", "ready");
            }
            catch (error) {
                clearInterruptedAnswer();
                setStatus(error instanceof Error ? `Продолжение недоступно: ${error.message}`
                    : "Продолжение не подтверждено сервером.", "error");
            }
        }
        else {
            clearInterruptedAnswer();
            if (interrupted) {
                setStatus("Ответ остановлен. Продолжение недоступно: нет подтверждённого полного голосового ответа.", "idle");
            }
        }
        updateControls();
    }
    finally {
        manualInterruptActionInFlight = false;
        interruptButton.textContent = "Прервать";
        updateControls();
    }
};
const resumeInterruptedAnswer = async () => {
    if (resumeRequestInFlight || resumeAnswerRow.hidden || sessionState.backend.session_state !== "active" || !liveKitRoom
        || !sessionState.realtime.control || recording || voiceRequestInFlight || textRequestInFlight) {
        return;
    }
    const index = Number(resumeAnswerFrom.value);
    const manualCursorOffset = resumeCursorEdited
        ? resumeWordOffset(resumeAnswerCursor.value, resumeAnswerCursor.selectionStart)
        : null;
    const text = manualCursorOffset === null
        ? replayTextFrom(interruptedAnswerSentences, index)
        : Array.from(resumeAnswerCursor.value).slice(manualCursorOffset).join("").trim();
    if (!text) {
        setStatus("Выберите предложение, с которого нужно продолжить ответ.", "error");
        return;
    }
    resumeRequestInFlight = true;
    const resumeClickedAt = performance.now();
    resumeAnswerButton.setAttribute("aria-busy", "true");
    resumeAnswerButton.textContent = "Готовлю продолжение…";
    setStatus("Продолжение запрошено: проверяю разрешение, синтезирую голос и отправляю в Echo…");
    updateControls();
    let prepared = null;
    try {
        if (resumeSourceRequest === null)
            throw new Error("RESUME_SOURCE_UNAVAILABLE");
        prepared = await api("/api/avatar/resume-answer", {
            expected_session_sequence: evidenceSessionSequence,
            request_sequence: resumeSourceRequest,
            sentence_index: index,
            ...(manualCursorOffset !== null ? { character_offset: manualCursorOffset } : {}),
        });
        await syncStatus();
        if (sessionState.backend.session_state !== "active") {
            throw new Error("INVALID_STATE_TRANSITION");
        }
        setLocalAudioMuted(false);
        if (prepared.client_command !== null) {
            await dispatchClientCommand(prepared.client_command);
            await api("/api/avatar/client-delivery-sent", {
                evidence_turn_sequence: prepared.evidence_turn_sequence,
                evidence_output_sequence: prepared.evidence_output_sequence,
            });
        }
        resumeFromIndex = index;
        resumedSpeechStartedAt = performance.now();
        providerPlaybackInFlight = true;
        resumeAnswerRow.hidden = true;
        const preparationMillis = Math.round(performance.now() - resumeClickedAt);
        setStatus(`Продолжение отправлено за ${preparationMillis} мс (без повторного LLM-запроса). `
            + "Начало звука зависит от Echo; полное воспроизведение ещё не подтверждено.", "ready");
    }
    catch (error) {
        if (prepared !== null) {
            closePeerTransport();
            let cleanupFailed = false;
            try {
                await api("/api/session/revoke", sessionEndRequest());
            }
            catch {
                cleanupFailed = true;
            }
            await syncStatus().catch(() => undefined);
            const canonicalRevoked = ["revoked", "closed"].includes(sessionState.backend.session_state);
            const cause = error instanceof Error ? error.message : "RESUME_DELIVERY_UNCONFIRMED";
            setStatus(!canonicalRevoked
                ? `RESUME_DELIVERY_UNCONFIRMED_REVOKE_FAILED: ${cause}`
                : cleanupFailed
                    ? `RESUME_DELIVERY_UNCONFIRMED_CANONICAL_REVOKED_CLEANUP_PENDING: ${cause}`
                    : `RESUME_DELIVERY_UNCONFIRMED_SESSION_REVOKED: ${cause}`, "error");
            updateControls();
            return;
        }
        setStatus(error instanceof Error ? error.message : "Не удалось продолжить ответ", "error");
    }
    finally {
        resumeRequestInFlight = false;
        resumeAnswerButton.textContent = RESUME_BUTTON_IDLE_LABEL;
        resumeAnswerButton.removeAttribute("aria-busy");
        updateControls();
    }
};
export const endSession = async (kind) => {
    if (!sessionEndRequest().expected_session_sequence) {
        closePeerTransport();
        setStatus("SESSION_GENERATION_UNKNOWN: завершение отклонено для защиты другой сессии", "error");
        return;
    }
    broadcastSessionEgressFence();
    closePeerTransport();
    let fenceError = null;
    if (kind === "close") {
        try {
            await api("/api/session/fence", sessionEndRequest());
        }
        catch (error) {
            fenceError = error instanceof Error ? error : new Error("CANONICAL_FENCE_FAILED");
        }
    }
    const connectionEvidenceError = kind === "revoke"
        ? null : fenceError ?? await tryFlushConnectionMediaEvidence();
    if (kind === "close" && !fenceError && rt0EvidenceMode && pendingAvSyncEvidence) {
        setStatus("RT0 evidence: завершаю ограниченный сбор A/V-sync перед закрытием…", "idle");
        await pendingAvSyncEvidence.catch(() => undefined);
    }
    try {
        await api(`/api/session/${kind}`, sessionEndRequest());
        await syncStatus();
        await refreshSessionEvidence();
        if (kind === "revoke") {
            setStatus(connectionEvidenceError
                ? `Доступ отозван. Connection evidence incomplete: ${connectionEvidenceError.message}`
                : "Доступ отозван. Сессию можно закрыть.", connectionEvidenceError ? "error" : "idle");
        }
        else {
            try {
                await downloadSessionEvidence();
                setStatus(connectionEvidenceError
                    ? `Сессия закрыта. Evidence snapshot сохранён. Connection evidence incomplete: ${connectionEvidenceError.message}`
                    : "Сессия закрыта. Evidence snapshot сохранён.", connectionEvidenceError ? "error" : "idle");
            }
            catch (exportError) {
                setStatus(exportError instanceof Error
                    ? `Сессия закрыта; evidence export: ${exportError.message}`
                    : "Сессия закрыта; evidence export failed", "error");
            }
        }
    }
    catch (error) {
        await syncStatus().catch(() => undefined);
        setStatus(error instanceof Error ? `${error.message}; повторите завершение` : "Ошибка завершения", "error");
    }
    finally {
        updateControls();
    }
};
const closeBackendOnUnload = () => {
    if (!backendSessionPresent() || !csrfToken)
        return;
    if (!sessionEndRequest().expected_session_sequence)
        return;
    broadcastSessionEgressFence();
    closePeerTransport();
    void runtimeFetch("/api/session/close", {
        method: "POST",
        headers: { "Content-Type": "application/json", "X-VPR-CSRF": csrfToken },
        body: JSON.stringify(sessionEndRequest()),
        credentials: "same-origin",
        cache: "no-store",
        keepalive: true,
    }).catch(() => undefined);
};
audienceSelect.addEventListener("change", () => {
    if (audienceSelect.value === "visitor" && !ownerCaptureReviewed) {
        audienceSelect.value = "owner";
        setStatus("Visitor-сессия доступна только после подтверждения Persona", "error");
    }
    else {
        setStatus(audienceSelect.value === "visitor"
            ? "Visitor preview: owner-reviewed личный контекст закрыт"
            : "Owner preview: reviewed owner context доступен каноническому runtime", "ready");
    }
    updateControls();
});
connectButton.addEventListener("click", () => void connectAvatar());
textConnectButton.addEventListener("click", () => void connectAvatar(true));
voiceConnectButton.addEventListener("click", () => void connectAvatar(false, true));
audioUnlockButton.addEventListener("click", () => void unlockAudioPlayback());
speakButton.addEventListener("click", () => void speak());
interruptButton.addEventListener("click", () => void interruptAndOfferResume());
resumeAnswerButton.addEventListener("click", () => void resumeInterruptedAnswer());
resumeAnswerCursor.addEventListener("mouseup", () => { resumeCursorEdited = true; });
resumeAnswerCursor.addEventListener("keyup", () => { resumeCursorEdited = true; });
resumeAnswerFrom.addEventListener("change", () => { resumeCursorEdited = false; });
revokeButton.addEventListener("click", () => void endSession("revoke"));
closeButton.addEventListener("click", () => void endSession("close"));
voiceButton.addEventListener("click", () => void toggleVoice());
microphoneSelect.addEventListener("change", () => {
    void switchRecordingMicrophone(microphoneSelect.value.trim());
});
microphoneRefreshButton.addEventListener("click", () => void discoverMicrophones());
window.addEventListener("pagehide", closeBackendOnUnload);
void api("/api/bootstrap")
    .then(async (bootstrap) => {
    csrfToken = bootstrap.csrf_token;
    publishBootstrap(csrfToken);
    egressEnabled = bootstrap.egress_enabled;
    rt0EvidenceMode = bootstrap.rt0_evidence_mode === true;
    rt1LocalExperimentEnabled = bootstrap.rt1_local_experiment_enabled === true;
    const initialStatus = await syncStatus();
    resolveInitialOwnerStatus(initialStatus);
    ownerCaptureReviewed = sessionState.backend.owner_context_state === "reviewed";
    if (sessionState.backend.session_audience)
        audienceSelect.value = sessionState.backend.session_audience;
    if (sessionState.backend.session_audience !== "visitor") {
        await ownerCapture.refresh();
    }
    else {
        personaPanel.hidden = true;
    }
    if (!egressEnabled) {
        setStatus(sessionState.backend.text_egress === "permitted"
            ? "Видео недоступно. Текстовый и голосовой режимы зависят от готовности соответствующих провайдеров."
            : "Egress выключен на backend", "error");
    }
    else if (backendSessionPresent()) {
        setStatus("Найдена незакрытая сессия — доступно безопасное завершение", "error");
    }
    else if (!ownerCaptureReviewed) {
        setStatus("Сначала создайте и подтвердите Persona");
    }
    else {
        setStatus("Persona подтверждена. Готов к подключению", "ready");
    }
    updateControls();
    bootstrapComplete = true;
    void import("./tts-selector.js").catch(() => {
        const feedback = document.getElementById("tts-switch-status");
        if (feedback)
            feedback.textContent = "Не удалось загрузить настройки озвучивания.";
    });
    const referenceCaptureModuleUrl = "/reference-capture.js";
    void import(referenceCaptureModuleUrl).catch(() => {
        const voice = document.getElementById("voice-reference-status");
        const appearance = document.getElementById("appearance-reference-status");
        for (const field of [voice, appearance]) {
            if (field) {
                field.textContent = "Не удалось загрузить обработчик reference.";
                field.dataset.state = "error";
            }
        }
    });
})
    .catch((error) => setStatus(error instanceof Error ? error.message : "Ошибка bootstrap", "error"));
