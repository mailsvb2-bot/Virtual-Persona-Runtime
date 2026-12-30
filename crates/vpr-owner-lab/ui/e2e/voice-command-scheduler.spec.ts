import { readFileSync } from "node:fs";
import { expect, test } from "@playwright/test";

import { PlaybackAwareCommandScheduler, resumeBrowserVoice } from "../src/voice-command-scheduler.js";

test("playback scheduler dispatches three queued phrases in strict FIFO order", async () => {
  const sent: string[] = [];
  const scheduler = new PlaybackAwareCommandScheduler<string>(async (command) => {
    sent.push(command);
  });

  await expect(scheduler.dispatch("first")).resolves.toBeTruthy();
  const second = scheduler.dispatch("second");
  const third = scheduler.dispatch("third");

  expect(scheduler.hasPendingPlayback).toBeTruthy();
  await new Promise((resolve) => setTimeout(resolve, 25));
  expect(sent).toEqual(["first"]);

  scheduler.playbackDone();
  expect(scheduler.hasPendingPlayback).toBeTruthy();
  await expect(second).resolves.toBeTruthy();
  await new Promise((resolve) => setTimeout(resolve, 25));
  expect(sent).toEqual(["first", "second"]);

  scheduler.playbackDone();
  expect(scheduler.hasPendingPlayback).toBeTruthy();
  await expect(third).resolves.toBeTruthy();
  expect(sent).toEqual(["first", "second", "third"]);

  scheduler.playbackDone();
  expect(scheduler.hasPendingPlayback).toBeFalsy();
});

test("interrupt releases playback and cancels every queued phrase from the old generation", async () => {
  const sent: string[] = [];
  const scheduler = new PlaybackAwareCommandScheduler<string>(async (command) => {
    sent.push(command);
  });

  await scheduler.dispatch("first");
  const second = scheduler.dispatch("second");
  const third = scheduler.dispatch("third");
  expect(scheduler.hasActivePlayback).toBeTruthy();

  scheduler.interrupt();

  await expect(second).resolves.toBeFalsy();
  await expect(third).resolves.toBeFalsy();
  expect(sent).toEqual(["first"]);
  expect(scheduler.hasActivePlayback).toBeFalsy();
  expect(scheduler.hasPendingPlayback).toBeFalsy();
});

test("send failure rejects only that phrase and does not poison the FIFO queue", async () => {
  const sent: string[] = [];
  const scheduler = new PlaybackAwareCommandScheduler<string>(async (command) => {
    if (command === "broken") throw new Error("transport failed");
    sent.push(command);
  });

  await expect(scheduler.dispatch("broken")).rejects.toThrow("transport failed");
  expect(scheduler.hasPendingPlayback).toBeFalsy();
  await expect(scheduler.dispatch("recovered")).resolves.toBeTruthy();
  expect(scheduler.hasPendingPlayback).toBeTruthy();
  expect(sent).toEqual(["recovered"]);
  scheduler.playbackDone();
  expect(scheduler.hasPendingPlayback).toBeFalsy();
});

test("late send completion after STOP cannot revive playback or dispatch stale queue", async () => {
  let releaseSend!: () => void;
  const gate = new Promise<void>((resolve) => { releaseSend = resolve; });
  const sent: string[] = [];
  const scheduler = new PlaybackAwareCommandScheduler<string>(async (command) => {
    sent.push(command);
    if (command === "old-first") await gate;
  });
  const first = scheduler.dispatch("old-first");
  const second = scheduler.dispatch("old-second");
  await expect.poll(() => sent.length).toBe(1);
  scheduler.interrupt();
  const newTurn = scheduler.dispatch("new-turn");
  releaseSend();
  await expect(first).resolves.toBe(false);
  await expect(second).resolves.toBe(false);
  await expect(newTurn).resolves.toBe(true);
  expect(sent).toEqual(["old-first", "new-turn"]);
  expect(scheduler.hasActivePlayback).toBe(true);
  scheduler.playbackDone();
  expect(scheduler.hasPendingPlayback).toBe(false);
});

