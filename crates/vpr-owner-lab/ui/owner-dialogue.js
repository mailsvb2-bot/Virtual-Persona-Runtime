import { whenBootstrap } from "/bootstrap-context.js";

const { csrfToken } = await whenBootstrap();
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
const snapshot = async () => {
  const response = await fetch("/api/status", { cache: "no-store" });
  if (!response.ok) throw new Error("MEMORY_STATUS_UNAVAILABLE");
  const state = await response.json();
  updateMemory(state);
  return state;
};
const refresh = () => void snapshot().catch(() => { memoryStatus.textContent = "Состояние памяти недоступно."; });
refresh();
document.addEventListener("visibilitychange", () => { if (!document.hidden) refresh(); });
for (const id of ["close", "revoke", "connect", "connect-text", "connect-voice"]) {
  document.getElementById(id)?.addEventListener("click", () => { setTimeout(refresh, 1000); });
}
const timer = setInterval(() => { if (!memoryBusy && !document.hidden) refresh(); }, 15000);
window.addEventListener("pagehide", () => clearInterval(timer), {once: true});
