// Selected from #324: browser lifecycle regression, not provider STOP proof.
import { expect, test, type Page } from "@playwright/test";
import { assertStoppedVoiceTransport } from "./rt1-voice-transport-contract.js";

async function stubVisitorMicrophone(page: Page) {
  await page.addInitScript(() => {
    const win = window as typeof window & { LivekitClient?: unknown; __fakeProcessor?: { port: { onmessage: ((event: {data: Float32Array}) => void) | null } } };
    class FakeRoom {
      on(): FakeRoom { return this; }
      async connect(): Promise<void> {}
      async disconnect(): Promise<void> {}
    }
    win.LivekitClient = { Room: FakeRoom, RoomEvent: {} };
    // Make the unrelated audio-unlock action deterministic and awaitable.
    Object.defineProperty(HTMLMediaElement.prototype, "play", { configurable: true, value: async () => {} });
    const navigatorWithMedia = navigator as Navigator & { mediaDevices: { getUserMedia: () => Promise<unknown> } };
    Object.defineProperty(navigatorWithMedia, "mediaDevices", {
      configurable: true,
      value: { getUserMedia: async () => ({ getTracks: () => [{ stop: () => {} }] }) },
    });
    class FakeContext {
      sampleRate = 16000;
      destination = {};
      audioWorklet = { addModule: async () => {} };
      createMediaStreamSource(): { connect: () => void; disconnect: () => void } {
        return { connect: () => {}, disconnect: () => {} };
      }
      async close(): Promise<void> {}
    }
    (win as unknown as { AudioContext: unknown }).AudioContext = FakeContext;
    (win as unknown as { AudioWorkletNode: unknown }).AudioWorkletNode = class {
      port = { onmessage: null as ((event: {data: Float32Array}) => void) | null };
      constructor() { win.__fakeProcessor = this; }
      connect(): void {}
      disconnect(): void {}
    };
  });
}

test("visitor microphone stays disabled during pending voice and unconfirmed remote STOP", async ({ page }) => {
  await stubVisitorMicrophone(page);
  await page.route("**/api/bootstrap", (route) =>
    route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({csrf_token: "test"}) }));
  await page.route("**/api/rt1/visitor/start", (route) =>
    route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({
      session_id: "voice-visitor", voice_enabled: true,
      signal: {transport: {kind: "live_kit", server_url: "wss://example.test", token: "scoped"}},
    }) }));
  let voiceRequests = 0;
  let interrupts = 0;
  await page.route("**/api/rt1/visitor/interrupt", (route) => {
    interrupts += 1;
    return route.fulfill({
      status: 200, contentType: "application/json",
      body: JSON.stringify({ ok: true, remote_video_stop_confirmed: false }),
    });
  });
  let release: (() => void) | null = null;
  await page.route("**/api/rt1/visitor/voice", async (route) => {
    voiceRequests += 1;
    await new Promise<void>((resolve) => { release = resolve; });
    await route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({transcript: "Привет", reply: "Здравствуйте"}) });
  });
  await page.route("**/api/rt1/visitor/status", (route) =>
    route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({active: true}) }));
  await page.route("**/api/rt1/visitor/close", (route) =>
    route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({ok: true, remote_stop_confirmed: true}) }));

  await page.goto("/rt1");
  await page.locator("#visitor-token").fill("invite");
  await page.locator("#consent").check();
  await page.locator("#join").click();
  await expect(page.locator("#speak")).toBeEnabled();
  await page.locator("#speak").click();
  await expect(page.locator("#speak")).toHaveText("Отправить речь");
  await page.evaluate(() => {
    const win = window as typeof window & { __fakeProcessor?: {port: {onmessage: ((event: {data: Float32Array}) => void) | null}} };
    win.__fakeProcessor?.port.onmessage?.({data: new Float32Array([0.1, 0.2])});
  });
  await page.locator("#speak").click();
  await expect.poll(() => voiceRequests).toBe(1);
  await expect(page.locator("#speak")).toBeDisabled();
  // A separate busy() action must not override the pending voice-turn lock.
  await page.locator("#unlock-audio").click();
  await expect(page.locator("#status")).toContainText("Воспроизведение звука разрешено");
  await expect(page.locator("#speak")).toBeDisabled();
  await page.locator("#interrupt").click();
  await expect.poll(() => interrupts).toBe(1);
  await expect(page.locator("#status")).toContainText("Ответ прерван");
  (release as (() => void) | null)?.();
  await expect(page.locator("#speak")).toBeEnabled();
  await expect(page.locator("#status")).toContainText("Ответ прерван");
  expect(voiceRequests).toBe(1);

  // A dropped voice response is also ambiguous. Closing remains available,
  // but neither another recording nor a typed question can start.
  await page.unroute("**/api/rt1/visitor/voice");
  await page.route("**/api/rt1/visitor/voice", route => {
    voiceRequests++;
    return route.fulfill({ status: 504, json: { code: "PROVIDER_TIMEOUT" } });
  });
  await page.locator("#speak").click();
  await expect(page.locator("#speak")).toHaveText("Отправить речь");
  await page.evaluate(() => {
    const win = window as typeof window & { __fakeProcessor?: {port: {onmessage: ((event: {data: Float32Array}) => void) | null}} };
    win.__fakeProcessor?.port.onmessage?.({data: new Float32Array([0.1, 0.2])});
  });
  await page.locator("#speak").click();
  await expect(page.locator("#status")).toContainText("Ответ не подтверждён");
  await expect(page.locator("#speak")).toBeDisabled();
  await expect(page.locator("#send-text")).toBeDisabled();
  expect(voiceRequests).toBe(2);

  // STOP without a receipt is not a successful close. Keep retry available,
  // but do not allow a fresh microphone turn on the uncertain remote session.
  await page.unroute("**/api/rt1/visitor/close");
  await page.route("**/api/rt1/visitor/close", (route) =>
    route.fulfill({ status: 502, contentType: "application/json", body: JSON.stringify({ code: "RT1_REMOTE_STOP_UNCONFIRMED" }) }));
  await page.locator("#leave").click();
  await expect(page.locator("#leave")).toBeEnabled();
  await expect(page.locator("#speak")).toBeDisabled();
  await expect(page.locator("#status")).toContainText("RT1_REMOTE_STOP_UNCONFIRMED");
  expect(voiceRequests).toBe(2);
});


test("confirmed STOP releases a hung voice request without reopening its old session", async ({ page }) => {
  await stubVisitorMicrophone(page);
  await page.route("**/api/bootstrap", route => route.fulfill({ json: { csrf_token: "test" } }));
  await page.route("**/api/rt1/visitor/status", route => route.fulfill({ json: { active: true } }));
  let joins = 0;
  await page.route("**/api/rt1/visitor/start", route => route.fulfill({ json: {
    session_id: "visitor-" + ++joins, voice_enabled: true,
    signal: { transport: { kind: "live_kit", server_url: "wss://example.test", token: "scoped" } },
  } }));
  const voiceSessions: string[] = [];
  let releaseOld!: () => void;
  const oldResponse = new Promise<void>(resolve => { releaseOld = resolve; });
  await page.route("**/api/rt1/visitor/voice", async route => {
    const id = route.request().postDataJSON().session_id;
    voiceSessions.push(id);
    if (id === "visitor-1") {
      await oldResponse;
      await route.fulfill({ status: 504, json: { code: "OLD_VOICE_TIMEOUT" } }).catch(() => {});
    } else {
      await route.fulfill({ json: { transcript: "Новый вопрос", reply: "Новый ответ" } });
    }
  });
  const closeSessions: string[] = [];
  await page.route("**/api/rt1/visitor/close", route => {
    closeSessions.push(route.request().postDataJSON().session_id);
    return closeSessions.length === 1
      ? route.fulfill({ status: 502, json: { code: "RT1_REMOTE_STOP_UNCONFIRMED" } })
      : route.fulfill({ json: { active: false, remote_stop_confirmed: true } });
  });
  await page.route("**/api/rt1/visitor/interrupt", route => route.fulfill({
    json: { ok: true, remote_video_stop_confirmed: true },
  }));

  const speak = page.locator("#speak");
  const join = page.locator("#join");
  const leave = page.locator("#leave");
  const status = page.locator("#status");
  const send = async () => {
    await speak.click();
    await expect(speak).toHaveText("Отправить речь");
    await page.evaluate(() => {
      const fixture = window as typeof window & {
        __fakeProcessor?: { port: { onmessage: ((event: { data: Float32Array }) => void) | null } };
      };
      fixture.__fakeProcessor?.port.onmessage?.({ data: new Float32Array([0.1, 0.2]) });
    });
    await speak.click();
  };
  await page.goto("/rt1");
  await page.locator("#visitor-token").fill("invite");
  await page.locator("#consent").check();
  await join.click();
  const oldVoiceRequest = page.waitForRequest(request =>
    request.url().endsWith("/api/rt1/visitor/voice") && request.method() === "POST",
  );
  await send();
  const submittedVoice = await oldVoiceRequest;
  await expect.poll(() => voiceSessions.slice()).toEqual(["visitor-1"]);
  await leave.click();
  // The pending browser fetch is really cancelled even though the provider
  // response remains intentionally hung. No HTTP 409 can reach this caller.
  expect(await submittedVoice.response()).toBeNull();
  await assertStoppedVoiceTransport(submittedVoice);
  await expect(status).toContainText("RT1_REMOTE_STOP_UNCONFIRMED");
  await expect(leave).toBeEnabled();
  await expect(join).toBeDisabled();
  await expect(speak).toBeDisabled();
  await expect(page.locator("#send-text")).toBeDisabled();

  await leave.click();
  await expect(status).toContainText("остановка аудио и видео подтверждена");
  expect(closeSessions).toEqual(["visitor-1", "visitor-1"]);
  await join.click();
  await expect(speak).toBeEnabled();
  await send();
  await expect(page.locator("#speech-result")).toContainText("Новый ответ");
  releaseOld();
  expect(voiceSessions).toEqual(["visitor-1", "visitor-2"]);

  await page.locator("#interrupt").click();
  await expect(status).toContainText("Удалённая остановка аудио и видео подтверждена");
  await expect(speak).toBeDisabled();
  await expect(page.locator("#send-text")).toBeDisabled();
  await expect(leave).toBeEnabled();
  await leave.click();
  await expect(status).toContainText("Звонок завершён");
  expect(closeSessions).toEqual(["visitor-1", "visitor-1", "visitor-2"]);
});