test("each playback barrier release advances exactly one queued phrase", async () => {
  const sent: string[] = [];
  const scheduler = new PlaybackAwareCommandScheduler<string>(async (command) => {
    sent.push(command);
  });
  await expect(scheduler.dispatch("one")).resolves.toBe(true);
  const second = scheduler.dispatch("two");
  const third = scheduler.dispatch("three");
  scheduler.playbackDone();
  await expect(second).resolves.toBe(true);
  // Scheduler barriers are deliberately receipt-agnostic: provider correlation must
  // happen at the caller boundary before playbackDone() is invoked.
  expect(sent).toEqual(["one", "two"]);
  scheduler.playbackDone();
  await expect(third).resolves.toBe(true);
  expect(sent).toEqual(["one", "two", "three"]);
  scheduler.playbackDone();
  scheduler.playbackDone();
  expect(scheduler.hasPendingPlayback).toBe(false);
});

test("repeated STOP is idempotent and a new turn is not poisoned by cancelled older work", async () => {
  const sent: number[] = [];
  const scheduler = new PlaybackAwareCommandScheduler<number>(async (command) => {
    sent.push(command);
  });
  await expect(scheduler.dispatch(1)).resolves.toBe(true);
  const cancelled = scheduler.dispatch(2);
  scheduler.interrupt();
  scheduler.interrupt();
  scheduler.playbackDone();
  await expect(cancelled).resolves.toBe(false);
  await expect(scheduler.dispatch(3)).resolves.toBe(true);
  expect(sent).toEqual([1, 3]);
  scheduler.playbackDone();
  expect(scheduler.hasPendingPlayback).toBe(false);
});

test("intermittent transport error with queued commands preserves FIFO and recovery", async () => {
  const sent: number[] = [];
  const scheduler = new PlaybackAwareCommandScheduler<number>(async (command) => {
    if (command === 2) throw new Error("injected transport outage");
    sent.push(command);
  });
  await expect(scheduler.dispatch(1)).resolves.toBe(true);
  const failed = scheduler.dispatch(2);
  const recovered = scheduler.dispatch(3);
  scheduler.playbackDone();
  await expect(failed).rejects.toThrow("injected transport outage");
  await expect(recovered).resolves.toBe(true);
  expect(sent).toEqual([1, 3]);
  scheduler.playbackDone();
  expect(scheduler.hasPendingPlayback).toBe(false);
});

test("stress: 100 consecutive phrases drain without orphaned playback barriers", async () => {
  const sent: number[] = [];
  const scheduler = new PlaybackAwareCommandScheduler<number>(async (command) => {
    sent.push(command);
  });
  for (let index = 0; index < 100; index += 1) {
    await expect(scheduler.dispatch(index)).resolves.toBe(true);
    expect(scheduler.hasActivePlayback).toBe(true);
    scheduler.playbackDone();
    expect(scheduler.hasPendingPlayback).toBe(false);
    expect(scheduler.hasActivePlayback).toBe(false);
  }
  expect(sent).toEqual(Array.from({ length: 100 }, (_, index) => index));
});

test("stress: 60 STOP and restart cycles never allow cancelled queued audio to escape", async () => {
  const sent: string[] = [];
  const scheduler = new PlaybackAwareCommandScheduler<string>(async (command) => {
    sent.push(command);
  });
  for (let cycle = 0; cycle < 60; cycle += 1) {
    const active = `active-${cycle}`;
    await expect(scheduler.dispatch(active)).resolves.toBe(true);
    const queued = scheduler.dispatch(`stale-${cycle}`);
    scheduler.interrupt();
    scheduler.interrupt();
    await expect(queued).resolves.toBe(false);
    expect(scheduler.hasActivePlayback).toBe(false);
    expect(scheduler.hasPendingPlayback).toBe(false);
  }
  await expect(scheduler.dispatch("final-recovery")).resolves.toBe(true);
  scheduler.playbackDone();
  expect(sent).toEqual([
    ...Array.from({ length: 60 }, (_, cycle) => `active-${cycle}`),
    "final-recovery",
  ]);
  expect(scheduler.hasPendingPlayback).toBe(false);
});

