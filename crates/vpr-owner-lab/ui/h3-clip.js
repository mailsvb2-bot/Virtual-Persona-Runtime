import { whenBootstrap } from "/bootstrap-context.js";

const panel = document.getElementById("h3-clip-panel");
const button = document.getElementById("h3-clip-generate");
const status = document.getElementById("h3-clip-status");
const video = document.getElementById("h3-clip-result");
const cancel = document.getElementById("h3-clip-cancel");
let activeSequence = null;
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
    clear();
  });
}
document.getElementById("h3-clip-clear").addEventListener("click", clear);
window.addEventListener("pagehide", clear);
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
        prompt: document.getElementById("h3-clip-prompt").value,
        consent: true,
        dialogue
      })
    });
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
  }
});