test("a hung STOP response restores retry without reopening the old session", async ({ page }) => {
  await stubVisitorMicrophone(page);
  await page.clock.install();
  await page.route("**/api/bootstrap", route => route.fulfill({ json: { csrf_token: "test" } }));
  let joins = 0;
  await page.route("**/api/rt1/visitor/start", route => route.fulfill({
    json: { session_id: "visitor-" + ++joins, voice_enabled: false,
      signal: { transport: { kind: "live_kit", server_url: "wss://example.test", token: "scoped" } } },
  }));
  await page.route("**/api/rt1/visitor/status", route => route.fulfill({ json: { active: true } }));
  const closeIDs: string[] = [];
  let releaseOld!: () => void;
  const oldReceipt = new Promise<void>(resolve => { releaseOld = resolve; });
  await page.route("**/api/rt1/visitor/close", async route => {
    closeIDs.push(route.request().postDataJSON().session_id);
    if (closeIDs.length === 1) {
      await oldReceipt;
      await route.fulfill({ status: 504, json: { code: "OLD_STOP_RESPONSE" } }).catch(() => {});
    } else {
      await route.fulfill({ json: { active: false, remote_stop_confirmed: true } });
    }
  });
  const status = page.locator("#status"), join = page.locator("#join"), leave = page.locator("#leave");
  try {
    await page.goto("/rt1");
    await page.locator("#visitor-token").fill("invite");
    await page.locator("#consent").check();
    await join.click();
    await expect(leave).toBeEnabled();
    await leave.click();
    await expect.poll(() => closeIDs.slice()).toEqual(["visitor-1"]);
    await expect(leave).toBeDisabled();
    await page.clock.fastForward(30_001);
    await expect(status).toContainText("Подтверждение остановки не получено");
    await expect(leave).toBeEnabled();
    await expect(join).toBeDisabled();
    await expect(page.locator("#send-text")).toBeDisabled();
    await leave.click();
    await expect(status).toContainText("Звонок завершён");
    expect(closeIDs).toEqual(["visitor-1", "visitor-1"]);
    await join.click();
    await expect(page.locator("#send-text")).toBeEnabled();
    releaseOld();
    await expect(status).not.toContainText("OLD_STOP_RESPONSE");
  } finally { releaseOld(); }
});

test("late WebRTC offer resolution after pagehide never submits SDP or ICE", async ({ page }) => {
  await page.addInitScript(() => {
    const win = window as typeof window & { __completeRemote?: () => void };
    class DeferredPeer {
      localDescription = { type: "answer", sdp: "local-answer" };
      iceGatheringState = "complete";
      connectionState = "new";
      onicecandidate: ((event: unknown) => void) | null = null;
      ontrack: ((event: unknown) => void) | null = null;
      onconnectionstatechange: (() => void) | null = null;
      async setRemoteDescription(): Promise<void> {
        await new Promise<void>((resolve) => { win.__completeRemote = resolve; });
      }
      async createAnswer(): Promise<{ type: string; sdp: string }> {
        return { type: "answer", sdp: "local-answer" };
      }
      async setLocalDescription(): Promise<void> {}
      close(): void { this.connectionState = "closed"; }
    }
    (win as unknown as { RTCPeerConnection: unknown }).RTCPeerConnection = DeferredPeer;
    Object.defineProperty(HTMLMediaElement.prototype, "play", {
      configurable: true, value: async () => {},
    });
  });
  await page.route("**/api/bootstrap", route =>
    route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({ csrf_token: "test" }) }));
  await page.route("**/api/rt1/visitor/start", route =>
    route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({
      session_id: "revoked-before-answer", voice_enabled: true, diagnostic_rtp: true,
      signal: { transport: { kind: "web_rtc", offer: { type: "offer", sdp: "remote-offer" }, ice_servers: [] } },
    }) }));
  let answers = 0;
  let ice = 0;
  await page.route("**/api/rt1/visitor/answer", route => {
    answers += 1;
    return route.fulfill({ status: 200, contentType: "application/json", body: "{}" });
  });
  await page.route("**/api/rt1/visitor/ice", route => {
    ice += 1;
    return route.fulfill({ status: 200, contentType: "application/json", body: "{}" });
  });
  await page.route("**/api/rt1/visitor/close", route =>
    route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({ remote_stop_confirmed: true }) }));
  await page.goto("/rt1");
  await page.locator("#visitor-token").fill("scoped-invite");
  await page.locator("#consent").check();
  await page.locator("#join").click();
  await expect.poll(() => page.evaluate(() =>
    typeof (window as typeof window & { __completeRemote?: () => void }).__completeRemote
  )).toBe("function");
  // START alone must not expose microphone capture before SDP acceptance.
  await expect(page.locator("#speak")).toBeDisabled();
  await page.evaluate(() => window.dispatchEvent(new Event("pagehide")));
  await page.evaluate(() =>
    (window as typeof window & { __completeRemote?: () => void }).__completeRemote?.()
  );
  await expect(page.locator("#status")).toContainText("отозвана");
  expect(answers).toBe(0);
  expect(ice).toBe(0);
});


test("pagehide while START is pending attempts late sender STOP without connecting media", async ({ page }) => {
  await page.addInitScript(() => {
    const win = window as typeof window & { __peerConstructed?: boolean };
    win.__peerConstructed = false;
    class FakePeer {
      iceGatheringState = "complete";
      connectionState = "connected";
      localDescription = { type: "answer", sdp: "valid-fake-answer" };
      onicecandidate: ((event: unknown) => void) | null = null;
      ontrack: ((event: unknown) => void) | null = null;
      onconnectionstatechange: (() => void) | null = null;
      constructor() { win.__peerConstructed = true; }
      async setRemoteDescription(): Promise<void> {}
      async createAnswer(): Promise<{ type: string; sdp: string }> {
        return { type: "answer", sdp: "valid-fake-answer" };
      }
      async setLocalDescription(): Promise<void> {}
      close(): void { this.connectionState = "closed"; }
    }
    (win as unknown as { RTCPeerConnection: unknown }).RTCPeerConnection = FakePeer;
  });
  await page.route("**/api/bootstrap", route =>
    route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({ csrf_token: "test" }) }));
  let releaseStart: (() => void) | null = null;
  await page.route("**/api/rt1/visitor/start", async route => {
    await new Promise<void>(resolve => { releaseStart = resolve; });
    await route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({
      session_id: "created-after-pagehide", voice_enabled: true,
      signal: { transport: { kind: "web_rtc", offer: { type: "offer", sdp: "remote-offer" } } },
    }) });
  });
  let closes = 0;
  let answers = 0;
  await page.route("**/api/rt1/visitor/close", route => {
    closes += 1;
    return route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({
      ok: true, remote_stop_confirmed: true,
    }) });
  });
  await page.route("**/api/rt1/visitor/answer", route => {
    answers += 1;
    return route.fulfill({ status: 200, contentType: "application/json", body: "{}" });
  });
  await page.goto("/rt1");
  await page.locator("#visitor-token").fill("scoped-invite");
  await page.locator("#consent").check();
  await page.locator("#join").click();
  await expect.poll(() => Boolean(releaseStart)).toBe(true);
  // There is no session ID yet. A best-effort close is only possible after
  // the pending START eventually returns its exact operation identity.
  await page.evaluate(() => window.dispatchEvent(new Event("pagehide")));
  (releaseStart as (() => void) | null)?.();
  await expect.poll(() => closes).toBe(1);
  // A healthy peer mock would connect without the pagehide fence. This test
  // must fail if startup constructs a WebRTC peer after the tab has left.
  expect(await page.evaluate(() =>
    (window as typeof window & { __peerConstructed?: boolean }).__peerConstructed
  )).toBe(false);
  expect(answers).toBe(0);
  await expect(page.locator("#speak")).toBeDisabled();
});