test("stress: 40 intermittent transport outages recover without stale commands", async () => {
  const sent: number[] = [];
  const scheduler = new PlaybackAwareCommandScheduler<number>(async (command) => {
    if (command % 3 === 1) throw new Error("injected intermittent outage");
    sent.push(command);
  });
  for (let index = 0; index < 120; index += 1) {
    if (index % 3 === 1) {
      await expect(scheduler.dispatch(index)).rejects.toThrow("injected intermittent outage");
    } else {
      await expect(scheduler.dispatch(index)).resolves.toBe(true);
      scheduler.playbackDone();
    }
    expect(scheduler.hasPendingPlayback).toBe(false);
    expect(scheduler.hasActivePlayback).toBe(false);
  }
  expect(sent).toEqual(Array.from({ length: 120 }, (_, index) => index)
    .filter((index) => index % 3 !== 1));
});

test("late send rejection after playback completion does not consume the next phrase", async () => {
  const started: string[] = [];
  let rejectOld!: (reason: Error) => void;
  const oldTransport = new Promise<void>((_, reject) => { rejectOld = reject; });
  const scheduler = new PlaybackAwareCommandScheduler<string>(async command => {
    started.push(command);
    if (command === "old") await oldTransport;
  });

  const old = scheduler.dispatch("old");
  const expectedRejection = expect(old).rejects.toThrow("receipt rejected");
  const next = scheduler.dispatch("next");
  await expect.poll(() => started).toEqual(["old"]);
  scheduler.playbackDone();
  rejectOld(new Error("receipt rejected"));
  await expectedRejection;
  await expect(next).resolves.toBe(true);
  expect(started).toEqual(["old", "next"]);
  expect(scheduler.hasActivePlayback).toBe(true);
  expect(scheduler.hasPendingPlayback).toBe(true);
  scheduler.playbackDone();
  expect(scheduler.hasPendingPlayback).toBe(false);
});

test("late rejection from a stopped voice is a cancellation, not a new voice failure", async () => {
  let rejectOld!: (reason: Error) => void;
  const oldTransport = new Promise<void>((_, reject) => { rejectOld = reject; });
  const sent: string[] = [];
  const scheduler = new PlaybackAwareCommandScheduler<string>(async command => {
    sent.push(command);
    if (command === "old") await oldTransport;
  });
  const old = scheduler.dispatch("old");
  const oldCancelled = expect(old).resolves.toBe(false);
  await expect.poll(() => sent).toEqual(["old"]);
  scheduler.interrupt();
  const next = scheduler.dispatch("new");
  rejectOld(new Error("late old transport error"));
  await oldCancelled;
  await expect(next).resolves.toBe(true);
  expect(sent).toEqual(["old", "new"]);
  expect(scheduler.hasPendingPlayback).toBe(true);
  scheduler.playbackDone();
  expect(scheduler.hasPendingPlayback).toBe(false);
});

test("STOP releases a browser audio unlock that never resolves", async () => {
  let resumeOld!: () => void;
  const oldUnlock = new Promise<void>((done) => { resumeOld = done; });
  const queued: string[] = [];
  const played: string[] = [];
  const scheduler = new PlaybackAwareCommandScheduler<string>(async (command, signal) => {
    queued.push(command);
    if (await resumeBrowserVoice(() => command === "old" ? oldUnlock : Promise.resolve(), signal)) {
      played.push(command);
    }
  });
  const old = scheduler.dispatch("old");
  const stale = scheduler.dispatch("stale");
  await expect.poll(() => queued).toEqual(["old"]);
  scheduler.interrupt();
  const next = scheduler.dispatch("new");
  await expect.poll(() => played, { timeout: 500 }).toEqual(["new"]);
  await expect(old).resolves.toBe(false);
  await expect(stale).resolves.toBe(false);
  await expect(next).resolves.toBe(true);
  resumeOld();
  await oldUnlock;
  expect(played).toEqual(["new"]);
  expect(queued).toEqual(["old", "new"]);
  scheduler.playbackDone();
  expect(scheduler.hasPendingPlayback).toBe(false);
});

