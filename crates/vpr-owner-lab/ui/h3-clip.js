import { whenBootstrap } from "/bootstrap-context.js";
import { connectAvatar, endSession, captureOwnerPcm, finishOwnerPcm, cancelOwnerPcm, ownerPcmSessionSequence } from "/app.js";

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
let recordedSequence = 0;
let generating = false;
let capture = null;
let activeSequence = null;
const cancelCapture = () => {
  if (capture) cancelOwnerPcm();
};
const discardRecording = () => {
  recorded = null;
  recordedSequence = 0;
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
engineSelect.addEventListener("change", () => {
  generation += 1;
  cancelCapture();
  discardRecording();
  clear();
  if (lastState) renderEngineDetails(lastState);
});
const snapshot = async () => {
  const response = await fetch("/api/status", { cache: "no-store", signal: AbortSignal.timeout(3000) });
  if (!response.ok) throw new Error("H3_STATUS_UNAVAILABLE");
  const state = await response.json();
  renderEngineDetails(state);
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
  if (switching || generating || capture || button.disabled) return;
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
      if (current.session_state === "active" && current.avatar_open === (target === "realtime")
          && (target === "realtime" || ownerPcmSessionSequence() === current.session_sequence)) {
        status.textContent = "Выбранный режим уже активен.";
        return;
      }
      const close = document.getElementById("close");
      if (close.disabled) throw new Error("Завершение предыдущей сессии недоступно.");
      generation += 1;
      cancelCapture();
      discardRecording();
      clear();
      await endSession("close");
      await waitFor(s => s.session_state === "closed" && !s.avatar_open);
    }
    const start = document.getElementById(target === "h3" ? "connect-text" : "connect");
    if (start.disabled) throw new Error("Выбранный движок пока недоступен.");
    await connectAvatar(target === "h3");
    await waitFor(s => s.session_state === "active" && s.session_audience === "owner"
      && s.avatar_open === (target === "realtime"));
    discardRecording();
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
const invalidate = () => {
  generation += 1;
  cancelCapture();
  discardRecording();
  clear();
};
window.addEventListener("vpr-owner-session-fenced", invalidate);
document.getElementById("interrupt")?.addEventListener("click", invalidate);
document.getElementById("h3-clip-clear").addEventListener("click", invalidate);
window.addEventListener("pagehide", invalidate);
mic.addEventListener("click", async () => {
  if (capture) { finishOwnerPcm(); return; }
  if (button.disabled || switching || engineSelect.value !== "h3") return;
  const sequence = ownerPcmSessionSequence();
  if (!sequence) {
    status.textContent = "Сначала откройте локальную сессию владельца.";
    return;
  }
  const epoch = generation;
  capture = true;
  discardRecording();
  engineSelect.disabled = true;
  applyEngine.disabled = true;
  button.disabled = true;
  mic.textContent = "Завершить запись";
  const complete = pcm => {
    if (!capture) return;
    capture = null;
    engineSelect.disabled = switching || generating;
    applyEngine.disabled = switching || generating;
    mic.textContent = "Записать вопрос (до 10 секунд)";
    button.disabled = false;
    if (epoch !== generation || !pcm || ownerPcmSessionSequence() !== sequence) return;
    recorded = pcm;
    recordedSequence = sequence;
    document.getElementById("h3-clip-mode").value = "dialogue";
    document.getElementById("h3-clip-prompt").value = "";
    status.textContent = "Вопрос записан. Нажмите «Создать видео».";
  };
  try {
    await captureOwnerPcm(complete);
  } catch (error) {
    complete(null);
    status.textContent = error.message || "MIC_UNAVAILABLE";
  }
});
document.getElementById("h3-clip-prompt").addEventListener("input", discardRecording);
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
  if (switching || generating || capture || engineSelect.value !== "h3") return;
  clear();
  const attempt = ++generation;
  generating = true;
  engineSelect.disabled = true;
  applyEngine.disabled = true;
  button.disabled = true;
  mic.disabled = true;
  try {
    const state = await snapshot();
    if (attempt !== generation || !state.h3_clip?.configured || state.session_state !== "active"
        || state.session_audience !== "owner" || !state.session_sequence || state.avatar_open
        || ownerPcmSessionSequence() !== state.session_sequence) {
      throw new Error("Сначала откройте сессию владельца.");
    }
    if (!document.getElementById("h3-clip-consent").checked) {
      throw new Error("Подтвердите разрешение на использование референсов.");
    }
    if (recorded && recordedSequence !== state.session_sequence) {
      discardRecording();
      throw new Error("Запись относится к завершённой сессии.");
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
    discardRecording();
    if (!response.ok) throw new Error((await response.json()).code || "H3_PREVIEW_FAILED");
    const clip = await response.blob();
    const current = await snapshot();
    if (attempt !== generation || current.session_state !== "active" || current.session_sequence !== state.session_sequence
        || ownerPcmSessionSequence() !== state.session_sequence) {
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
    generating = false;
    engineSelect.disabled = false;
    applyEngine.disabled = false;
    cancel.disabled = true;
    button.disabled = false;
    mic.disabled = false;
  }
});
