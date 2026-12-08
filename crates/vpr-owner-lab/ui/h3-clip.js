import { whenBootstrap } from "/bootstrap-context.js";

const panel = document.getElementById("h3-clip-panel");
const button = document.getElementById("h3-clip-generate");
const status = document.getElementById("h3-clip-status");
const video = document.getElementById("h3-clip-result");
const cancel = document.getElementById("h3-clip-cancel");
const mic = document.getElementById("h3-clip-mic");
const engineSelect = document.getElementById("h3-clip-engine");
const applyEngine = document.getElementById("h3-engine-apply");
let switching = false;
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
const details = document.getElementById("h3-engine-details");
let lastState = null;
const memoryPanel = document.getElementById("owner-dialogue-panel");
const memoryDays = document.getElementById("owner-dialogue-days");
const memoryStatus = document.getElementById("owner-dialogue-status");
let memoryBusy = false;
let memoryEdited = false;
memoryDays.addEventListener("change", () => { memoryEdited = true; });
const updateMemory = state => {
  const memory = state.owner_dialogue;
  memoryPanel.hidden = !memory?.supported;
  if (!memory?.supported) return;
  if (!memoryEdited) memoryDays.value = String(memory.retention_days);
  memoryStatus.textContent = "Сохранено пар вопрос–ответ: " + memory.saved_exchanges;
};
const saveMemory = async erase => {
  if (memoryBusy) return;
  if (erase && !window.confirm("Удалить сохранённую историю разговора? Личность не изменится.")) return;
  memoryBusy = true;
  try {
    const current = await snapshot();
    if (!["none", "closed"].includes(current.session_state)) throw new Error("Сначала закройте сессию.");
    const response = await fetch("/api/owner/dialogue/settings", {
      method: "POST",
      headers: {"Content-Type": "application/json", "X-VPR-CSRF": csrfToken},
      body: JSON.stringify({retention_days: Number(memoryDays.value), erase})
    });
    if (!response.ok) throw new Error("Настройки не сохранены.");
    memoryEdited = false;
    await snapshot();
    memoryStatus.textContent = erase ? "История удалена." : "Настройки сохранены.";
  } catch (error) {
    memoryStatus.textContent = error.message;
  } finally { memoryBusy = false; }
};
document.getElementById("owner-dialogue-save").addEventListener("click", () => void saveMemory(false));
document.getElementById("owner-dialogue-erase").addEventListener("click", () => void saveMemory(true));
const renderEngineDetails = state => {
  lastState = state;
  const realtime = engineSelect.value === "realtime";
  const quote = realtime ? state.h3_clip?.realtime_quote : state.h3_clip?.quote;
  const price = quote
    ? " Максимальный резерв за операцию аватара: " +
      (Number(quote.maximum_charge_microunits) / 1000000).toLocaleString("ru-RU", {maximumFractionDigits: 6}) +
      " " + quote.currency + ". STT и LLM отдельно; итог по подтверждённому расходу."
    : " Подтверждённый тариф недоступен; это не бесплатный режим.";
  details.textContent = (realtime
    ? "Видеосвязь через настроенного провайдера."
    : "Текст и голос → видеоответ, не видеозвонок.") + price;
};
engineSelect.addEventListener("change", () => { if (lastState) renderEngineDetails(lastState); });
const snapshot = async () => {
  const response = await fetch("/api/status", { cache: "no-store" });
  if (!response.ok) throw new Error("H3_STATUS_UNAVAILABLE");
  const state = await response.json();
  renderEngineDetails(state);
  updateMemory(state);
  return state;
};
try {
  const state = await snapshot();
  panel.hidden = !state.h3_clip?.configured;
} catch {
  panel.hidden = true;
}
const waitFor = async predicate => {
  const deadline = performance.now() + 15000;
  while (performance.now() < deadline) {
    const current = await snapshot();
    if (predicate(current)) return current;
    await new Promise(resolve => setTimeout(resolve, 250));
  }
  throw new Error("Переход не подтверждён сервером. Новый движок не запускается.");
};
applyEngine.addEventListener("click", async () => {
  if (switching || activeSequence || capture || button.disabled) return;
  switching = true;
  applyEngine.disabled = true;
  engineSelect.disabled = true;
  button.disabled = true;
  mic.disabled = true;
  const target = engineSelect.value;
  try {
    const current = await snapshot();
    if (current.session_audience === "visitor" ||
        document.getElementById("session-audience").value !== "owner") {
      throw new Error("Выберите сессию владельца.");
    }
    if (!document.getElementById("consent").checked) throw new Error("Подтвердите согласие на сессию.");
    if (!["none", "closed"].includes(current.session_state)) {
      if (current.session_state === "active" && current.avatar_open === (target === "realtime")) {
        status.textContent = "Выбранный режим уже активен.";
        return;
      }
      const close = document.getElementById("close");
      if (close.disabled) throw new Error("Завершение предыдущей сессии недоступно.");
      close.click();
      await waitFor(s => s.session_state === "closed" && !s.avatar_open);
    }
    const start = document.getElementById(target === "h3" ? "connect-text" : "connect");
    if (start.disabled) throw new Error("Выбранный движок пока недоступен.");
    start.click();
    await waitFor(s => s.session_state === "active" && s.session_audience === "owner"
      && s.avatar_open === (target === "realtime"));
    recorded = null;
    clear();
    status.textContent = target === "h3"
      ? "Локальный режим готов к запросу видеоответа."
      : "Используйте обычные кнопки разговора с аватаром.";
  } catch (error) {
    status.textContent = error.message || "ENGINE_SWITCH_FAILED";
  } finally {
    switching = false;
    applyEngine.disabled = false;
    engineSelect.disabled = false;
    button.disabled = false;
    mic.disabled = false;
  }
});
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
  if (button.disabled || switching || engineSelect.value !== "h3") return;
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
  if (switching || engineSelect.value !== "h3") return;
  clear();
  const attempt = ++generation;
  button.disabled = true;
  mic.disabled = true;
  try {
    const state = await snapshot();
    if (!state.h3_clip?.configured || state.session_state !== "active" || !state.session_sequence || state.avatar_open) {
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