test("browser retries with a fresh audio context after the output closes", async ({ page }) => {
  await page.route("**/audio-context-fixture", (route) =>
    route.fulfill({ contentType: "text/html", body: "<button>Read again</button>" }));
  await page.goto("/audio-context-fixture");
  await page.evaluate(async () => {
    const modulePath = "/media-runtime.js";
    const { ensureRuntimeAudioContext } = await import(modulePath);
    const old = ensureRuntimeAudioContext(null);
    await old.close();
    document.querySelector("button")!.addEventListener("click", async () => {
      const current = ensureRuntimeAudioContext(old);
      try {
        await current.resume();
        if (current === old || ensureRuntimeAudioContext(current) !== current) throw new Error("wrong context");
        const source = current.createBufferSource();
        source.buffer = current.createBuffer(1, 960, 48_000);
        source.connect(current.destination);
        source.onended = () => {
          document.title = "finished";
          void current.close();
        };
        source.start();
      } catch {
        document.title = "failed";
      }
    });
  });
  await page.getByRole("button", { name: "Read again" }).click();
  await expect(page).toHaveTitle("finished");
});

for (const mode of ["output closure", "premature source end", "output unlock timeout", "output unlock false success", "output start failure", "output routing failure", "output source failure", "output stall", "running clock stall", "brief output suspension", "delivery receipt stall", "finished receipt stall", "delivery receipt declined", "finished receipt declined"] as const) test(`${mode} does not confirm unfinished browser playback and permits a fresh phrase`, async ({ page }) => {
  const built = readFileSync(new URL("../dist/app.js", import.meta.url), "utf8");
  const dispatcher = built.slice(built.indexOf("const stopBrowserPlayback"), built.indexOf("const voiceCommandScheduler"));
  await page.route("**/local-playback-fixture", route => route.fulfill({
    contentType: "text/html",
    body: '<button>Speak</button><button>Change output</button><button>Resume output</button><output></output><script type="module" src="/local-playback-fixture.js"></script>',
  }));
  await page.route("**/local-playback-fixture.js", route => route.fulfill({
    contentType: "text/javascript",
    body: `
      import { ensureRuntimeAudioContext } from "/media-runtime.js";
      import { awaitBrowserVoiceReceipt, resumeBrowserVoice, PlaybackAwareCommandScheduler } from "/voice-command-scheduler.js";
      let browserPlaybackSource = null, browserPlaybackContext = null, browserPlaybackDetach = null;
      let voiceDeliveryGeneration = 0, localVoiceSession = true, activeVoiceEvidence = null, count = 0;
      let releaseFirstUnlock;
      if (${JSON.stringify(mode)}.startsWith("output unlock") || ${JSON.stringify(mode)} === "output start failure" || ${JSON.stringify(mode)} === "output routing failure" || ${JSON.stringify(mode)} === "output source failure") {
        let created = 0;
        window.__vprMediaRuntime = { AudioContext: function () {
          const context = new window.AudioContext();
          if (++created === 1) {
            if (${JSON.stringify(mode)} === "output source failure") {
              context.createBufferSource = () => { throw new Error("SOURCE_DEVICE_LOST"); };
            } else if (${JSON.stringify(mode)} === "output start failure" || ${JSON.stringify(mode)} === "output routing failure") {
              const createSource = context.createBufferSource.bind(context);
              context.createBufferSource = () => {
                const source = createSource();
                if (${JSON.stringify(mode)} === "output routing failure") {
                  source.connect = () => { throw new Error("CONNECT_DEVICE_LOST"); };
                } else {
                  source.start = () => { throw new Error("START_DEVICE_LOST"); };
                }
                return source;
              };
            } else if (${JSON.stringify(mode)} === "output unlock timeout") {
              context.resume = () => new Promise(resolve => { releaseFirstUnlock = resolve; });
            } else {
              // No statechange event follows a successful promise if the
              // device was already suspended and never actually unlocked.
              context.resume = () => Promise.resolve();
              Object.defineProperty(context, "state", {get: () => "suspended"});
            }
          }
          return context;
        } };
      }
      const events = [], out = document.querySelector("output");
      const record = (value) => { events.push(value); out.textContent = events.join(" "); };
      const api = async (path, receipt, signal) => {
        const name = path.split("/").at(-1);
        const first = receipt.evidence_output_sequence === 1;
        if (first && (name === "client-delivery-sent" && ${JSON.stringify(mode)} === "delivery receipt stall"
          || name === "browser-playback-ended" && ${JSON.stringify(mode)} === "finished receipt stall")) {
          record(name + "-pending:1");
          return new Promise((resolve, reject) => {
            signal?.addEventListener("abort", () => { record(name + "-cancelled:1"); reject(signal.reason); }, {once: true});
            window.releaseStaleReceipt = resolve;
          });
        }
        if (first && (name === "client-delivery-sent" && ${JSON.stringify(mode)} === "delivery receipt declined"
          || name === "browser-playback-ended" && ${JSON.stringify(mode)} === "finished receipt declined")) {
          record(name + "-declined:1");
          return {ok:false};
        }
        record(name + ":" + receipt.evidence_output_sequence);
        return {ok:true};
      };
      const setStatus = (value) => record(value);
      const updateControls = () => {};
      const interruptAvatar = async () => {
        voiceDeliveryGeneration += 1;
        stopBrowserPlayback();
        voiceCommandScheduler.interrupt();
        record("interrupted");
        return true;
      };
      ${dispatcher}
      const voiceCommandScheduler = new PlaybackAwareCommandScheduler(dispatchBrowserAudio);
      document.querySelector("button").onclick = () => {
        const ordinal = ++count;
        void voiceCommandScheduler.dispatch({ channels: 1, sample_rate_hz: 8000, pcm: Array(ordinal === 1 ? (${JSON.stringify(mode)}.includes("receipt") ? 1600 : ${JSON.stringify(mode)} === "brief output suspension" ? 16000 : 80000) : 1600).fill(0),
          expected_session_sequence: 1, evidence_turn_sequence: ordinal, evidence_output_sequence: ordinal }).catch(async error => {
            await interruptAvatar(false);
            setStatus(error.message);
          });
      };
      document.querySelectorAll("button")[1].onclick = () => {
        if (${JSON.stringify(mode)} === "output unlock timeout") releaseFirstUnlock?.();
        else if (${JSON.stringify(mode)} === "output closure") void browserPlaybackContext.close();
        else if (${JSON.stringify(mode)} === "premature source end") browserPlaybackSource.stop();
        else if (${JSON.stringify(mode)} === "running clock stall") {
          const last = browserPlaybackContext.currentTime;
          Object.defineProperty(browserPlaybackContext, "currentTime", { get: () => last });
        } else void browserPlaybackContext.suspend();
      };
      document.querySelectorAll("button")[2].onclick = () => { void browserPlaybackContext.resume(); };
    `,
  }));
  await page.goto("/local-playback-fixture");
  const output = page.locator("output");
  await page.getByRole("button", { name: "Speak" }).click();
  const control = page.getByRole("button", { name: "Change output" });
  if (mode.endsWith("receipt declined")) {
    const prefix = mode.startsWith("delivery") ? "client-delivery-sent" : "browser-playback-ended";
    await expect(output).toContainText(`${prefix}-declined:1 interrupted BROWSER_AUDIO_RECEIPT_UNCONFIRMED`);
    await page.getByRole("button", { name: "Speak" }).click();
    await expect(output).toContainText("client-delivery-sent:2 browser-playback-ended:2");
    await expect(output).not.toContainText("browser-playback-ended:1");
    return;
  }
  if (mode.includes("receipt")) {
    const prefix = mode === "delivery receipt stall" ? "client-delivery-sent" : "browser-playback-ended";
    await expect(output).toContainText(prefix + "-pending:1");
    await expect(output).toContainText(prefix + "-cancelled:1 interrupted BROWSER_AUDIO_RECEIPT_TIMEOUT", { timeout: 8000 });
    await page.getByRole("button", { name: "Speak" }).click();
    await page.evaluate(() => (window as unknown as {releaseStaleReceipt():void}).releaseStaleReceipt());
    await expect(output).toContainText("client-delivery-sent:2 browser-playback-ended:2");
    await expect(output).not.toContainText("browser-playback-ended:1");
    return;
  }
  if (!mode.startsWith("output unlock") && mode !== "output start failure" && mode !== "output routing failure" && mode !== "output source failure") {
    await expect(output).toHaveText("client-delivery-sent:1");
    await control.click();
  }
  if (mode === "brief output suspension") {
    await page.getByRole("button", { name: "Resume output" }).click();
    await expect(output).toHaveText("client-delivery-sent:1 browser-playback-ended:1");
    return;
  }
  const interrupted = mode === "output closure"
    ? "client-delivery-sent:1 interrupted BROWSER_AUDIO_OUTPUT_CLOSED"
    : mode === "premature source end"
      ? "client-delivery-sent:1 interrupted BROWSER_AUDIO_ENDED_EARLY"
    : mode === "output stall" || mode === "running clock stall"
      ? "client-delivery-sent:1 interrupted BROWSER_AUDIO_OUTPUT_STALLED"
      : mode === "output unlock false success"
        ? "interrupted BROWSER_AUDIO_OUTPUT_UNAVAILABLE"
        : mode === "output start failure" ? "interrupted START_DEVICE_LOST" :
          mode === "output routing failure" ? "interrupted CONNECT_DEVICE_LOST" :
          mode === "output source failure" ? "interrupted SOURCE_DEVICE_LOST" : "interrupted BROWSER_AUDIO_OUTPUT_RESUME_TIMEOUT";
  await expect(output).toHaveText(interrupted, { timeout: 6000 });
  await page.getByRole("button", { name: "Speak" }).click();
  if (mode === "output unlock timeout") await control.click(); // old unlock resolves after interruption
  await expect(output).toHaveText(`${interrupted} client-delivery-sent:2 browser-playback-ended:2`);
});