test("RT1 text validation and late-response fence survive exact visitor STOP", async ({ page }) => {
  await page.addInitScript(() => {
    const win = window as typeof window & { LivekitClient?: unknown };
    class FakeRoom {
      on(): FakeRoom { return this; }
      async connect(): Promise<void> {}
      async disconnect(): Promise<void> {}
    }
    win.LivekitClient = { Room: FakeRoom, RoomEvent: {} };
  });
  await page.route("**/api/bootstrap", route =>
    route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({ csrf_token: "test" }) }));
  await page.route("**/api/rt1/visitor/start", route =>
    route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({
      session_id: "text-revoke", voice_enabled: true,
      signal: { transport: { kind: "live_kit", server_url: "wss://example.test", token: "scoped" } },
    }) }));
  await page.route("**/api/rt1/visitor/status", route =>
    route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({ active: true }) }));
  await page.route("**/api/rt1/visitor/close", route =>
    route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({ remote_stop_confirmed: true }) }));
  let releaseReply: (() => void) | null = null;
  let textRequests = 0;
  await page.route("**/api/rt1/visitor/text", async route => {
    textRequests += 1;
    await new Promise<void>(resolve => { releaseReply = resolve; });
    await route.fulfill({
      status: 200, contentType: "application/json",
      body: JSON.stringify({ reply: "This stale reply must never render" }),
    }).catch(() => {}); // The browser intentionally aborts this request.
  });

  const pageErrors: string[] = [];
  page.on("pageerror", error => pageErrors.push(error.message));
  await page.goto("/rt1");
  await page.locator("#visitor-token").fill("invite");
  await page.locator("#consent").check();
  await page.locator("#join").click();
  await expect(page.locator("#send-text")).toBeEnabled();

  await page.locator("#send-text").click();
  await expect(page.locator("#status")).toContainText("Введите вопрос");
  expect(textRequests).toBe(0);
  // The HTML maxlength prevents ordinary typing beyond 8192. Bypass only
  // that DOM attribute to exercise the independent JavaScript validation
  // against a programmatically populated input.
  await page.locator("#visitor-text").evaluate((input) => {
    const field = input as HTMLInputElement;
    field.removeAttribute("maxlength");
    field.value = "x".repeat(8193);
  });
  await page.locator("#send-text").click();
  await expect(page.locator("#status")).toContainText("до 8192 символов");
  expect(textRequests).toBe(0);
  expect(pageErrors).toEqual([]);

  await page.locator("#visitor-text").fill("Что нового?");
  await page.locator("#send-text").click();
  await expect.poll(() => textRequests).toBe(1);
  await expect(page.locator("#send-text")).toBeDisabled();
  // The pending response belongs to this exact visitor session. A confirmed
  // visitor STOP is the authoritative local fence, not unrelated owner pause.
  await page.locator("#leave").click();
  await expect(page.locator("#status")).toContainText("Звонок завершён");
  (releaseReply as (() => void) | null)?.();
  await expect(page.locator("#status")).toContainText("Звонок завершён");
  await expect(page.locator("#send-text")).toBeDisabled();
  await expect(page.locator("#speech-result")).not.toContainText("stale reply");
  expect(pageErrors).toEqual([]);
});


test("owner actions require canonical authenticated status and current server PersonaVersion", async ({ page }) => {
  await page.route("**/api/bootstrap", route =>
    route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({ csrf_token: "test" }) }));
  await page.route("**/api/rt1/owner/status", route => {
    const token = JSON.parse(route.request().postData() ?? "{}").owner_token;
    if (token !== "valid-owner") {
      return route.fulfill({ status: 403, contentType: "application/json", body: JSON.stringify({ code: "RT1_OWNER_STATUS_DENIED" }) });
    }
    return route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({
      owner_id: "owner-1", persona_id: "owner-persona", persona_version: 7,
      publication_status: "published",
    }) });
  });
  await page.goto("/rt1");
  await expect(page.locator("#status")).toHaveAttribute("data-rt1-ready", "true");
  await expect(page.locator("#publish")).toBeDisabled();
  await expect(page.locator("#pause")).toBeDisabled();
  await expect(page.locator("#unpublish")).toBeDisabled();
  await expect(page.locator("#persona-version")).toHaveAttribute("readonly", "");

  await page.locator("#owner-token").fill("invalid-owner");
  await page.locator("#owner-refresh").click();
  await expect(page.locator("#status")).toContainText("RT1_OWNER_STATUS_DENIED");
  await expect(page.locator("#publish")).toBeDisabled();
  await expect(page.locator("#pause")).toBeDisabled();

  await page.locator("#owner-token").fill("valid-owner");
  await page.locator("#owner-refresh").click();
  await expect(page.locator("#persona-version")).toHaveValue("7");
  await expect(page.locator("#owner-state")).toContainText("опубликован");
  await expect(page.locator("#pause")).toBeEnabled();
  await expect(page.locator("#unpublish")).toBeEnabled();
  await expect(page.locator("#publish")).toBeDisabled();

  // Editing the credential immediately discards the prior owner projection.
  await page.locator("#owner-token").fill("different-owner");
  await expect(page.locator("#persona-version")).toHaveValue("");
  await expect(page.locator("#pause")).toBeDisabled();
  await expect(page.locator("#unpublish")).toBeDisabled();
});


test("RT1 local owner invitation reaches separate visitor screen without leaking owner controls or auto-joining", async ({ page, context }) => {
  const invitation = "A".repeat(64);
  let publication = false;
  let starts = 0;
  await page.route("**/api/bootstrap", route =>
    route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({ csrf_token: "test" }) }));
  await page.route("**/api/rt1/owner/status", route =>
    route.fulfill({
      status: 200, contentType: "application/json",
      body: JSON.stringify({
        owner_id: "owner-local", persona_id: "persona-reviewed", persona_version: 8,
        publication_status: publication ? "published" : null,
      }),
    }));
  await page.route("**/api/rt1/owner/publish", route => {
    const body = JSON.parse(route.request().postData() || "{}");
    expect(body.expected_persona_version).toBe(8);
    expect(body.owner_token).toBe("local-owner-key");
    publication = true;
    return route.fulfill({
      status: 200, contentType: "application/json",
      body: JSON.stringify({ visitor_token: invitation }),
    });
  });
  await page.goto("/rt1");
  await page.locator("#owner-token").fill("local-owner-key");
  await page.locator("#owner-refresh").click();
  await expect(page.locator("#publish")).toBeEnabled();
  await page.locator("#publish").click();
  await expect(page.locator("#invite-link")).toHaveValue(
    new RegExp("/rt1/visit#invite=" + invitation + "$"),
  );
  const link = await page.locator("#invite-link").inputValue();
  expect(link).toContain("/rt1/visit#invite=");
  expect(link).not.toContain("local-owner-key");

  const visitor = await context.newPage();
  await visitor.route("**/api/rt1/visitor/bootstrap", route =>
    route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({ csrf_token: "test" }) }));
  await visitor.route("**/api/rt1/visitor/start", route => {
    starts += 1;
    return route.fulfill({
      status: 403, contentType: "application/json",
      body: JSON.stringify({ code: "RT1_VISITOR_START_DENIED" }),
    });
  });
  await visitor.goto(link);
  await expect(visitor.locator("#status")).toHaveAttribute("data-rt1-ready", "true");
  await expect(visitor.locator("#owner-panel")).toBeHidden();
  await expect(visitor.locator("#visitor-panel")).toBeVisible();
  await expect(visitor.locator("#visitor-token")).toHaveValue(invitation);
  expect(new URL(visitor.url()).hash).toBe("");
  await expect(visitor.locator("#consent")).not.toBeChecked();
  expect(starts).toBe(0);
  await visitor.locator("#join").click();
  await expect(visitor.locator("#status")).toContainText("согласие");
  expect(starts).toBe(0);
  await visitor.locator("#consent").check();
  await visitor.locator("#join").click();
  await expect(visitor.locator("#status")).toContainText("RT1_VISITOR_START_DENIED");
  expect(starts).toBe(1);
  await expect(visitor.locator("#speak")).toBeDisabled();
  await visitor.close();
});

test("RT1 invitation is immediately invalidated on owner credential change", async ({ page }) => {
  await page.route("**/api/bootstrap", route =>
    route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({ csrf_token: "test" }) }));
  await page.route("**/api/rt1/owner/status", route =>
    route.fulfill({
      status: 200, contentType: "application/json",
      body: JSON.stringify({
        owner_id: "owner-1", persona_id: "persona", persona_version: 2,
        publication_status: "published",
      }),
    }));
  await page.goto("/rt1");
  await page.locator("#owner-token").fill("owner-key");
  await page.locator("#owner-refresh").click();
  await expect(page.locator("#copy-invite")).toBeDisabled();
  // An invitation must only originate from actual publish authority; simply
  // supplying a valid owner token/status does not reconstruct a bearer token.
  await expect(page.locator("#invite-link")).toHaveValue("");
  await page.locator("#owner-token").fill("another-owner");
  await expect(page.locator("#copy-invite")).toBeDisabled();
  await expect(page.locator("#invite-token")).toHaveValue("");
  await expect(page.locator("#invite-link")).toHaveValue("");
});


