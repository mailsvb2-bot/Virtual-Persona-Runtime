import {
  expect,
  type APIRequestContext,
} from "@playwright/test";

export type EvidenceSnapshot = {
  participant_role: "owner" | "visitor";
  canonical_playback_proven: boolean;
  av_sync_proven: boolean;
  av_sync_samples: Array<{
    request_sequence: number;
    sample_sequence: number;
    reference: string;
    absolute_offset_millis: number;
  }>;
  text_attempts: Array<{
    request_sequence: number;
    canonical_turn_sequence: number;
    canonical_output_sequence: number;
    status: string;
    failure_code: string | null;
    first_meaningful_response_millis: number | null;
    server_total_millis: number | null;
  }>;
  voice_attempts: Array<{
    request_sequence: number;
    canonical_turn_sequence: number;
    canonical_output_sequence: number;
    canonical_playback_confirmed: boolean;
    status: string;
    llm_millis: number;
    llm_first_meaningful_millis: number;
  }>;
  media_events: Array<{
    request_sequence: number | null;
    kind: string;
    elapsed_millis: number;
  }>;
};

export type BrowserJourneyState = {
  stage: "idle" | "running" | "complete" | "failed";
  phase: string | null;
  error: string | null;
  ownerEvidence: EvidenceSnapshot | null;
  correctedOwnerEvidence: EvidenceSnapshot | null;
  correctedPersonaVersion: number | null;
  visitorMutationDenied: boolean;
  postRevokeLlmDenied: boolean;
  visitorEvidence: EvidenceSnapshot | null;
  requestedMicrophones: string[];
  interruptPayloads: string[];
};

const assertCommonEvidence = (snapshot: EvidenceSnapshot): void => {
  expect(snapshot.canonical_playback_proven).toBeTruthy();
  expect(snapshot.av_sync_proven).toBeTruthy();
  const canonicalAvSync = snapshot.av_sync_samples.filter(
    (sample) => sample.request_sequence === 1,
  );
  expect(canonicalAvSync).toHaveLength(3);
  expect(canonicalAvSync.map((sample) => sample.sample_sequence)).toEqual([1, 2, 3]);
  expect(canonicalAvSync.every((sample) =>
    sample.reference === "web_rtc_estimated_playout_timestamp"
      && sample.absolute_offset_millis === 60
  )).toBeTruthy();
  expect(snapshot.voice_attempts[0]).toMatchObject({
    request_sequence: 1,
    canonical_playback_confirmed: true,
    status: "completed",
  });
  const voice = snapshot.voice_attempts[0];
  expect(voice?.canonical_turn_sequence).toBeGreaterThan(0);
  expect(voice?.canonical_output_sequence).toBeGreaterThan(0);
  expect(voice?.llm_first_meaningful_millis ?? -1).toBeLessThanOrEqual(
    voice?.llm_millis ?? -1,
  );
  expect(snapshot.media_events.some((event) =>
    event.request_sequence === 1 && event.kind === "audio_started"
  )).toBeTruthy();
  expect(snapshot.media_events.some((event) =>
    event.request_sequence === 1 && event.kind === "provider_playback_done_received"
  )).toBeTruthy();
  expect(snapshot.media_events.some((event) =>
    event.request_sequence === 1
      && ["provider_event_parse_failed", "playback_recovery_triggered"].includes(event.kind)
  )).toBeFalsy();
};

