import { whenBootstrap } from "/bootstrap-context.js";

const panel = document.getElementById("h3-clip-panel");
const button = document.getElementById("h3-clip-generate");
const status = document.getElementById("h3-clip-status");
const video = document.getElementById("h3-clip-result");
const cancel = document.getElementById("h3-clip-cancel");
const mic = document.getElementById("h3-clip-mic");
const engineSelect = document.getElementById("h3-clip-engine");
let recorded = null;
let capture = null;
let activeSequence = null;
const stopCapture = () => {
  if (capture) capture();
};
let objectUrl = null;
let generation = 0;
const clear = () => {
  video.pause();
  video.removeAttribute("src");
  video.hidden = true;
  if (objectUrl) URL.revokeObjectURL(objectUrl);
  objectUrl = null;
};

const { csrfToken } = await whenBootstrap();
const snapshot = async () => {
  const response = await fetch("/api/status", { cache: "no-store" });
  if (!response.ok) throw new Error("H3_STATUS_UNAVAILABLE");
  return response.json();
};
try {
  const state = await snapshot();
  panel.hidden = !state.h3_clip?.configured;
} catch {
  panel.hidden = true;
}
for (const id of ["close", "revoke", "interrupt"]) {
  document.getElementById(id)?.addEventListener("click", () => {
    generation += 1;
    stopCapture();
    recorded = null;
    clear();
  });
}
document.getElementById("h3-clip-clear").addEventListener("click", clear);
window.addEventListener("pagehide", () => { stopCapture(); recorded = null; clear(); });
mic.addEventListener("click", async () => {
  if (capture) { stopCapture(); return; }
  if (button.disabled) return;
  const epoch = generation;
  let stream;
  let context;
  let timer;
  const samples = [];
  let count = 0;
  let stopped = false;
  const finish = () => {
    if (stopped) return;
    stopped = true;
    clearTimeout(timer);
    stream?.getTracks().forEach(track => track.stop());
    if (context) void context.close();
    capture = null;
    mic.textContent = "Записать вопрос (до 10 секунд)";
    button.disabled = false;
    if (epoch !== generation || !count) return;
    recorded = Array.from(new Uint8Array(count * 2));
    let offset = 0;
    for (const chunk of samples) {
      for (const value of chunk) {
        const sample = Math.round(Math.max(-1, Math.min(1, value)) * 32767);
        recorded[offset++] = sample & 255;
        recorded[offset++] = (sample >> 8) & 255;
      }
    }
    document.getElementById("h3-clip-mode").value = "dialogue";
    document.getElementById("h3-clip-prompt").value = "";
    status.textContent = "Вопрос записан. Нажмите «Создать видео».";
  };
  capture = finish;
  recorded = null;
  button.disabled = true;
  mic.textContent = "Завершить запись";
  try {
    stream = await navigator.mediaDevices.getUserMedia({audio: {channelCount: 1}});
    if (stopped || epoch !== generation) { stream.getTracks().forEach(track => track.stop()); finish(); return; }
    context = new AudioContext({sampleRate: 16000});
    if (context.sampleRate !== 16000) throw new Error("MIC_SAMPLE_RATE_UNSUPPORTED");
    await context.audioWorklet.addModule("/mic-worklet.js");
    if (stopped || epoch !== generation) { finish(); return; }
    const source = context.createMediaStreamSource(stream);
    const node = new AudioWorkletNode(context, "vpr-mic-capture");
    const silent = context.createGain();
    silent.gain.value = 0;
    source.connect(node).connect(silent).connect(context.destination);
    node.port.onmessage = event => {
      if (stopped) return;
      const chunk = new Float32Array(event.data).slice(0, 160000 - count);
      samples.push(chunk);
      count += chunk.length;
      if (count >= 160000) finish();
    };
    await context.resume();
    timer = setTimeout(finish, 10000);
  } catch (error) {
    finish();
    status.textContent = error.message || "MIC_UNAVAILABLE";
  }
});
document.getElementById("h3-clip-prompt").addEventListener("input", () => { recorded = null; });
cancel.addEventListener("click", async () => {
  if (!activeSequence) return;
  generation += 1;
  clear();
  cancel.disabled = true;
  status.textContent = "Запрошена остановка генерации…";
  try {
    const response = await fetch("/api/avatar/interrupt", {
      method: "POST",
      headers: {"Content-Type": "application/json", "X-VPR-CSRF": csrfToken},
      body: JSON.stringify({expected_session_sequence: activeSequence})
    });
    if (!response.ok) throw new Error("H3_STOP_UNCONFIRMED");
    status.textContent = "Запрос остановки принят. Ожидается завершение операции.";
  } catch (error) {
    status.textContent = error.message;
  }
});
button.addEventListener("click", async () => {
  clear();
  const attempt = ++generation;
  button.disabled = true;
  mic.disabled = true;
  try {
    const state = await snapshot();
    if (!state.h3_clip?.configured || state.session_state !== "active" || !state.session_sequence) {
      throw new Error("Сначала откройте сессию владельца.");
    }
    if (!document.getElementById("h3-clip-consent").checked) {
      throw new Error("Подтвердите разрешение на использование референсов.");
    }
    activeSequence = state.session_sequence;
    cancel.disabled = false;
    const dialogue = document.getElementById("h3-clip-mode").value === "dialogue";
    status.textContent = dialogue ? "Формирование ответа и генерация видео…" : "Генерация аудио и видео…";
    const response = await fetch("/api/h3/preview", {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        "X-VPR-CSRF": csrfToken,
        "X-VPR-Session-Sequence": String(state.session_sequence)
      },
      body: JSON.stringify({
        prompt: recorded ? "" : document.getElementById("h3-clip-prompt").value,
        pcm: recorded,
        engine: engineSelect.value,
        consent: true,
        dialogue
      })
    });
    recorded = null;
    if (!response.ok) throw new Error((await response.json()).code || "H3_PREVIEW_FAILED");
    const clip = await response.blob();
    const current = await snapshot();
    if (attempt !== generation || current.session_state !== "active" || current.session_sequence !== state.session_sequence) {
      throw new Error("Сессия закрыта.");
    }
    objectUrl = URL.createObjectURL(clip);
    video.src = objectUrl;
    video.hidden = false;
    status.textContent = dialogue ? "Ответ Persona готов. Можно задать следующий вопрос." : "Видео получено. Проверьте голос, внешность и синхронизацию.";
  } catch (error) {
    status.textContent = error.message || "H3_PREVIEW_FAILED";
  } finally {
    activeSequence = null;
    cancel.disabled = true;
    button.disabled = false;
    mic.disabled = false;
  }
});