test("RT1 text failures display only reviewed actionable reason codes", async ({ page }) => {
  await page.addInitScript(() => {
    const win = window as typeof window & { LivekitClient?: unknown };
    class FakeRoom {
      on(): FakeRoom { return this; }
      async connect(): Promise<void> {}
      async disconnect(): Promise<void> {}
    }
    win.LivekitClient = { Room: FakeRoom, RoomEvent: {} };
  });
  await page.route("**/api/bootstrap", route =>
    route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({ csrf_token: "test" }) }));
  await page.route("**/api/rt1/visitor/start", route =>
    route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({
      session_id: "typed-error-test", voice_enabled: true,
      signal: { transport: { kind: "live_kit", server_url: "wss://example.test", token: "scoped" } },
    }) }));
  await page.route("**/api/rt1/visitor/status", route =>
    route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({ active: true }) }));
  await page.route("**/api/rt1/visitor/close", route =>
    route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({ remote_stop_confirmed: true }) }));
  let code = "PROVIDER_RATE_LIMITED";
  await page.route("**/api/rt1/visitor/text", route =>
    route.fulfill({ status: code === "PROVIDER_RATE_LIMITED" ? 429 : 409,
      contentType: "application/json", body: JSON.stringify({ code }) }));
  await page.goto("/rt1");
  await page.locator("#visitor-token").fill("invite");
  await page.locator("#consent").check();
  await page.locator("#join").click();
  await expect(page.locator("#send-text")).toBeEnabled();
  await page.locator("#visitor-text").fill("Первый вопрос");
  await page.locator("#send-text").click();
  await expect(page.locator("#status")).toContainText("Достигнут лимит запросов провайдера");
  await expect(page.locator("#status")).toContainText("PROVIDER_RATE_LIMITED");

  code = "RT1_VISITOR_TEXT_DENIED";
  await page.locator("#visitor-text").fill("Второй вопрос");
  await page.locator("#send-text").click();
  await expect(page.locator("#status")).toContainText("RT1_VISITOR_TEXT_DENIED");
  await expect(page.locator("#status")).not.toContainText("лимит запросов");
});

for (const [actionId, privacyRoute] of [
  ["memory-disable", "consent"],
  ["memory-erase", "erase"],
  ["memory-revoke", "revoke"],
  ["memory-rotate", "rotate"],
] as const) {
  test(`RT1 ${actionId} preserves STOP retry when privacy endpoint cannot confirm media stop`, async ({ page }) => {
    await page.addInitScript(() => {
      const win = window as typeof window & { LivekitClient?: unknown };
      class FakeRoom {
        on(): FakeRoom { return this; }
        async connect(): Promise<void> {}
        async disconnect(): Promise<void> {}
      }
      win.LivekitClient = { Room: FakeRoom, RoomEvent: {} };
      window.confirm = () => true;
    });
    await page.route("**/api/bootstrap", route => route.fulfill({
      status: 200, contentType: "application/json",
      body: JSON.stringify({ csrf_token: "test", rt1_memory_configured: true }),
    }));
    await page.route("**/api/rt1/visitor/start", route => route.fulfill({
      status: 200, contentType: "application/json",
      body: JSON.stringify({
        session_id: "privacy-stop-session", voice_enabled: true,
        signal: { transport: { kind: "live_kit", server_url: "wss://example.test", token: "scoped" } },
      }),
    }));
    await page.route("**/api/rt1/visitor/status", route => route.fulfill({
      status: 200, contentType: "application/json", body: JSON.stringify({ active: true }),
    }));
    let privacyCalls = 0;
    await page.route(`**/api/rt1/visitor/memory/${privacyRoute}`, route => {
      privacyCalls += 1;
      return route.fulfill({
        status: 502, contentType: "application/json",
        body: JSON.stringify({ code: "RT1_MEMORY_REMOTE_STOP_UNCONFIRMED" }),
      });
    });
    let closeCalls = 0;
    await page.route("**/api/rt1/visitor/close", route => {
      closeCalls += 1;
      expect(route.request().postDataJSON()).toEqual({
        session_id: "privacy-stop-session",
      });
      return route.fulfill({
        status: 200, contentType: "application/json",
        body: JSON.stringify({ ok: true, remote_stop_confirmed: true }),
      });
    });
    await page.goto("/rt1");
    await page.locator("#visitor-token").fill("invite");
    await page.locator("#consent").check();
    await page.locator("#join").click();
    await expect(page.locator("#leave")).toBeEnabled();
    await expect(page.locator("#memory-panel")).toBeVisible();
    await page.locator("#memory-token").fill("a".repeat(64));
    await page.locator("#" + actionId).click();
    await expect.poll(() => privacyCalls).toBe(1);
    await expect(page.locator("#status")).toContainText("RT1_MEMORY_REMOTE_STOP_UNCONFIRMED");
    await expect(page.locator("#leave")).toBeEnabled();
    await expect(page.locator("#join")).toBeDisabled();
    await expect(page.locator("#speak")).toBeDisabled();
    await expect(page.locator("#send-text")).toBeDisabled();
    await page.locator("#leave").click();
    await expect.poll(() => closeCalls).toBe(1);
    await expect(page.locator("#leave")).toBeDisabled();
    await expect(page.locator("#join")).toBeEnabled();
  });
}

test("visitor can stop while browser audio permission is stalled and use a later session", async ({ page }) => {
  await page.addInitScript(() => {
    const win = window as typeof window & {
      LivekitClient?: unknown; vprUnlockRelease?: () => void; vprPlayCalls?: number; vprUnlockCalls?: number;
    };
    class FakeRoom {
      on(): FakeRoom { return this; }
      async connect(): Promise<void> {}
      async disconnect(): Promise<void> {}
      async startAudio(): Promise<void> {
        win.vprUnlockCalls = (win.vprUnlockCalls ?? 0) + 1;
        if (win.vprUnlockCalls === 1) {
          await new Promise<void>((resolve) => { win.vprUnlockRelease = resolve; });
        }
      }
    }
    win.LivekitClient = { Room: FakeRoom, RoomEvent: {} };
    Object.defineProperty(HTMLMediaElement.prototype, "play", { configurable: true, value: async () => {
      win.vprPlayCalls = (win.vprPlayCalls ?? 0) + 1;
    } });
  });
  await page.route("**/api/bootstrap", route => route.fulfill({ json: { csrf_token: "test" } }));
  let starts = 0;
  await page.route("**/api/rt1/visitor/start", route => route.fulfill({ json: {
    session_id: "visitor-" + ++starts, voice_enabled: true,
    signal: { transport: { kind: "live_kit", server_url: "wss://example.test", token: "scoped" } },
  } }));
  await page.route("**/api/rt1/visitor/status", route => route.fulfill({ json: { active: true } }));
  const closed: string[] = [];
  await page.route("**/api/rt1/visitor/close", route => {
    closed.push(route.request().postDataJSON().session_id);
    return route.fulfill({ json: { ok: true, remote_stop_confirmed: true } });
  });

  await page.goto("/rt1");
  await page.locator("#visitor-token").fill("invite");
  await page.locator("#consent").check();
  await page.locator("#join").click();
  await expect(page.locator("#leave")).toBeEnabled();
  await page.locator("#unlock-audio").click();
  await expect.poll(() => page.evaluate(() => typeof Reflect.get(window, "vprUnlockRelease"))).toBe("function");
  await expect(page.locator("#leave")).toBeEnabled({ timeout: 2500 });
  await page.locator("#leave").click();
  await expect(page.locator("#status")).toContainText("Звонок завершён");
  expect(closed).toEqual(["visitor-1"]);

  await page.locator("#join").click();
  await expect(page.locator("#leave")).toBeEnabled();
  await page.locator("#unlock-audio").click();
  await expect(page.locator("#status")).toContainText("Воспроизведение звука разрешено");
  const playCalls = await page.evaluate(() => Reflect.get(window, "vprPlayCalls") as number);
  expect(playCalls).toBeGreaterThan(0);
  await page.evaluate(async () => {
    Reflect.get(window, "vprUnlockRelease")();
    await new Promise(resolve => setTimeout(resolve, 0));
  });
  expect(await page.evaluate(() => Reflect.get(window, "vprPlayCalls"))).toBe(playCalls);
  await page.locator("#leave").click();
  expect(closed).toEqual(["visitor-1", "visitor-2"]);
});