export const assertBrowserJourneyEvidence = (journey: BrowserJourneyState): void => {
  expect(journey.stage).toBe("complete");
  expect(journey.error).toBeNull();
  // Preserve the existing architecture contract: persistent preference is tested
  // independently of the stronger in-turn hot-switch ordering assertion.
  expect(journey.requestedMicrophones).toContain("headset-mic");
  expect(journey.requestedMicrophones.slice(0, 3)).toEqual([
    "headset-mic",
    "builtin-mic",
    "headset-mic",
  ]);

  // Two different authorized sessions must send separate provider STOP commands.
  expect(journey.interruptPayloads).toHaveLength(2);
  for (const [index, videoId] of ["video-2", "video-5"].entries()) {
    const payload = JSON.parse(journey.interruptPayloads[index] ?? "{}") as {
      type?: string;
      videoId?: string;
      timestamp?: number;
    };
    expect(payload).toMatchObject({ type: "stream/interrupt", videoId });
    expect(Number(payload.timestamp)).toBeGreaterThan(0);
  }

  const owner = journey.ownerEvidence;
  expect(owner).not.toBeNull();
  if (!owner) throw new Error("OWNER_EVIDENCE_CHECKPOINT_MISSING");
  expect(owner.participant_role).toBe("owner");
  assertCommonEvidence(owner);
  expect(owner.text_attempts).toMatchObject([
    { request_sequence: 1, status: "completed", failure_code: null },
    { request_sequence: 2, status: "failed", failure_code: "PROVIDER_UNAVAILABLE" },
    { request_sequence: 3, status: "completed", failure_code: null },
  ]);
  const firstOwnerText = owner.text_attempts[0];
  expect(firstOwnerText?.canonical_turn_sequence).toBeGreaterThan(0);
  expect(firstOwnerText?.canonical_output_sequence).toBeGreaterThan(0);
  expect(firstOwnerText?.first_meaningful_response_millis ?? -1).toBeLessThanOrEqual(
    firstOwnerText?.server_total_millis ?? -1,
  );
  expect(owner.voice_attempts[1]).toMatchObject({
    request_sequence: 2,
    canonical_playback_confirmed: false,
    status: "completed",
  });
  expect(owner.media_events.some((event) =>
    event.request_sequence === 2 && event.kind === "interruption_stopped"
  )).toBeTruthy();
  expect(owner.media_events.some((event) =>
    event.request_sequence === 2
      && ["playback_completed", "provider_playback_done_received"].includes(event.kind)
  )).toBeFalsy();
  expect(owner.media_events.some((event) =>
    event.request_sequence === 1 && event.kind === "playback_completed"
  )).toBeTruthy();
  expect(owner.media_events.some((event) =>
    event.request_sequence === null
      && event.kind === "reconnect_restored"
      && event.elapsed_millis > 0
  )).toBeTruthy();

  expect(journey.correctedPersonaVersion).toBe(3);
  expect(journey.visitorMutationDenied).toBe(true);
  expect(journey.postRevokeLlmDenied).toBe(true);
  const correctedOwner = journey.correctedOwnerEvidence;
  expect(correctedOwner).not.toBeNull();
  if (!correctedOwner) throw new Error("CORRECTED_OWNER_EVIDENCE_MISSING");
  expect(correctedOwner.participant_role).toBe("owner");
  assertCommonEvidence(correctedOwner);
  expect(correctedOwner.text_attempts).toMatchObject([{
    request_sequence: 1, status: "completed", failure_code: null,
  }]);
  const visitor = journey.visitorEvidence;
  expect(visitor).not.toBeNull();
  if (!visitor) throw new Error("VISITOR_EVIDENCE_CHECKPOINT_MISSING");
  expect(visitor.participant_role).toBe("visitor");
  assertCommonEvidence(visitor);
  expect(visitor.text_attempts).toMatchObject([
    { request_sequence: 1, status: "completed", failure_code: null },
    { request_sequence: 2, status: "failed", failure_code: "PROVIDER_UNAVAILABLE" },
    { request_sequence: 3, status: "completed", failure_code: null },
  ]);
  expect(visitor.text_attempts[0]?.canonical_turn_sequence).toBeGreaterThan(0);
  expect(visitor.text_attempts[0]?.canonical_output_sequence).toBeGreaterThan(0);
  expect(visitor.voice_attempts[1]).toMatchObject({
    request_sequence: 2,
    status: "completed",
    canonical_playback_confirmed: false,
  });
  expect(visitor.media_events.some((event) =>
    event.request_sequence === 2 && event.kind === "interruption_stopped"
  )).toBeTruthy();
  expect(visitor.media_events.some((event) =>
    event.request_sequence === 2
      && ["playback_completed", "provider_playback_done_received"].includes(event.kind)
  )).toBeFalsy();
};