test("owner STOP cannot offer continued use after a negative acknowledgement in an HTTP 200 response", async ({ page }) => {
  const built = readFileSync(new URL("../dist/app.js", import.meta.url), "utf8");
  const stop = built.slice(built.indexOf("const performInterruptAvatar"), built.indexOf("const interruptAvatar ="));
  const helperStart = built.indexOf("const confirmCanonicalStop");
  const helper = helperStart < 0 ? "" : built.slice(helperStart, built.indexOf("const performInterruptAvatar", helperStart));
  await page.route("**/stop-ack-fixture", route => route.fulfill({
    contentType: "text/html",
    body: '<button>STOP</button><output></output><script type="module" src="/stop-ack-fixture.js"></script>',
  }));
  await page.route("**/stop-ack-fixture.js", route => route.fulfill({
    contentType: "text/javascript",
    body: `
      const calls=[], out=document.querySelector("output");
      const record=x=>{calls.push(x);out.textContent=calls.join(" ");};
      let activeVoiceEvidence={audioStarted:true,requestSequence:1,interrupted:false},interruptEvidenceWatch=null,
        providerPlaybackInFlight=true,voiceDeliveryGeneration=0,rt0PlaybackPending=true,greetingPlaybackPending=true,
        textRequestInFlight=false,voiceRequestInFlight=false,activeClientControl=null;
      const sessionState={backend:{session_state:"active"},realtime:{control:false},setPlaybackId:()=>{}};
      const sessionEndRequest=()=>({expected_session_sequence:1});
      const api=async path=>{
        if(path==="/api/avatar/interrupt"){record("stop-200-negative");return {ok:false};}
        if(path==="/api/session/revoke"){record("revoked");sessionState.backend.session_state="revoked";return {ok:true};}
        throw Error(path);
      };
      const serverEchoStopAvailable=()=>true;
      const setLocalAudioMuted=()=>record("silent"),stopBrowserPlayback=()=>{},refreshSessionEvidence=async()=>{},
        updateControls=()=>{},syncStatus=async()=>{},setStatus=()=>{},broadcastSessionEgressFence=()=>record("fenced"),
        closePeerTransport=()=>record("disconnected"), voiceCommandScheduler={hasPendingPlayback:true,interrupt(){}};
      ${helper}
      ${stop}
      document.querySelector("button").onclick=async()=>{
        record(await performInterruptAvatar()?"ready":"not-ready");
        record(interruptEvidenceWatch?"evidence":"no-evidence");
      };
    `,
  }));
  await page.goto("/stop-ack-fixture");
  await page.getByRole("button", { name: "STOP" }).click();
  await expect(page.locator("output")).toHaveText("silent stop-200-negative fenced disconnected revoked not-ready no-evidence");
});