test("visitor cannot start another text turn until the same session has a real close receipt", async ({page}) => {
  await page.addInitScript(() => {
    class Room {
      on(): Room { return this; }
      async connect(): Promise<void> {}
      async disconnect(): Promise<void> {}
    }
    Reflect.set(window, "LivekitClient", {Room, RoomEvent:{}});
  });
  await page.route("**/api/bootstrap", route => route.fulfill({ json:{csrf_token:"test"} }));
  let starts = 0;
  await page.route("**/api/rt1/visitor/start", route => route.fulfill({ json:{
    session_id:"close-" + ++starts, voice_enabled:true,
    signal:{transport:{kind:"live_kit",server_url:"wss://example.test", token:"scoped"}}
  }}));
  await page.route("**/api/rt1/visitor/status", route => route.fulfill({json:{active:true}}));
  const attempts:string[] = [];
  await page.route("**/api/rt1/visitor/close", route => {
    attempts.push(route.request().postDataJSON().session_id);
    if (attempts.length === 1) return route.fulfill({status:502,json:{code:"RT1_REMOTE_STOP_UNCONFIRMED"}});
    if (attempts.length === 2) return route.fulfill({json:{ok:true,remote_stop_confirmed:"false"}});
    if (attempts.length === 3) return route.fulfill({json:{ok:true,remote_stop_confirmed:true,active:true}});
    return route.fulfill({json:{ok:true,remote_stop_confirmed:true,active:false}});
  });
  const textTurns:string[] = [];
  await page.route("**/api/rt1/visitor/text", route => {
    textTurns.push(route.request().postDataJSON().session_id);
    return route.fulfill({json:{reply:"Ответ новой сессии"}});
  });

  await page.goto("/rt1");
  await page.locator("#visitor-token").fill("invite");
  await page.locator("#consent").check();
  await page.locator("#join").click();
  await expect(page.locator("#send-text")).toBeEnabled();
  for (const warning of ["RT1_REMOTE_STOP_UNCONFIRMED","Удалённый STOP ещё не подтверждён","Удалённый STOP ещё не подтверждён"]) {
    await page.locator("#leave").click();
    await expect(page.locator("#status")).toContainText(warning);
    await expect(page.locator("#join")).toBeDisabled();
    await expect(page.locator("#leave")).toBeEnabled();
    await expect(page.locator("#speak")).toBeDisabled();
    await expect(page.locator("#send-text")).toBeDisabled();
    await expect(page.locator("#interrupt")).toBeDisabled();
  }
  expect(textTurns).toEqual([]);
  await page.locator("#leave").click();
  await expect(page.locator("#status")).toContainText("Звонок завершён");
  expect(attempts).toEqual(["close-1","close-1","close-1","close-1"]);
  await page.locator("#join").click();
  await expect(page.locator("#send-text")).toBeEnabled();
  await page.locator("#visitor-text").fill("Новый вопрос");
  await page.locator("#send-text").click();
  await expect(page.locator("#speech-result")).toContainText("Ответ новой сессии");
  expect(textTurns).toEqual(["close-2"]);
  await page.locator("#leave").click();
  await expect(page.locator("#join")).toBeEnabled();
});

for (const failure of ["network", "gateway"] as const) {
  test(`RT1 lost ${failure} turn response cannot enable a replacement turn before STOP`, async ({ page }) => {
    await page.addInitScript(() => {
      class Room {
        on(): Room { return this; }
        async connect(): Promise<void> {}
        async disconnect(): Promise<void> {}
      }
      (window as unknown as {LivekitClient: unknown}).LivekitClient = { Room, RoomEvent: {} };
    });
    let joins = 0;
    let turns = 0;
    let closed = false;
    await page.route("**/api/bootstrap", route => route.fulfill({ json: { csrf_token: "test" } }));
    await page.route("**/api/rt1/visitor/start", route => route.fulfill({ json: {
      session_id: `turn-session-${++joins}`, voice_enabled: true,
      signal: { transport: { kind: "live_kit", server_url: "wss://example.test", token: "scoped" } },
    } }));
    await page.route("**/api/rt1/visitor/status", route => route.fulfill({ json: { active: true } }));
    await page.route("**/api/rt1/visitor/close", route => {
      expect(route.request().postDataJSON().session_id).toBe("turn-session-1");
      closed = true;
      return route.fulfill({ json: { remote_stop_confirmed: true, active: false } });
    });
    await page.route("**/api/rt1/visitor/text", route => {
      turns++;
      if (turns === 1) return failure === "network" ? route.abort("connectionreset") :
        route.fulfill({ status: 502, json: { code: "RT1_REMOTE_MEDIA_STOP_UNCONFIRMED" } });
      expect(closed).toBeTruthy();
      expect(route.request().postDataJSON().session_id).toBe("turn-session-2");
      return route.fulfill({ json: { reply: "Новый разговор" } });
    });
    await page.goto("/rt1");
    await page.locator("#visitor-token").fill("invite");
    await page.locator("#consent").check();
    await page.locator("#join").click();
    await page.locator("#visitor-text").fill("Первый вопрос");
    await page.locator("#send-text").click();
    await expect(page.locator("#status")).toContainText("Ответ не подтверждён");
    await expect(page.locator("#visitor-text")).toHaveValue("Первый вопрос");
    await expect(page.locator("#send-text")).toBeDisabled();
    await expect(page.locator("#speak")).toBeDisabled();
    await expect(page.locator("#join")).toBeDisabled();
    expect(turns).toBe(1);

    await page.locator("#leave").click();
    await expect(page.locator("#status")).toContainText("остановка аудио и видео подтверждена");
    await page.locator("#join").click();
    await page.locator("#visitor-text").fill("Второй вопрос");
    await page.locator("#send-text").click();
    await expect(page.locator("#speech-result")).toContainText("Новый разговор");
    expect(turns).toBe(2);
  });
}

test("cancelled voice transport evidence cannot accept a successful response or unrelated network failure", async ({ page }) => {
  await page.route("**/api/bootstrap", route => route.fulfill({ json: { csrf_token: "test" } }));
  await page.goto("/rt1");
  const endpoint = "/api/rt1/visitor/voice";
  for (const mode of ["rejected", "success", "network-error"] as const) {
    await page.route("**" + endpoint, route => mode === "network-error"
      ? route.abort("failed")
      : route.fulfill({ status: mode === "rejected" ? 409 : 200, json: {} }));
    const request = page.waitForRequest(item => item.url().endsWith(endpoint) && item.method() === "POST");
    await page.evaluate(async path => { await fetch(path, { method: "POST" }).catch(() => {}); }, endpoint);
    const correlated = await request;
    if (mode === "rejected") await assertStoppedVoiceTransport(correlated);
    else await expect(assertStoppedVoiceTransport(correlated)).rejects.toThrow();
    await page.unroute("**" + endpoint);
  }
});

for (const mode of ["rejected", "invalid receipt", "lost reply"] as const) test(`visitor ${mode} interrupt keeps both turn types fenced until canonical close`, async ({ page }) => {
  await stubVisitorMicrophone(page);
  if (mode === "lost reply") await page.clock.install();
  await page.route("**/api/bootstrap", route => route.fulfill({ json: { csrf_token: "test" } }));
  let joins = 0;
  await page.route("**/api/rt1/visitor/start", route => route.fulfill({ json: {
    session_id: "visitor-" + ++joins, voice_enabled: true,
    signal: { transport: { kind: "live_kit", server_url: "wss://example.test", token: "scoped" } },
  } }));
  await page.route("**/api/rt1/visitor/status", route => route.fulfill({ json: { active: true } }));
  let interruptCalls = 0;
  let release!: () => void;
  const pending = new Promise<void>(resolve => { release = resolve; });
  await page.route("**/api/rt1/visitor/interrupt", async route => {
    interruptCalls++;
    if (mode === "rejected") return route.fulfill({ status: 502, json: { code: "RT1_VISITOR_INTERRUPT_STOP_UNCONFIRMED" } });
    if (mode === "invalid receipt") return route.fulfill({ json: { ok: false, remote_video_stop_confirmed: true } });
    await pending;
    await route.fulfill({ json: { ok: true, remote_video_stop_confirmed: false } }).catch(() => {});
  });
  const closeIDs: string[] = [];
  await page.route("**/api/rt1/visitor/close", route => {
    closeIDs.push(route.request().postDataJSON().session_id);
    return route.fulfill({ json: { active: false, remote_stop_confirmed: true } });
  });
  let textCalls = 0;
  await page.route("**/api/rt1/visitor/text", route => {
    textCalls++;
    return route.fulfill({ json: { reply: "Новый ответ" } });
  });
  const status = page.locator("#status"), join = page.locator("#join"), leave = page.locator("#leave");
  try {
    await page.goto("/rt1");
    await page.locator("#visitor-token").fill("invite");
    await page.locator("#consent").check();
    await join.click();
    await expect(page.locator("#speak")).toBeEnabled();
    await expect(page.locator("#send-text")).toBeEnabled();
    await page.locator("#interrupt").click();
    await expect.poll(() => interruptCalls).toBe(1);
    if (mode === "lost reply") await page.clock.fastForward(30_001);
    await expect(leave).toBeEnabled();
    await expect(page.locator("#speak")).toBeDisabled();
    await expect(page.locator("#send-text")).toBeDisabled();
    await expect(join).toBeDisabled();
    await expect(status).toContainText("Остановка не подтверждена");
    await expect(status).not.toContainText("Удалённая остановка аудио и видео подтверждена");
    await page.locator("#visitor-text").fill("Запрос до подтверждения STOP");
    // Check the handler's own fence as well as button enablement.
    await page.locator("#send-text").dispatchEvent("click");
    expect(textCalls).toBe(0);
    await leave.click();
    await expect(status).toContainText("Звонок завершён");
    expect(closeIDs).toEqual(["visitor-1"]);
    await join.click();
    await expect(page.locator("#send-text")).toBeEnabled();
    await page.locator("#visitor-text").fill("Новый вопрос");
    await page.locator("#send-text").click();
    await expect(page.locator("#speech-result")).toContainText("Новый ответ");
    expect(textCalls).toBe(1);
    release();
    await expect(status).not.toContainText("Ответ прерван");
  } finally { release(); }
});