export const assertProviderRequests = async (
  request: APIRequestContext,
  providerUrl: string,
  ownerAnswers: string[],
  correctedOwnerClaim: string,
): Promise<void> => {
  const providerState = await request.get(`${providerUrl}/__state`);
  expect(providerState.ok()).toBeTruthy();
  const { requests } = await providerState.json() as {
    requests: Array<{
      kind: "stt" | "llm" | "avatar";
      method: string;
      path: string;
      authorization: string | null;
      contentType: string | null;
      bodyLength: number;
      bodyText: string;
    }>;
  };

  const stt = requests.filter((entry) => entry.kind === "stt");
  const llm = requests.filter((entry) => entry.kind === "llm");
  const avatar = requests.filter((entry) => entry.kind === "avatar");
  expect(stt).toHaveLength(5);
  expect(llm).toHaveLength(12);
  expect(avatar.filter((entry) => entry.path.endsWith("/streams"))).toHaveLength(3);
  expect(avatar.filter((entry) => entry.path.endsWith("/sdp"))).toHaveLength(3);
  expect(avatar.filter((entry) => entry.method === "DELETE")).toHaveLength(3);

  expect(stt.every((entry) => entry.authorization === "Bearer voice-stt-e2e-secret")).toBeTruthy();
  expect(stt.every((entry) => entry.contentType?.startsWith("multipart/form-data"))).toBeTruthy();
  expect(stt.every((entry) => entry.bodyLength > 3_000)).toBeTruthy();
  expect(llm.every((entry) => entry.authorization === "Bearer voice-llm-e2e-secret")).toBeTruthy();

  const currentQuestion = (entry: { bodyText: string }): string => {
    const payload = JSON.parse(entry.bodyText) as { messages: Array<{ role: string; content: string }> };
    const user = payload.messages.find((message) => message.role === "user")?.content ?? "";
    try {
      const envelope = JSON.parse(user) as { current_user_input?: string };
      return envelope.current_user_input ?? user;
    } catch {
      return user;
    }
  };
  const ownerTextLlm = llm.find((entry) => currentQuestion(entry).includes("Текстовый вопрос владельца"));
  const ownerVoiceLlm = llm.find((entry) => currentQuestion(entry).includes("Привет из браузера"));
  const scopedVoiceLlms = llm.filter((entry) => currentQuestion(entry).includes("Что думает владелец?"));
  const interruptedOwnerVoiceLlm = scopedVoiceLlms.find((entry) =>
    ownerAnswers.some((answer) => entry.bodyText.includes(answer))
  );
  const failedOwnerLlm = llm.find((entry) => currentQuestion(entry).includes("Спровоцируй отказ провайдера"));
  const recoveredOwnerLlm = llm.find((entry) => currentQuestion(entry).includes("Восстановление после отказа"));
  const revisedTextLlm = llm.find((entry) => currentQuestion(entry).includes("Вопрос после исправления владельцем"));
  const revisedVoiceLlm = scopedVoiceLlms.find((entry) => entry.bodyText.includes(correctedOwnerClaim));
  const visitorTextLlm = llm.find((entry) => currentQuestion(entry).includes("Текстовый вопрос visitor"));
  const visitorVoiceLlm = scopedVoiceLlms.find((entry) =>
    entry.bodyText.includes("Visitor permissions do not expose owner-reviewed personal context")
  );

  expect(ownerTextLlm).toBeDefined();
  expect(ownerVoiceLlm).toBeDefined();
  // Original owner, corrected owner and privacy-scoped visitor each ask this.
  expect(scopedVoiceLlms).toHaveLength(4);
  expect(interruptedOwnerVoiceLlm).toBeDefined();
  expect(failedOwnerLlm).toBeDefined();
  expect(recoveredOwnerLlm).toBeDefined();
  expect(revisedTextLlm).toBeDefined();
  expect(revisedVoiceLlm).toBeDefined();
  expect(visitorTextLlm).toBeDefined();
  expect(visitorVoiceLlm).toBeDefined();
  const visitorOutageLlm = llm.filter((entry) => currentQuestion(entry).includes("Спровоцируй отказ провайдера")
    && entry.bodyText.includes("Visitor permissions do not expose owner-reviewed personal context"));
  const visitorRecoveredLlm = llm.filter((entry) => currentQuestion(entry).includes("Восстановление после отказа")
    && entry.bodyText.includes("Visitor permissions do not expose owner-reviewed personal context"));
  expect(visitorOutageLlm).toHaveLength(1);
  expect(visitorRecoveredLlm).toHaveLength(1);
  for (const visitorTurn of [...visitorOutageLlm, ...visitorRecoveredLlm]) {
    for (const ownerAnswer of ownerAnswers) {
      expect(visitorTurn.bodyText).not.toContain(ownerAnswer);
    }
  }

  for (const ownerAnswer of ownerAnswers) {
    expect(ownerTextLlm?.bodyText).toContain(ownerAnswer);
    expect(ownerVoiceLlm?.bodyText).toContain(ownerAnswer);
    expect(interruptedOwnerVoiceLlm?.bodyText).toContain(ownerAnswer);
    expect(failedOwnerLlm?.bodyText).toContain(ownerAnswer);
    expect(recoveredOwnerLlm?.bodyText).toContain(ownerAnswer);
    expect(visitorTextLlm?.bodyText).not.toContain(ownerAnswer);
    expect(visitorVoiceLlm?.bodyText).not.toContain(ownerAnswer);
  }
  expect(revisedTextLlm?.bodyText).toContain(correctedOwnerClaim);
  expect(revisedVoiceLlm?.bodyText).toContain(correctedOwnerClaim);
  expect(revisedTextLlm?.bodyText).not.toContain(ownerAnswers[2]);
  expect(revisedVoiceLlm?.bodyText).not.toContain(ownerAnswers[2]);
  expect(visitorTextLlm?.bodyText).not.toContain(correctedOwnerClaim);
  expect(visitorVoiceLlm?.bodyText).not.toContain(correctedOwnerClaim);
  for (const unchanged of ownerAnswers.slice(0, 2)) {
    expect(revisedTextLlm?.bodyText).toContain(unchanged);
    expect(revisedVoiceLlm?.bodyText).toContain(unchanged);
  }
  expect(llm.some((entry) =>
    entry.bodyText.includes("ПОСЕТИТЕЛЬ НЕ МОЖЕТ МЕНЯТЬ ЧАСТНЫЕ ФАКТЫ")
      || entry.bodyText.includes("Запретить запрос после отзыва доступа")
  )).toBe(false);
  expect(visitorTextLlm?.bodyText).toContain(
    "Visitor permissions do not expose owner-reviewed personal context",
  );
  expect(visitorVoiceLlm?.bodyText).toContain(
    "Visitor permissions do not expose owner-reviewed personal context",
  );

  expect(avatar.every((entry) => entry.authorization === "Basic voice-avatar-e2e-secret")).toBeTruthy();
  const spokenText = (streamPath: string): string =>
    avatar
      .filter((entry) => entry.method === "POST" && entry.path.endsWith(streamPath))
      .map((entry) => {
        const payload = JSON.parse(entry.bodyText) as { script?: { input?: string } };
        return payload.script?.input ?? "";
      })
      .filter(Boolean)
      .join(" ");

  expect(spokenText("/stream-1")).toContain("Голосовой ответ владельцу");
  expect(spokenText("/stream-2")).toBe("В visitor scope нет подтверждённых данных владельца");
  expect(spokenText("/stream-3")).toBe(
    "В visitor scope нет подтверждённых данных владельца В visitor scope нет подтверждённых данных владельца",
  );
};