async function memoryContextFixture(page: Page) {
  await stubVisitorMicrophone(page);
  await page.route("**/api/bootstrap", route => route.fulfill({ json: { csrf_token:"test",rt1_memory_configured:true } }));
  let joins = 0;
  await page.route("**/api/rt1/visitor/start", route => route.fulfill({json:{
    session_id:"memory-scope-"+ ++joins,voice_enabled:true,
    signal:{transport:{kind:"live_kit",server_url:"wss://example.test",token:"scoped"}}
  }}));
  await page.route("**/api/rt1/visitor/status", route=>route.fulfill({json:{active:true}}));
  await page.route("**/api/rt1/visitor/close", route=>route.fulfill({json:{active:false,remote_stop_confirmed:true}}));
  await page.goto("/rt1");
  await page.locator("#visitor-token").fill("invite");
  await page.locator("#consent").check();
  await page.locator("#join").click();
  await expect(page.locator("#leave")).toBeEnabled();
  await expect(page.locator("#memory-panel")).toBeVisible();
  return {joins:()=>joins};
}

test("memory context discards a late draft after key switch and never approves old text", async ({page})=>{
  await memoryContextFixture(page);
  const a="a".repeat(64),b="b".repeat(64);
  const draftKeys:string[]=[];let approvals=0;
  let release!:()=>void; const gate=new Promise<void>(r=>{release=r;});
  await page.route("**/api/rt1/visitor/memory/summary/draft",async route=>{
    draftKeys.push(route.request().postDataJSON().memory_token);
    await gate;
    await route.fulfill({json:{text:"SYNTHETIC_OLD_DRAFT",source_digest:"fixture-digest"}});
  });
  await page.route("**/api/rt1/visitor/memory/summary/approve",route=>{approvals++;return route.fulfill({json:{ok:true,approved:true}});});
  await page.locator("#memory-token").fill(a);
  await page.locator("#memory-summary-draft").click();
  await expect.poll(()=>draftKeys.length).toBe(1);
  await page.locator("#memory-token").fill(b);
  release();
  await expect(page.locator("#leave")).toBeEnabled();
  await expect(page.locator("#memory-summary-content")).toHaveValue("");
  await expect(page.locator("#memory-output")).toHaveText("");
  await page.locator("#memory-summary-approve").click();
  expect(approvals).toBe(0);
  expect(draftKeys).toEqual([a]);
});

test("memory context never reconnects with a different key after delayed consent",async({page})=>{
  await memoryContextFixture(page);
  const a="a".repeat(64),b="b".repeat(64),consentKeys:string[]=[],connectKeys:string[]=[];
  let release!:()=>void;const gate=new Promise<void>(r=>{release=r;});
  await page.route("**/api/rt1/visitor/memory/consent",async route=>{
    consentKeys.push(route.request().postDataJSON().memory_token);
    await gate;
    await route.fulfill({json:{ok:true,consent:true,revision:1}});
  });
  await page.route("**/api/rt1/visitor/memory/connect",route=>{
    connectKeys.push(route.request().postDataJSON().memory_token);
    return route.fulfill({json:{ok:true,memory_connected:true}});
  });
  await page.locator("#memory-token").fill(a);
  await page.locator("#memory-enable").click();
  await expect.poll(()=>consentKeys.length).toBe(1);
  await page.locator("#memory-token").fill(b);
  release();
  await expect(page.locator("#leave")).toBeEnabled();
  expect(connectKeys).toEqual([]);
  await expect(page.locator("#memory-output")).toHaveText("");
  await page.locator("#memory-enable").click();
  await expect(page.locator("#memory-output")).toContainText("Память разрешена и подключена");
  expect(consentKeys).toEqual([a,b]);
  expect(connectKeys).toEqual([b]);
});

test("memory context clears the prior session draft and note inputs on confirmed close and new join",async({page})=>{
  const fixture=await memoryContextFixture(page);
  await page.locator("#memory-token").fill("a".repeat(64));
  let approvals=0;
  await page.route("**/api/rt1/visitor/memory/summary/draft",route=>route.fulfill({json:{text:"SYNTHETIC_SESSION_DRAFT",source_digest:"fixture-digest"}}));
  await page.route("**/api/rt1/visitor/memory/summary/approve",route=>{approvals++;return route.fulfill({json:{ok:true,approved:true}});});
  await page.locator("#memory-summary-draft").click();
  await expect(page.locator("#memory-summary-content")).toHaveValue("SYNTHETIC_SESSION_DRAFT");
  await page.locator("#memory-content").fill("SYNTHETIC_NOTE");
  await page.locator("#memory-key").fill("fixture-note");
  await page.locator("#leave").click();
  await expect(page.locator("#join")).toBeEnabled();
  await page.locator("#join").click();
  await expect(page.locator("#leave")).toBeEnabled();
  expect(fixture.joins()).toBe(2);
  await expect(page.locator("#memory-summary-content")).toHaveValue("");
  await expect(page.locator("#memory-content")).toHaveValue("");
  await expect(page.locator("#memory-key")).toHaveValue("");
  await expect(page.locator("#memory-output")).toHaveText("");
  await page.locator("#memory-summary-approve").click();
  expect(approvals).toBe(0);
});

test("memory context confirms rotate only with the exact current key and preserves new credential for later session",async({page})=>{
  const fixture=await memoryContextFixture(page);
  const a="a".repeat(64),b="b".repeat(64);
  await page.locator("#memory-token").fill(a);
  await page.locator("#memory-content").fill("SYNTHETIC_OLD_NOTE");
  let release!:()=>void; const gate=new Promise<void>(r=>{release=r;});
  let rotating=0;
  await page.route("**/api/rt1/visitor/memory/rotate",async route=>{
    rotating++;
    expect(route.request().postDataJSON()).toEqual({session_id:"memory-scope-1",memory_token:a});
    await gate;
    await route.fulfill({json:{ok:true,session_stopped:true,memory_token:b}});
  });
  page.on("dialog", dialog=>{void dialog.accept();});
  await page.locator("#memory-rotate").click();
  await expect.poll(()=>rotating).toBe(1);
  await expect(page.locator("#memory-token")).toBeDisabled();
  release();
  await expect(page.locator("#memory-output")).toContainText("Ключ заменён");
  await expect(page.locator("#memory-token")).toHaveValue(b);
  await expect(page.locator("#memory-token")).toBeEnabled();
  await expect(page.locator("#memory-content")).toHaveValue("");
  await expect(page.locator("#join")).toBeEnabled();
  await page.locator("#join").click();
  await expect(page.locator("#leave")).toBeEnabled();
  expect(fixture.joins()).toBe(2);
  await expect(page.locator("#memory-token")).toHaveValue(b);
  await expect(page.locator("#memory-output")).toHaveText("");
});

test("memory context requires an exact approval receipt and clears a stale digest before another request", async({page})=>{
  await memoryContextFixture(page);
  await page.locator("#memory-token").fill("a".repeat(64));
  let drafts=0,approvals=0;
  await page.route("**/api/rt1/visitor/memory/summary/draft",route=>route.fulfill({json:{text:"SYNTHETIC_DRAFT",source_digest:"fixture-"+ ++drafts,approved:false}}));
  await page.route("**/api/rt1/visitor/memory/summary/approve",route=>{
    approvals++;
    expect(route.request().postDataJSON().source_digest).toBe("fixture-"+drafts);
    if(approvals===1)return route.fulfill({status:409,json:{code:"RT1_MEMORY_SUMMARY_STALE"}});
    if(approvals===2)return route.fulfill({json:{ok:true,approved:false}});
    return route.fulfill({json:{ok:true,approved:true}});
  });
  await page.locator("#memory-summary-draft").click();
  await expect(page.locator("#memory-summary-content")).toHaveValue("SYNTHETIC_DRAFT");
  await page.locator("#memory-summary-approve").click();
  await expect(page.locator("#memory-output")).toContainText("RT1_MEMORY_SUMMARY_STALE");
  await expect(page.locator("#memory-summary-content")).toHaveValue("");
  await page.locator("#memory-summary-approve").click();
  expect(approvals).toBe(1);
  await page.locator("#memory-summary-draft").click();
  await page.locator("#memory-summary-approve").click();
  await expect(page.locator("#memory-output")).toContainText("Сервер не подтвердил сохранение резюме");
  await page.locator("#memory-summary-approve").click();
  await expect(page.locator("#memory-output")).toContainText("Резюме подтверждено и записано");
  expect(approvals).toBe(3);
  await expect(page.locator("#memory-summary-content")).toHaveValue("");
});

test("memory context rejects an ABA key switch during paginated reads without restoring old notes",async({page})=>{
  await memoryContextFixture(page);
  const a="a".repeat(64),b="b".repeat(64);
  const requests:Array<{key:string,cursor:string|null}>=[];
  let release!:()=>void; const gate=new Promise<void>(r=>{release=r;});
  await page.route("**/api/rt1/visitor/memory/list",async route=>{
    const body=route.request().postDataJSON();
    requests.push({key:body.memory_token,cursor:body.cursor});
    if(requests.length===1){await gate;return route.fulfill({json:{facts:[{key:"old",content:"SYNTHETIC_OLD_NOTE"}],next_cursor:"next"}});}
    return route.fulfill({json:{facts:[{key:"current",content:"SYNTHETIC_CURRENT_NOTE"}],next_cursor:null}});
  });
  await page.locator("#memory-token").fill(a);
  await page.locator("#memory-list").click();
  await expect.poll(()=>requests.length).toBe(1);
  await page.locator("#memory-token").fill(b);
  await page.locator("#memory-token").fill(a);
  release();
  await expect(page.locator("#leave")).toBeEnabled();
  expect(requests).toEqual([{key:a,cursor:null}]);
  await expect(page.locator("#memory-output")).toHaveText("");
  await page.locator("#memory-list").click();
  await expect(page.locator("#memory-output")).toContainText("SYNTHETIC_CURRENT_NOTE");
  expect(requests).toEqual([{key:a,cursor:null},{key:a,cursor:null}]);
});

test("memory STOP priority permits exact close while a paginated read is delayed",async({page})=>{
  const fixture=await memoryContextFixture(page);
  await page.locator("#memory-token").fill("a".repeat(64));
  let releaseRead!:()=>void;const readGate=new Promise<void>(r=>{releaseRead=r;});
  let releaseClose!:()=>void;const closeGate=new Promise<void>(r=>{releaseClose=r;});
  let reads=0;const closes:string[]=[];
  await page.route("**/api/rt1/visitor/memory/list",async route=>{
    reads++;await readGate;
    await route.fulfill({json:{facts:[{key:"old",content:"SYNTHETIC_OLD_NOTE"}],next_cursor:"next"}}).catch(()=>{});
  });
  await page.route("**/api/rt1/visitor/close",async route=>{
    closes.push(route.request().postDataJSON().session_id);await closeGate;
    await route.fulfill({json:{ok:true,local_stop_confirmed:true,remote_stop_confirmed:true,remote_video_stop_confirmed:true}});
  });
  await page.locator("#memory-list").click();await expect.poll(()=>reads).toBe(1);
  await expect(page.locator("#leave")).toBeEnabled();
  await page.locator("#leave").click();await expect.poll(()=>closes.length).toBe(1);
  expect(closes).toEqual(["memory-scope-1"]);
  await expect(page.locator("#join")).toBeDisabled();
  releaseRead();await expect(page.locator("#memory-output")).toHaveText("");
  await expect(page.locator("#join")).toBeDisabled();
  releaseClose();await expect(page.locator("#join")).toBeEnabled();
  await page.locator("#join").click();await expect(page.locator("#leave")).toBeEnabled();
  expect(fixture.joins()).toBe(2);expect(reads).toBe(1);
  await expect(page.locator("#memory-output")).toHaveText("");
});

test("memory STOP priority leaves the exact session while rotate acknowledgement is pending",async({page})=>{
  const fixture=await memoryContextFixture(page);
  const a="a".repeat(64),b="b".repeat(64);
  await page.locator("#memory-token").fill(a);
  let releaseRotate!:()=>void;const rotateGate=new Promise<void>(r=>{releaseRotate=r;});
  let rotates=0;const closes:string[]=[];
  await page.route("**/api/rt1/visitor/memory/rotate",async route=>{
    rotates++;expect(route.request().postDataJSON()).toEqual({session_id:"memory-scope-1",memory_token:a});
    await rotateGate;await route.fulfill({json:{ok:true,session_stopped:true,memory_token:b}});
  });
  await page.route("**/api/rt1/visitor/close",route=>{
    closes.push(route.request().postDataJSON().session_id);
    return route.fulfill({json:{ok:true,local_stop_confirmed:true,remote_stop_confirmed:true,remote_video_stop_confirmed:true}});
  });
  page.on("dialog", dialog=>{void dialog.accept();});
  await page.locator("#memory-rotate").click();await expect.poll(()=>rotates).toBe(1);
  await expect(page.locator("#memory-token")).toBeDisabled();
  await expect(page.locator("#leave")).toBeEnabled();
  await page.locator("#leave").click();
  await expect.poll(()=>closes.length).toBe(1);expect(closes).toEqual(["memory-scope-1"]);
  await expect(page.locator("#status")).toContainText("остановка аудио и видео подтверждена");
  await expect(page.locator("#join")).toBeDisabled();
  releaseRotate();await expect(page.locator("#memory-token")).toHaveValue(b);
  await expect(page.locator("#join")).toBeEnabled();
  await page.locator("#join").click();await expect(page.locator("#leave")).toBeEnabled();
  expect(fixture.joins()).toBe(2);expect(rotates).toBe(1);
  await expect(page.locator("#memory-output")).toHaveText("");
});

test("memory STOP priority bounds hung rotate without claiming key success or repeating mutation",async({page})=>{
  await page.clock.install();
  await memoryContextFixture(page);
  const a="a".repeat(64),b="b".repeat(64);
  await page.locator("#memory-token").fill(a);
  let release!:()=>void; const gate=new Promise<void>(r=>{release=r;});
  let rotates=0,closes=0;
  await page.route("**/api/rt1/visitor/memory/rotate",async route=>{
    rotates++;await gate;
    await route.fulfill({json:{ok:true,session_stopped:true,memory_token:b}}).catch(()=>{});
  });
  await page.route("**/api/rt1/visitor/close",route=>{
    closes++;return route.fulfill({json:{ok:true,local_stop_confirmed:true,remote_stop_confirmed:true,remote_video_stop_confirmed:true}});
  });
  page.on("dialog", dialog=>{void dialog.accept();});
  try{
    await page.locator("#memory-rotate").click();await expect.poll(()=>rotates).toBe(1);
    await page.locator("#leave").click();await expect.poll(()=>closes).toBe(1);
    await expect(page.locator("#status")).toContainText("остановка аудио и видео подтверждена");
    await expect(page.locator("#join")).toBeDisabled();
    await page.clock.fastForward(30_001);
    await expect(page.locator("#memory-output")).toContainText("Результат операции с личным ключом не подтверждён");
    await expect(page.locator("#status")).toContainText("остановка аудио и видео подтверждена");
    await expect(page.locator("#memory-token")).toHaveValue(a);
    await expect(page.locator("#memory-token")).toBeEnabled();
    await expect(page.locator("#join")).toBeEnabled();
    expect(rotates).toBe(1);expect(closes).toBe(1);
  }finally{release();}
});

// Fresh-page capability admission uses the actual browser script. These
// mocked transports only prove the UI/START request; actual PostgreSQL and
// dual-track sender acceptance remains the real memory journey.
test("RT1 waits for positive memory capability before first START", async ({ page }) => {
  let release!: () => void;
  const gate = new Promise<void>(resolve => { release = resolve; });
  let bootstraps = 0;
  let starts = 0;
  let submittedKey = false;
  const key = "a".repeat(64);
  await page.route("**/api/bootstrap", async route => {
    bootstraps++;
    await gate;
    await route.fulfill({ json: { csrf_token: "test", rt1_memory_configured: true } });
  });
  await page.route("**/api/rt1/visitor/start", route => {
    starts++;
    submittedKey = route.request().postDataJSON().memory_token === key;
    return route.fulfill({ status: 403, json: { code: "RT1_VISITOR_START_DENIED" } });
  });
  await page.goto("/rt1");
  await expect(page.locator("#status")).toHaveAttribute("data-rt1-ready", "true");
  await expect.poll(() => bootstraps).toBe(1);
  await expect(page.locator("#join")).toBeDisabled();
  await expect(page.locator("#memory-panel")).toBeHidden();
  expect(starts).toBe(0);
  release();
  await expect(page.locator("#memory-panel")).toBeVisible();
  await expect(page.locator("#memory-token")).toBeEnabled();
  await page.locator("#memory-token").fill(key);
  await page.locator("#visitor-token").fill("fixture-invite");
  await page.locator("#consent").check();
  await page.locator("#join").click();
  await expect.poll(() => starts).toBe(1);
  expect(submittedKey).toBe(true);
  expect(bootstraps).toBe(1);
});

test("RT1 unavailable memory never sends a stale hidden credential", async ({ page }) => {
  let starts = 0;
  let omittedKey = false;
  await page.route("**/api/bootstrap", route =>
    route.fulfill({ json: { csrf_token: "test", rt1_memory_configured: false } }));
  await page.route("**/api/rt1/visitor/start", route => {
    starts++;
    omittedKey = !Object.hasOwn(route.request().postDataJSON(), "memory_token");
    return route.fulfill({ status: 403, json: { code: "RT1_VISITOR_START_DENIED" } });
  });
  await page.goto("/rt1");
  await expect(page.locator("#status")).toHaveAttribute("data-rt1-ready", "true");
  await expect(page.locator("#join")).toBeEnabled();
  await expect(page.locator("#memory-panel")).toBeHidden();
  // Defensive test only: browser state may retain a value without capability.
  await page.locator("#memory-token").evaluate((input: HTMLInputElement) => {
    input.value = "b".repeat(64);
  });
  await page.locator("#visitor-token").fill("fixture-invite");
  await page.locator("#consent").check();
  await page.locator("#join").click();
  await expect.poll(() => starts).toBe(1);
  expect(omittedKey).toBe(true);
});

test("RT1 retry verifies capability without automatically starting media", async ({ page }) => {
  let bootstraps = 0;
  let starts = 0;
  let submittedKey = false;
  const key = "c".repeat(64);
  await page.route("**/api/bootstrap", route => {
    bootstraps++;
    return route.fulfill({ json: bootstraps === 1 ?
      { csrf_token: "", rt1_memory_configured: true } :
      { csrf_token: "test", rt1_memory_configured: true } });
  });
  await page.route("**/api/rt1/visitor/start", route => {
    starts++;
    submittedKey = route.request().postDataJSON().memory_token === key;
    return route.fulfill({ status: 403, json: { code: "RT1_VISITOR_START_DENIED" } });
  });
  await page.goto("/rt1");
  await expect(page.locator("#status")).toContainText("Повторите проверку");
  await expect(page.locator("#memory-panel")).toBeHidden();
  await page.locator("#visitor-token").fill("fixture-invite");
  await page.locator("#consent").check();
  await page.locator("#join").click();
  await expect(page.locator("#status")).toContainText("Настройки проверены");
  await expect(page.locator("#memory-panel")).toBeVisible();
  expect(bootstraps).toBe(2);
  expect(starts).toBe(0);
  await page.locator("#memory-token").fill(key);
  await page.locator("#join").click();
  await expect.poll(() => starts).toBe(1);
  expect(submittedKey).toBe(true);
});

for (const mode of ["scope-switch", "scope-switch-error", "readback-failed", "contradictory", "malformed", "positive-pause", "positive-unpublish"] as const) {
  test("owner publication acknowledgement stays in exact context: " + mode, async ({ page }) => {
    const ownerA = "synthetic-owner-a", ownerB = "synthetic-owner-b";
    let actionStarted = false, actionFinished = false;
    let release!: () => void;
    const gate = new Promise<void>(resolve => { release = resolve; });
    const target = mode === "positive-unpublish" ? "unpublished" : "paused";
    const action = mode === "positive-unpublish" ? "unpublish" : "pause";
    await page.route("**/api/bootstrap", route => route.fulfill({ json: { csrf_token: "test" } }));
    await page.route("**/api/rt1/owner/status", route => {
      const token = route.request().postDataJSON().owner_token;
      if (mode === "readback-failed" && actionFinished) return route.fulfill({ status: 503, json: { code: "SYNTHETIC_UNAVAILABLE" } });
      const publication = token === ownerA && actionFinished && mode.startsWith("positive") ? target : "published";
      return route.fulfill({ json: { persona_id: token === ownerA ? "Persona-A" : "Persona-B",
        persona_version: 2, publication_status: publication, references: [], preparation: [] } });
    });
    await page.route("**/api/rt1/owner/" + action, async route => {
      expect(route.request().postDataJSON().owner_token === ownerA).toBe(true);
      actionStarted = true;
      await gate;
      actionFinished = true;
      if (mode === "scope-switch-error") return route.fulfill({ status: 503, json: { code: "SYNTHETIC_LATE_FAILURE" } });
      return route.fulfill({ json: { ok: true, publication_revoked: mode !== "malformed", remote_stop_confirmed: false } });
    });
    await page.goto("/rt1");
    await page.locator("#owner-token").fill(ownerA);
    await page.locator("#owner-token").press("Tab");
    await expect(page.locator("#owner-state")).toContainText("Persona-A");
    await page.locator("#" + action).click();
    try {
      await expect.poll(() => actionStarted).toBe(true);
      if (mode.startsWith("scope-switch")) {
        await page.locator("#owner-token").fill(ownerB);
        await page.locator("#owner-token").press("Tab");
        await expect(page.locator("#owner-state")).toContainText("Persona-B");
      }
    } finally { release(); }
    const status = page.locator("#status");
    if (mode.startsWith("scope-switch")) {
      await expect(page.locator("#pause")).toBeEnabled();
      await expect(page.locator("#owner-state")).toContainText("Persona-B");
      await expect(page.locator("#owner-state")).toContainText("опубликована");
      await expect(status).not.toContainText("SYNTHETIC_LATE_FAILURE");
      await expect(status).not.toContainText("Публикация отозвана");
    } else if (mode === "readback-failed") {
      await expect(status).toContainText("Не удалось подтвердить ключ владельца");
      await expect(status).not.toContainText("Публикация отозвана");
    } else if (mode === "contradictory") {
      await expect(status).toContainText("Текущее состояние публикации не подтверждает отзыв");
      await expect(status).not.toContainText("Публикация отозвана");
    } else if (mode === "malformed") {
      await expect(status).toContainText("Сервер не подтвердил отзыв публикации");
      await expect(status).not.toContainText("Публикация отозвана");
    } else {
      await expect(page.locator("#owner-state")).toContainText(action === "pause" ? "приостановлена" : "снята с публикации");
      await expect(status).toContainText("Публикация отозвана");
      await expect(status).toContainText("Удалённая остановка должна подтверждаться отдельно");
    }
  });
}

test("owner pause does not abort an unrelated pending visitor text turn", async ({ page }) => {
  await stubVisitorMicrophone(page);
  let textStarted = false, textFailed = false, paused = false;
  let release!: () => void;
  const gate = new Promise<void>(resolve => { release = resolve; });
  page.on("requestfailed", request => {
    if (new URL(request.url()).pathname === "/api/rt1/visitor/text") textFailed = true;
  });
  await page.route("**/api/bootstrap", route => route.fulfill({ json: { csrf_token: "test" } }));
  await page.route("**/api/rt1/visitor/start", route => route.fulfill({ json: {
    session_id: "unrelated-visitor-session", voice_enabled: true,
    signal: { transport: { kind: "live_kit", server_url: "wss://example.test", token: "scoped" } }
  } }));
  await page.route("**/api/rt1/visitor/status", route => route.fulfill({ json: { active: true } }));
  await page.route("**/api/rt1/visitor/text", async route => {
    expect(route.request().postDataJSON().session_id).toBe("unrelated-visitor-session");
    textStarted = true;
    await gate;
    await route.fulfill({ json: { reply: "SYNTHETIC_REPLY" } });
  });
  await page.route("**/api/rt1/owner/status", route => route.fulfill({ json: {
    persona_id: "SyntheticOwnerA", persona_version: 2, publication_status: paused ? "paused" : "published"
  } }));
  await page.route("**/api/rt1/owner/pause", route => {
    paused = true;
    return route.fulfill({ json: { ok: true, publication_revoked: true, remote_stop_confirmed: false } });
  });
  await page.goto("/rt1");
  await page.locator("#visitor-token").fill("fixture-unrelated-invite");
  await page.locator("#consent").check();
  await page.locator("#join").click();
  await expect(page.locator("#send-text")).toBeEnabled();
  await page.locator("#visitor-text").fill("Synthetic question");
  await page.locator("#send-text").click();
  try {
    await expect.poll(() => textStarted).toBe(true);
    await page.locator("#owner-token").fill("synthetic-owner-a");
    await page.locator("#owner-token").press("Tab");
    await expect(page.locator("#owner-state")).toContainText("SyntheticOwnerA");
    await page.locator("#pause").click();
    await expect(page.locator("#status")).toContainText("Публикация отозвана");
    await expect(page.locator("#send-text")).toBeDisabled();
    expect(textFailed).toBe(false);
  } finally { release(); }
  await expect(page.locator("#speech-result")).toContainText("SYNTHETIC_REPLY");
  expect(textFailed).toBe(false);
  await expect(page.locator("#send-text")).toBeEnabled();
});
