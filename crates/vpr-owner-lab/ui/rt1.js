"use strict";

(() => {
  const el = (id) => document.getElementById(id);
  const status = el("status");
  const buttons = ["provision", "owner-refresh", "publish", "pause", "unpublish", "copy-invite", "join", "leave", "speak", "interrupt", "send-text"];
  const visitorOnly = window.location.pathname === "/rt1/visit";

  // Fragment credentials are never sent to the server by an HTTP GET.
  // Consume and remove them before bootstrap, media or provider calls.
  function importVisitorInvite() {
    const fragment = window.location.hash;
    if (!fragment) return;
    window.history.replaceState(null, "", window.location.pathname + window.location.search);
    if (!visitorOnly) return;
    const params = new URLSearchParams(fragment.slice(1));
    const token = params.get("invite");
    if (token && /^[a-zA-Z0-9_-]{32,256}$/.test(token)) {
      el("visitor-token").value = token;
    }
  }
  if (visitorOnly) {
    el("owner-panel").hidden = true;
    el("rt1-heading").textContent = "Persona · Посетитель";
    el("rt1-description").textContent =
      "Разговор с Persona доступен по действующему приглашению. Согласие на аудио- и видеосессию требуется отдельно.";
    document.title = "Persona — посетитель RT1";
  }
  importVisitorInvite();
  // Memory is an explicit staging feature. Never display unusable controls
  // or let an absent PostgreSQL integration masquerade as an enabled product.
  el("memory-panel").hidden = true;
  el("memory-admin-refresh").hidden = true;

  function visitorInviteLink(token) {
    if (!/^[a-zA-Z0-9_-]{32,256}$/.test(token)) {
      throw new Error("Сервер вернул некорректный код приглашения.");
    }
    const configured = ownerSnapshot?.public_visitor_origin;
    // The public origin comes ONLY from the authenticated owner/status API.
    // Never accept a URL provided by the invite or visitor's query string.
    const origin = configured || window.location.origin;
    const address = new URL("/rt1/visit", origin);
    if (configured && (address.protocol !== "https:" || address.origin !== configured)) {
      throw new Error("Неверный публичный адрес посетителя.");
    }
    address.hash = "invite=" + encodeURIComponent(token);
    return address.href;
  }

  function clearOwnerInvite() {
    el("invite-token").value = "";
    el("invite-link").value = "";
    el("copy-invite").disabled = true;
  }
  let csrf = "";
  let bootstrapRequest = null;
  let memoryConfigured = false;
  let peer = null;
  let liveKitRoom = null;
  let liveKitAudioTrack = null;
  let liveKitVideoTrack = null;
  let sessionId = null;
  let stopping = false;
  const STOP_REPLY_TIMEOUT_MS = 30_000;
  let checking = null;
  let microphone = null;
  let voiceEnabled = false;
  let voiceController = null;
  const voiceInFlight = () => voiceController !== null;
  let textInFlight = false;
  // A timed-out HTTP request is not evidence that server-side TTS/PCM stopped.
  // Keep the session closed to new turns until explicit remote STOP/close.
  let turnDeliveryUncertain = false;
  let textController = null;
  let textRequestEpoch = 0;
  let microphonePending = false;
  let microphoneRequest = 0;
  let voiceRequestEpoch = 0;
  let pageHidden = false;
  let audioUnlockRequest = null;
  // A status response is only valid for the exact owner key that requested it.
  // This is a read-only projection of the ONE canonical workspace, not a
  // browser-side authority or a second PersonaVersion.
  let ownerSnapshot = null;
  let ownerSnapshotToken = "";
  let ownerStatusEpoch = 0;
  let ownerBusy = false;

  // The legacy status field names say minor_units, but the canonical ledger
  // is denominated in millionths. Never silently round unsafe JSON integers.
  function formatBudget(amount, currency) {
    if (amount == null) return "—";
    if (!currency || !Number.isSafeInteger(amount) || amount < 0) return "недоступно";
    const value = BigInt(amount);
    const fraction = String(value % 1000000n).padStart(6, "0").replace(/0+$/, "");
    return String(value / 1000000n) + (fraction ? "." + fraction : "") + " " + currency;
  }

  function renderReferences(snapshot) {
    const enabled = Boolean(snapshot && !visitorOnly && !ownerBusy);
    const available = snapshot?.reference_storage_available === true;
    el("reference-panel").disabled = !enabled;
    el("reference-file").disabled = !enabled || !available;
    el("reference-consent").disabled = !enabled || !available;
    el("reference-retain").disabled = !enabled || !available || !el("reference-file").files[0] || !el("reference-consent").checked;
    el("reference-erase").disabled = !enabled;
    if (!snapshot) {
      el("reference-file").value = "";
      el("reference-consent").checked = false;
      el("reference-status").textContent = "";
      el("preparation-status").textContent = "";
      el("appearance-model-status").textContent = "";
      el("preparation-queue").disabled = true;
      el("preparation-start").disabled = true;
      el("preparation-cancel").disabled = true;
      return;
    }
    const items = Array.isArray(snapshot.references) ? snapshot.references : [];
    const descriptions = items.map((item) =>
      (item.kind === "voice" ? "Голос" : "Внешность") + ": сохранён (" + item.bytes + " байт), версия " + item.persona_version + " · SHA-256 " + item.sha256
    );
    el("reference-status").textContent = descriptions.join(" · ") +
      (available ? (items.length ? "" : "Материалов пока нет.") : " · Защищённое хранение недоступно.") +
      " Подготовка модели не подтверждена.";
    const selectedModel = { "musetalk-v15": "MuseTalk 1.5", "soulx-flashhead-lite": "SoulX-FlashHead Lite" }[snapshot.appearance_preparation_provider];
    const modelState = snapshot.appearance_preparation_configuration_status;
    el("appearance-model-status").textContent = modelState === "configured" && selectedModel
      ? "Модель подготовки внешности: " + selectedModel + ". Настроена оператором; готовность GPU не подтверждена."
      : modelState === "invalid" ? "Конфигурация подготовки внешности недоступна или некорректна."
      : "Отдельная модель подготовки внешности не настроена. Доступность резервного сценария определяется сервером.";
    const attempts = Array.isArray(snapshot.preparation) ? snapshot.preparation : [];
    const kind = el("reference-kind").value;
    const relevant = attempts.filter((item) => item.reference?.kind === kind);
    const current = relevant.find((item) => item.reference.persona_version === snapshot.persona_version && items.some((ref) => ref.kind === kind && ref.sha256 === item.reference.sha256));
    const unresolved = relevant.some((item) => item.dispatch_unresolved || ["preparing", "validating"].includes(item.state));
    const active = current && ["queued", "preparing", "validating"].includes(current.state);
    el("preparation-queue").disabled = !enabled || !available || unresolved || Boolean(active) || !items.some((item) => item.kind === kind);
    el("preparation-start").disabled = !enabled || !available || current?.state !== "queued" || unresolved;
    el("preparation-cancel").disabled = !enabled || !active;
    const labels = { queued: "В очереди", preparing: "Подготовка", validating: "Проверка", failed: "Ошибка", cancelled: "Отменено" };
    el("preparation-status").textContent = relevant.map((item) => (kind === "appearance" && item.state === "validating" && item.resource_id && !item.dispatch_unresolved ? "Фото подготовлено для проверки в H3" : labels[item.state] || "Неизвестный статус") + (item.dispatch_unresolved ? " — требуется сверка" : "")).join(" · ") || "Заданий нет. Создайте задание для сохранённого материала.";
  }

  function renderOwnerControls() {
    const key = el("owner-token").value.trim();
    const authorized = key && ownerSnapshotToken === key && ownerSnapshot;
    const publication = authorized ? ownerSnapshot.publication_status : null;
    renderReferences(authorized ? ownerSnapshot : null);
    for (const id of ["budget-limit", "budget-save", "rights-id", "rights-revoke"]) {
      el(id).disabled = Boolean(visitorOnly || ownerBusy || !authorized);
    }
    const currency = authorized ? ownerSnapshot.budget_currency : null;
    el("budget-currency").disabled = Boolean(visitorOnly || ownerBusy || !authorized || currency);
    if (currency) el("budget-currency").value = currency;
    if (!authorized) {
      el("budget-currency").value = "";
      el("budget-limit").value = "";
      el("rights-id").value = "";
    }
    el("owner-refresh").disabled = visitorOnly || ownerBusy || !key;
    el("owner-claims-load").disabled = Boolean(visitorOnly || ownerBusy || !authorized);
    if (!authorized) el("owner-claims").replaceChildren();
    el("provision").disabled = visitorOnly || ownerBusy || Boolean(key);
    el("publish").disabled = visitorOnly || ownerBusy || !authorized || publication === "published";
    el("pause").disabled = visitorOnly || ownerBusy || !authorized || publication !== "published";
    el("unpublish").disabled = visitorOnly || ownerBusy || !authorized ||
      !["published", "paused"].includes(publication);
    el("persona-version").value = authorized ? String(ownerSnapshot.persona_version) : "";
    el("copy-invite").disabled = visitorOnly || ownerBusy || !authorized ||
      publication !== "published" || !el("invite-link").value;
    el("owner-rights-budget").textContent = authorized
      ? "Записей о правах: " + (ownerSnapshot.representation_rights_count ?? "неизвестно") +
        " · Остаток бюджета: " + formatBudget(ownerSnapshot.budget_remaining_minor_units, currency) +
        " · Подтверждённые расходы: " + formatBudget(ownerSnapshot.budget_confirmed_minor_units, currency) +
        " · Резерв: " + formatBudget(ownerSnapshot.budget_reserved_minor_units, currency) +
        " · Ожидают STOP: " + (ownerSnapshot.budget_pending_stop ?? "—") +
        " · Ожидают расчёта: " + (ownerSnapshot.budget_pending_receipt ?? "—") +
        " · Без корреляции: " + (ownerSnapshot.budget_pending_unbound ?? "—")
      : "";
    const publicationLabel = {
      private: "закрыта", published: "опубликована",
      paused: "приостановлена", unpublished: "снята с публикации"
    };
    el("owner-state").textContent = authorized
      ? "Persona " + ownerSnapshot.persona_id + " · версия " + ownerSnapshot.persona_version +
        " · публикация: " + (publicationLabel[publication] || "не создана")
      : "Введите и проверьте действующий ключ владельца. Версия Persona не задаётся вручную.";
  }

  async function refreshOwnerStatus() {
    const token = el("owner-token").value.trim();
    const epoch = ++ownerStatusEpoch;
    ownerSnapshot = null;
    ownerSnapshotToken = "";
    renderOwnerControls();
    if (!token) return;
    try {
      const snapshot = await api("/api/rt1/owner/status", { owner_token: token });
      if (epoch !== ownerStatusEpoch || el("owner-token").value.trim() !== token) return;
      if (!Number.isSafeInteger(snapshot.persona_version) || snapshot.persona_version < 1 ||
          typeof snapshot.persona_id !== "string" ||
          (snapshot.budget_currency != null && !["USD", "RUB", "EUR", "CNY"].includes(snapshot.budget_currency)) ||
          ![null, "private", "published", "paused", "unpublished"].includes(snapshot.publication_status) ||
          (snapshot.public_visitor_origin != null &&
            (typeof snapshot.public_visitor_origin !== "string" ||
             !/^https:\/\/[a-zA-Z0-9.-]+$/.test(snapshot.public_visitor_origin)))) {
        throw new Error("Сервер вернул некорректный статус Persona.");
      }
      ownerSnapshot = snapshot;
      ownerSnapshotToken = token;
      // Metadata belongs to the exact authenticated owner status response.
      // No raw media, token, or cached readiness is persisted in the browser.
      if (snapshot.publication_status !== "published") clearOwnerInvite();
      renderOwnerControls();
      return { token, epoch, snapshot };
    } catch (error) {
      if (epoch !== ownerStatusEpoch || el("owner-token").value.trim() !== token) return;
      ownerSnapshot = null;
      ownerSnapshotToken = "";
      renderOwnerControls();
      message("Не удалось подтвердить ключ владельца: " + String(error.message || error), true);
    }
  }

  el("owner-token").addEventListener("input", () => {
    // Retain the selected modality during same-owner status refreshes only.
    el("reference-kind").value = "voice";
    // Invalidate immediately, including responses already in flight.
    // A token issued to the previous owner must not remain in the current UI.
    clearOwnerInvite();
    ownerStatusEpoch += 1;
    ownerSnapshot = null;
    ownerSnapshotToken = "";
    renderOwnerControls();
  });
  el("owner-token").addEventListener("change", () => { void refreshOwnerStatus(); });
  el("owner-refresh").addEventListener("click", () => { void refreshOwnerStatus(); });

  function message(text, problem = false) {
    status.textContent = text;
    status.dataset.error = String(problem);
  }

  // Display actionable canonical reason codes, never provider/private details.
  // Keep the exact safe code visible for support and existing browser tests.
  function userError(code) {
    const explanation = {
      AUTH_REVOKED: "Доступ к разговору отозван. Подключитесь заново по действующему приглашению.",
      AUTH_EXPIRED: "Срок доступа истёк. Запросите новое приглашение.",
      RT1_CAPTURE_ANSWER_STALE: "Вопрос уже изменился. Загрузите текущее состояние регистрации.",
      RT1_CAPTURE_ANSWER_CONTEXT_REQUIRED: "Обновите страницу и загрузите текущее состояние регистрации.",
      AUTH_SCOPE_DENIED: "Для этого действия не хватает разрешений.",
      CONSENT_REQUIRED: "Для разговора необходимо согласие.",
      EGRESS_DENIED: "Отправка запроса этому провайдеру запрещена.",
      PROVIDER_UNAVAILABLE: "Сервис ответа сейчас недоступен. Повторите попытку позже.",
      PROVIDER_RATE_LIMITED: "Достигнут лимит запросов провайдера. Попробуйте позже.",
      PROVIDER_TIMEOUT: "Провайдер не ответил вовремя. Проверьте состояние сеанса.",
      BUDGET_EXHAUSTED: "Достигнут установленный бюджет разговора.",
      TURN_CANCELLED: "Ответ был прерван.",
      PREPARATION_FAILED: "Представление Persona пока не подготовлено.",
      RT1_MICROPHONE_QUEUE_UNAVAILABLE: "Не удалось передать запись микрофона.",
      RT1_REMOTE_MEDIA_STOP_UNCONFIRMED: "Остановка аудио и видео ещё не подтверждена."
    };
    return explanation[code] ? explanation[code] + " (" + code + ")" : code;
  }

  // The same scope-specific bootstrap owns CSRF and the optional memory
  // capability for both the initial page and every subsequent API call.
  // Never create a sender before a visitor has seen the confirmed controls.
  function ensureBootstrap() {
    if (csrf) return Promise.resolve();
    if (bootstrapRequest) return bootstrapRequest;
    const controller = new AbortController();
    const timeout = setTimeout(() => controller.abort(), 10_000);
    bootstrapRequest = (async () => {
      const boot = await fetch(visitorOnly ? "/api/rt1/visitor/bootstrap" : "/api/bootstrap", {
        cache: "no-store",
        credentials: "same-origin",
        signal: controller.signal
      });
      if (!boot.ok) throw new Error("Не удалось получить защиту сессии.");
      const payload = await boot.json();
      if (typeof payload?.csrf_token !== "string" || !payload.csrf_token.trim() || pageHidden || controller.signal.aborted) {
        throw new Error("Не удалось получить защиту сессии.");
      }
      csrf = payload.csrf_token;
      memoryConfigured = payload.rt1_memory_configured === true;
      el("memory-panel").hidden = !memoryConfigured;
      el("memory-admin-refresh").hidden = !memoryConfigured || visitorOnly;
    })().catch(() => {
      // Fixed safe error, never echo a response or private request details.
      throw new Error("Не удалось проверить настройки разговора. Повторите проверку.");
    }).finally(() => {
      clearTimeout(timeout);
      bootstrapRequest = null;
      renderVisitorActions();
    });
    renderVisitorActions();
    return bootstrapRequest;
  }

  async function api(path, data, signal) {
    await ensureBootstrap();
    const response = await fetch(path, {
      method: "POST",
      cache: "no-store",
      credentials: "same-origin",
      headers: { "Content-Type": "application/json", "X-VPR-CSRF": csrf },
      body: JSON.stringify(data),
      signal
    });
    const payload = await response.json();
    if (!response.ok) {
      const error = new Error(userError(payload.code || "Ошибка сервера"));
      error.httpStatus = response.status;
      throw error;
    }
    return payload;
  }

  // Best effort only: an HTTP request is not evidence of remote RTP STOP.
  // The server's durable worker remains the authority for cleanup/retries.
  function requestKeepaliveClose(id) {
    const body = JSON.stringify({ session_id: id });
    void fetch("/api/rt1/visitor/close", {
      method: "POST",
      keepalive: true,
      credentials: "same-origin",
      headers: { "Content-Type": "application/json", "X-VPR-CSRF": csrf },
      body
    }).catch(() => {});
  }

  function renderVisitorActions() {
    el("join").disabled = ownerBusy || stopping || Boolean(sessionId) || pageHidden || Boolean(bootstrapRequest);
    // Local terminal intent is never serialized behind an unrelated owner or memory HTTP response.
    el("leave").disabled = !sessionId || stopping || pageHidden;
    el("speak").disabled = ownerBusy || !sessionId || stopping || pageHidden || !voiceEnabled || voiceInFlight() || microphonePending || turnDeliveryUncertain;
    el("interrupt").disabled = ownerBusy || !sessionId || stopping || pageHidden || (!voiceEnabled && !textInFlight) || microphonePending;
    el("send-text").disabled = ownerBusy || !sessionId || stopping || pageHidden || textInFlight || voiceInFlight() || turnDeliveryUncertain;
  }

  async function busy(task) {
    if (ownerBusy) return;
    ownerBusy = true;
    buttons.forEach((id) => { el(id).disabled = true; });
    renderVisitorActions();
    if (!visitorOnly) {
      ["registration-begin", "registration-status", "registration-submit",
       "registration-finish", "registration-complete"].forEach((id) => { el(id).disabled = true; });
    }
    try {
      await task();
    } catch (error) {
      message(String(error.message || error), true);
    } finally {
      ownerBusy = false;
      buttons.forEach((id) => { el(id).disabled = false; });
      renderOwnerControls();
      if (!visitorOnly) {
        el("registration-begin").disabled = false;
        el("registration-status").disabled = false;
        renderRegistration(registrationSnapshot);
      }
      el("copy-invite").disabled = visitorOnly || !el("invite-link").value ||
        !ownerSnapshot || ownerSnapshotToken !== el("owner-token").value.trim() ||
        ownerSnapshot.publication_status !== "published";
      renderVisitorActions();
    }
  }

  function ownerToken() {
    const token = el("owner-token").value.trim();
    if (!token) throw new Error("Введите ключ владельца.");
    return token;
  }

  // Owner enrollment shares the existing CSRF and canonical owner controller.
  // No localStorage, second account registry, or public media permissions.
  if (visitorOnly) el("owner-registration").hidden = true;
  let registrationSnapshot = null;
  let registrationSnapshotToken = "";
  let registrationEpoch = 0;

  function enrollmentContext() {
    return { token: enrollmentToken(), epoch: registrationEpoch };
  }
  function enrollmentIsCurrent(context) {
    return context.epoch === registrationEpoch &&
      context.token === el("registration-token").value.trim();
  }
  function clearRegistration() {
    registrationEpoch += 1;
    el("registration-answer").value = "";
    renderRegistration(null);
  }

  // Mutating interview steps carry a single-use answer/claim/version and the
  // final response contains a one-time owner credential. Keep the identity
  // and draft stable until that request finishes; read-only status may be
  // superseded by manual entry of another enrollment bearer.
  function registrationMutation(task, protectOwner = false) {
    return busy(async () => {
      const ids = ["registration-token", "registration-persona-id",
        "registration-detailed-behavior", "registration-answer"];
      if (protectOwner) ids.push("owner-token");
      const previous = ids.map(id => [id, el(id).disabled]);
      previous.forEach(([id]) => { el(id).disabled = true; });
      try { await task(); }
      finally { previous.forEach(([id, disabled]) => { el(id).disabled = disabled; }); }
    });
  }

  // The canonical enrollment owner may consume a mutation before its reply
  // reaches this browser. Never offer the previous question for retransmission
  // until the user has obtained the authoritative status again.
  async function mutateEnrollment(path, fields = {}) {
    const context = enrollmentContext();
    if (!registrationSnapshot || registrationSnapshotToken !== context.token) {
      throw new Error("Сначала загрузите состояние регистрации.");
    }
    try {
      const snapshot = await api("/api/rt1/owner/register/" + path, {
        enrollment_token: context.token, ...fields
      });
      if (!enrollmentIsCurrent(context)) return false;
      el("registration-answer").value = "";
      renderRegistration(snapshot, context.token);
      return true;
    } catch (error) {
      if (!enrollmentIsCurrent(context)) return false;
      clearRegistration();
      throw new Error("Действие не подтверждено. Продолжите регистрацию после проверки состояния. " + String(error.message || error));
    }
  }

  function enrollmentToken() {
    const token = el("registration-token").value.trim();
    if (!/^[a-fA-F0-9]{64}$/.test(token)) {
      throw new Error("Введите действующий секрет регистрации (64 символа).");
    }
    return token;
  }

  function renderRegistration(snapshot, token = registrationSnapshotToken) {
    const currentToken = el("registration-token").value.trim();
    if (!snapshot || !token || currentToken !== token) {
      snapshot = null;
      token = "";
    }
    registrationSnapshot = snapshot;
    registrationSnapshotToken = token;
    const hasToken = Boolean(snapshot && /^[a-fA-F0-9]{64}$/.test(currentToken));
    const current = snapshot && snapshot.current_question;
    const claims = Array.isArray(snapshot?.claims) ? snapshot.claims : [];
    const reviewed = snapshot?.capture_state === "reviewed";
    el("registration-question-label").hidden = !current;
    el("registration-question").textContent = current ? current.prompt : "";
    el("registration-submit").disabled = !current || !hasToken || ownerBusy;
    el("registration-finish").disabled = !hasToken || Boolean(current) || reviewed || ownerBusy;
    const canComplete = !current && claims.length > 0 &&
      claims.every((claim) => claim.owner_reviewed === true) &&
      snapshot.answered_count === snapshot.question_count;
    el("registration-complete").disabled = !canComplete || !hasToken || ownerBusy;
    el("registration-state").textContent = !snapshot
      ? "Начните интервью или введите сохранённый секрет регистрации."
      : "Persona " + snapshot.persona_id + " · ответы " +
        snapshot.answered_count + "/" + snapshot.question_count +
        (reviewed ? " · все утверждения подтверждены" : " · необходимо завершить проверку");
    const container = el("registration-claims");
    container.replaceChildren();
    if (!snapshot || current) return;
    for (const claim of claims) {
      const item = document.createElement("div");
      const statement = document.createElement("p");
      statement.textContent = claim.statement + " (" + claim.kind + ")";
      item.appendChild(statement);
      const button = document.createElement("button");
      button.type = "button";
      button.textContent = claim.owner_reviewed ? "Подтверждено" : "Подтвердить";
      button.disabled = claim.owner_reviewed || ownerBusy;
      button.addEventListener("click", () => registrationMutation(async () => {
        if (registrationSnapshot !== snapshot || registrationSnapshotToken !== token) return;
        await mutateEnrollment("approve", { claim_id: claim.claim_id });
      }));
      item.appendChild(button);
      container.appendChild(item);
    }
  }

  el("registration-token").addEventListener("input", clearRegistration);
  el("registration-begin").addEventListener("click", () => registrationMutation(async () => {
    const id = el("registration-persona-id").value.trim();
    if (!id) throw new Error("Укажите название вашей Persona.");
    const epoch = registrationEpoch;
    const result = await api("/api/rt1/owner/register/begin", { persona_id: id, detailed_behavior: el("registration-detailed-behavior").checked });
    if (epoch !== registrationEpoch) return;
    el("registration-token").value = result.enrollment_token;
    clearRegistration();
    renderRegistration(result.capture, result.enrollment_token);
    message("Интервью создано. Сохраните секрет регистрации.");
  }));

  el("registration-status").addEventListener("click", () => busy(async () => {
    const context = enrollmentContext();
    const previous = registrationSnapshotToken === context.token ? registrationSnapshot : null;
    // While readback is pending, the current question is not authoritative.
    renderRegistration(null);
    try {
      const capture = await api("/api/rt1/owner/register/status", {
        enrollment_token: context.token
      });
      if (!enrollmentIsCurrent(context)) return;
      // A routine refresh of the same unanswered question may preserve the
      // draft. A different question, enrollment or unknown prior mutation
      // must never inherit the draft of a previous step.
      if (!previous?.current_question ||
          previous.persona_id !== capture.persona_id ||
          previous.answered_count !== capture.answered_count ||
          previous.current_question.claim_id !== capture.current_question?.claim_id) {
        el("registration-answer").value = "";
      }
      renderRegistration(capture, context.token);
    } catch (error) {
      if (!enrollmentIsCurrent(context)) return;
      clearRegistration();
      throw error;
    }
  }));

  el("registration-submit").addEventListener("click", () => registrationMutation(async () => {
    const answer = el("registration-answer").value.trim();
    if (!answer) throw new Error("Ответ не может быть пустым.");
    const claim = registrationSnapshot?.current_question?.claim_id;
    const count = registrationSnapshot?.answered_count;
    if (typeof claim !== "string" || !claim || !Number.isSafeInteger(count) || count < 0) {
      throw new Error("Сначала загрузите текущий вопрос регистрации.");
    }
    await mutateEnrollment("answer", { answer, answer_contract_version: 1,
      expected_question_claim_id: claim, expected_answered_count: count });
  }));

  el("registration-finish").addEventListener("click", () => registrationMutation(async () => {
    if (await mutateEnrollment("finish")) message("Проверьте и подтвердите каждое утверждение Persona.");
  }));

  el("registration-complete").addEventListener("click", () => registrationMutation(async () => {
    const context = enrollmentContext();
    if (!registrationSnapshot || registrationSnapshotToken !== context.token) {
      throw new Error("Сначала загрузите состояние регистрации.");
    }
    let account;
    try {
      account = await api("/api/rt1/owner/register/complete", {
        enrollment_token: context.token
      });
      // Match the exact canonical owner credential contract. A successful
      // HTTP status without a credential is not a usable completed account.
      if (typeof account?.owner_id !== "string" || !/^[a-f0-9]{32}$/.test(account.owner_id) ||
          typeof account.owner_token !== "string" || !/^[a-f0-9]{64}$/.test(account.owner_token) ||
          account.publication_status !== "private") {
        throw new Error("Сервер не подтвердил выдачу ключа владельца.");
      }
    } catch (error) {
      if (!enrollmentIsCurrent(context)) return;
      clearRegistration();
      throw new Error("Создание кабинета не подтверждено. Проверьте состояние регистрации, не создавайте новый кабинет вслепую. " + String(error.message || error));
    }
    if (!enrollmentIsCurrent(context)) return;
    // Clear the one-time enrollment bearer and stale prior owner projection.
    // No secret is persisted in browser storage.
    el("registration-token").value = "";
    clearRegistration();
    clearOwnerInvite();
    el("owner-token").value = account.owner_token;
    await refreshOwnerStatus();
    message("Кабинет и отдельная Persona созданы. Сохраните ключ владельца.");
  }, true));

  el("provision").addEventListener("click", () => busy(async () => {
    const owner = await api("/api/rt1/owner/provision", {});
    el("owner-token").value = owner.owner_token;
    await refreshOwnerStatus();
    message("Кабинет создан. Сохраните ключ владельца вне браузера.");
  }));

  async function mutateOwnerControls(path, fields) {
    const token = ownerToken();
    if (!ownerSnapshot || ownerSnapshotToken !== token) {
      throw new Error("Сначала подтвердите ключ владельца.");
    }
    const epoch = ownerStatusEpoch;
    await api(path, {
      owner_token: token,
      expected_persona_version: ownerSnapshot.persona_version,
      ...fields
    });
    if (epoch !== ownerStatusEpoch || el("owner-token").value.trim() !== token) return;
    if (path.endsWith("/revoke")) clearOwnerInvite();
    await refreshOwnerStatus();
  }

  el("reference-retain").addEventListener("click", () => busy(async () => {
    const token = ownerToken();
    const snapshot = ownerSnapshot;
    const epoch = ownerStatusEpoch;
    const file = el("reference-file").files[0];
    const kind = el("reference-kind").value;
    if (!snapshot || ownerSnapshotToken !== token || snapshot.reference_storage_available !== true) {
      throw new Error("Защищённое хранение недоступно.");
    }
    if (!file || file.size === 0 || file.size > 2 * 1024 * 1024 || !el("reference-consent").checked) {
      throw new Error("Выберите допустимый файл и подтвердите согласие на хранение.");
    }
    const mime = file.type === "audio/x-wav" ? "audio/wav" : file.type;
    const allowed = kind === "voice" ? ["audio/wav", "audio/webm"] : ["image/png", "image/jpeg"];
    if (!allowed.includes(mime)) throw new Error("Тип файла не соответствует выбранному материалу.");
    // csrf was issued by the same authenticated status flow. No bearer in URL.
    const response = await fetch("/api/rt1/owner/reference-retain", {
      method: "POST",
      cache: "no-store",
      credentials: "same-origin",
      headers: {
        "Content-Type": "application/octet-stream", "X-VPR-CSRF": csrf,
        "X-VPR-Owner-Token": token,
        "X-VPR-Persona-Version": String(snapshot.persona_version),
        "X-VPR-Reference-Kind": kind,
        "X-VPR-Reference-Media-Type": mime,
        "X-VPR-Reference-Consent": "retain-confirmed"
      },
      body: file
    });
    if (epoch !== ownerStatusEpoch || ownerSnapshotToken !== token) return;
    if (!response.ok) throw new Error("Не удалось сохранить референс (RT1_REFERENCE_DENIED).");
    el("reference-file").value = "";
    el("reference-consent").checked = false;
    await refreshOwnerStatus();
    if (ownerSnapshotToken === token) message("Референс сохранён. Индивидуальная модель ещё не подготовлена.");
  }));

  el("reference-erase").addEventListener("click", () => busy(async () => {
    if (!window.confirm("Удалить выбранный сохранённый материал?")) return;
    await mutateOwnerControls("/api/rt1/owner/reference-erase", { kind: el("reference-kind").value });
  }));

  el("reference-file").addEventListener("change", () => {
    el("reference-consent").checked = false;
    renderOwnerControls();
  });
  el("reference-consent").addEventListener("change", renderOwnerControls);
  el("reference-kind").addEventListener("change", () => {
    el("reference-file").value = "";
    el("reference-consent").checked = false;
    renderOwnerControls();
  });
  el("preparation-queue").addEventListener("click", () => busy(async () => {
    await mutateOwnerControls("/api/rt1/owner/reference-queue", { kind: el("reference-kind").value });
  }));
  el("preparation-start").addEventListener("click", () => busy(async () => {
    const token = ownerToken();
    const snapshot = ownerSnapshot;
    const epoch = ownerStatusEpoch;
    const kind = el("reference-kind").value;
    if (!snapshot || ownerSnapshotToken !== token || !["voice","appearance"].includes(kind)) {
      throw new Error("Сначала выберите материал и подтвердите ключ владельца.");
    }
    const current = (snapshot.preparation || []).find((item) =>
      item.state === "queued" && item.reference?.kind === kind &&
      item.reference.persona_version === snapshot.persona_version &&
      (snapshot.references || []).some((ref) => ref.kind === kind && ref.sha256 === item.reference.sha256));
    if (!current) throw new Error("Нет задания для выбранного материала.");
    const identity = {
      owner_token: token,
      expected_persona_version: snapshot.persona_version,
      job_id: current.job_id,
      reference_sha256: current.reference.sha256
    };
    const quote = await api("/api/rt1/owner/reference-quote", identity);
    const stillCurrent = () => epoch === ownerStatusEpoch &&
      ownerSnapshotToken === token && el("owner-token").value.trim() === token &&
      el("reference-kind").value === kind;
    if (!stillCurrent()) return;
    if (typeof quote.provider !== "string" || !quote.provider ||
        typeof quote.model !== "string" || !quote.model ||
        !Array.isArray(quote.configuration_sha256) || quote.configuration_sha256.length !== 32 ||
        !quote.configuration_sha256.every((byte) => Number.isInteger(byte) && byte >= 0 && byte <= 255) ||
        quote.job_id !== identity.job_id || quote.reference_sha256 !== identity.reference_sha256 ||
        !Number.isSafeInteger(quote.maximum_charge) || quote.maximum_charge <= 0 ||
        !["USD", "EUR", "RUB", "CNY"].includes(quote.currency) ||
        typeof quote.contract_evidence_ref !== "string" || !quote.contract_evidence_ref) {
      throw new Error("Сервер не подтвердил условия подготовки.");
    }
    const action = kind === "voice" ? "передать сохранённую запись голоса поставщику " : "обработать вашу фотографию для локального предпросмотра в ";
    if (!window.confirm("Разрешаете " + action + quote.provider +
        " (" + quote.model + ")? Максимальный резерв: " +
        formatBudget(quote.maximum_charge, quote.currency) +
        ". Создание ресурса не означает готовность или публикацию Persona.")) return;
    if (!stillCurrent()) return;
    try {
      await api("/api/rt1/owner/reference-start", {
        ...identity,
        accepted_provider: quote.provider,
        accepted_model: quote.model,
        accepted_configuration_sha256: quote.configuration_sha256,
        accepted_maximum_charge: quote.maximum_charge,
        accepted_currency: quote.currency,
        accepted_contract_evidence_ref: quote.contract_evidence_ref,
        biometric_egress_confirmed: true
      });
    } finally {
      if (stillCurrent()) await refreshOwnerStatus();
    }
  }));
  el("preparation-cancel").addEventListener("click", () => busy(async () => {
    const kind = el("reference-kind").value;
    const attempts = ownerSnapshot?.preparation || [];
    const current = attempts.find((item) => item.reference?.kind === kind && item.reference.persona_version === ownerSnapshot.persona_version && ["queued", "preparing", "validating"].includes(item.state));
    if (!current) throw new Error("Нет активного задания.");
    await mutateOwnerControls("/api/rt1/owner/reference-cancel", { kind, job_id: current.job_id });
  }));

  el("owner-claims-load").addEventListener("click", () => busy(async () => {
    const token = ownerToken();
    const epoch = ownerStatusEpoch;
    const snapshot = await api("/api/rt1/owner/claims", { owner_token: token });
    if (epoch !== ownerStatusEpoch || ownerSnapshotToken !== token ||
        snapshot.persona_version !== ownerSnapshot?.persona_version) return;
    const list = el("owner-claims");
    list.replaceChildren();
    const addition = document.createElement("textarea");
    addition.setAttribute("aria-label", "Новое утверждение владельца");
    addition.maxLength = 4096;
    const kind = document.createElement("select");
    kind.setAttribute("aria-label", "Тип нового утверждения");
    for (const [value, label] of [["factual", "Факт"], ["opinion", "Мнение"],
      ["preference", "Предпочтение"], ["prediction", "Прогноз"],
      ["value_judgment", "Оценка"]]) {
      const option = document.createElement("option");
      option.value = value;
      option.textContent = label;
      kind.append(option);
    }
    const add = document.createElement("button");
    add.type = "button";
    add.textContent = "Добавить подтверждённое утверждение";
    add.addEventListener("click", () => busy(async () => {
      if (epoch !== ownerStatusEpoch || ownerSnapshotToken !== token) return;
      if (!addition.value.trim()) throw new Error("Введите утверждение.");
      if (!window.confirm("Подтверждаете собственное утверждение? Новая версия отзовёт старую публикацию.")) return;
      await mutateOwnerControls("/api/rt1/owner/claims/add", {
        statement: addition.value, kind: kind.value, owner_confirmed: true
      });
      list.replaceChildren();
    }));
    list.append(addition, kind, add);
    for (const claim of snapshot.claims) {
      const row = document.createElement("div");
      const label = document.createElement("p");
      const hidden = claim.kind.startsWith("hidden:");
      const claimKind = hidden ? claim.kind.slice(7) : claim.kind;
      label.textContent = claimKind + " · редакция " + claim.revision +
        (hidden ? " · скрыто" : "");
      const input = document.createElement("textarea");
      input.value = claim.statement;
      input.setAttribute("aria-label", "Утверждение " + claim.claim_id);
      const save = document.createElement("button");
      save.type = "button";
      save.textContent = "Подтвердить исправление";
      save.addEventListener("click", () => busy(async () => {
        if (epoch !== ownerStatusEpoch || ownerSnapshotToken !== token) return;
        if (!window.confirm("Сохранить новую версию Persona и отозвать старую публикацию?")) return;
        await mutateOwnerControls("/api/rt1/owner/claims/correct", {
          claim_id: claim.claim_id, statement: input.value, kind: claimKind
        });
        list.replaceChildren();
      }));
      row.append(label, input, save);
      for (const [action, title, prompt] of [
        ["hide", "Скрыть", "Исключить утверждение из ответов Persona?"],
        ["delete", "Удалить", "Удалить утверждение и все его редакции?"]
      ]) {
        if (hidden && action === "hide") continue;
        const button = document.createElement("button");
        button.type = "button";
        button.textContent = title;
        button.addEventListener("click", () => busy(async () => {
          if (epoch !== ownerStatusEpoch || ownerSnapshotToken !== token) return;
          if (!window.confirm(prompt + " Старая публикация будет отозвана.")) return;
          await mutateOwnerControls("/api/rt1/owner/claims/" + action, {
            claim_id: claim.claim_id, owner_confirmed: true
          });
          list.replaceChildren();
        }));
        row.append(button);
      }
      list.append(row);
    }
  }));

  el("budget-save").addEventListener("click", () => busy(async () => {
    const raw = el("budget-limit").value.trim().replace(",", ".");
    const currency = el("budget-currency").value;
    if (!["USD", "RUB", "EUR", "CNY"].includes(currency)) {
      throw new Error("Выберите валюту бюджета.");
    }
    if (!/^\d+(?:\.\d{1,6})?$/.test(raw)) {
      throw new Error("Введите неотрицательную сумму с точностью до шести знаков.");
    }
    const [whole, fraction = ""] = raw.split(".");
    const exact = BigInt(whole) * 1000000n + BigInt(fraction.padEnd(6, "0"));
    if (exact > BigInt(Number.MAX_SAFE_INTEGER)) {
      throw new Error("Лимит превышает точный диапазон браузера.");
    }
    await mutateOwnerControls("/api/rt1/owner/budget", {
      limit_microunits: Number(exact), currency
    });
  }));

  el("rights-revoke").addEventListener("click", () => busy(async () => {
    const representation = el("rights-id").value.trim();
    if (!representation || representation.length > 256) {
      throw new Error("Введите идентификатор представления.");
    }
    if (!window.confirm("Отозвать права и остановить связанные сессии?")) return;
    await mutateOwnerControls("/api/rt1/owner/rights/revoke", { representation_id: representation });
  }));

  el("publish").addEventListener("click", () => busy(async () => {
    const token = ownerToken();
    if (!ownerSnapshot || ownerSnapshotToken !== token) {
      throw new Error("Сначала подтвердите ключ владельца и загрузите состояние.");
    }
    const expected = ownerSnapshot.persona_version;
    const epoch = ownerStatusEpoch;
    if (!Number.isSafeInteger(expected) || expected < 1) {
      throw new Error("Неверная версия Persona.");
    }
    const result = await api("/api/rt1/owner/publish", {
      owner_token: token,
      expected_persona_version: expected
    });
    // Owner credentials can change while the server processes publication.
    // A late result belongs to the original owner, not the currently
    // displayed workspace. Never expose its visitor bearer after a switch
    // (including switching away and then back to the same owner token).
    if (epoch !== ownerStatusEpoch || el("owner-token").value.trim() !== token) return;
    const visitorLink = visitorInviteLink(result.visitor_token);
    el("invite-token").value = result.visitor_token;
    el("invite-link").value = visitorLink;
    el("copy-invite").disabled = false;
    await refreshOwnerStatus();
    if (el("owner-token").value.trim() === token && ownerSnapshotToken === token) {
      message("Persona опубликована. Отправьте посетителю код приглашения.");
    }
  }));

  el("copy-invite").addEventListener("click", async () => {
    const link = el("invite-link").value;
    if (!link || visitorOnly || !ownerSnapshot ||
        ownerSnapshotToken !== el("owner-token").value.trim() ||
        ownerSnapshot.publication_status !== "published") return;
    try {
      await navigator.clipboard.writeText(link);
      message(ownerSnapshot?.public_visitor_origin
        ? "Публичная ссылка скопирована. Доступ посетителя зависит от активной публикации."
        : "Локальная ссылка скопирована. На другом устройстве localhost недоступен.");
    } catch (_) {
      el("invite-link").focus();
      el("invite-link").select();
      message("Скопируйте выделенную локальную ссылку вручную.");
    }
  });

  function turnReplyIsUnconfirmed(error) {
    return error?.name === "AbortError" || error instanceof TypeError ||
      error instanceof SyntaxError || [502, 504].includes(error?.httpStatus);
  }

  function fenceUnconfirmedTurn() {
    // Network/readback loss does not prove that the worker rejected a turn.
    // Keep the session available for its existing STOP, not a second turn.
    turnDeliveryUncertain = true;
    message("Ответ не подтверждён: удалённая речь могла начаться. Нажмите «Завершить разговор», прежде чем начать новый.", true);
  }

  function invalidatePendingText() {
    textRequestEpoch += 1;
    if (textController) textController.abort();
  }

  async function ownerRevoke(path) {
    const token = ownerToken();
    const epoch = ownerStatusEpoch;
    const target = path.endsWith("/unpublish") ? "unpublished" : "paused";
    if (!ownerSnapshot || ownerSnapshotToken !== token) {
      throw new Error("Сначала подтвердите ключ владельца и загрузите состояние.");
    }
    const current = () => epoch === ownerStatusEpoch &&
      ownerSnapshotToken === token && el("owner-token").value.trim() === token;
    let receipt;
    try {
      receipt = await api(path, { owner_token: token });
    } catch (error) {
      if (!current()) return;
      throw error;
    }
    if (!current()) return;
    if (receipt?.ok !== true || receipt.publication_revoked !== true ||
        receipt.remote_stop_confirmed !== false) {
      throw new Error("Сервер не подтвердил отзыв публикации. Проверьте текущее состояние.");
    }
    clearOwnerInvite();
    const readback = await refreshOwnerStatus();
    if (!readback || readback.token !== token || readback.epoch !== ownerStatusEpoch ||
        el("owner-token").value.trim() !== token) return;
    if (readback.snapshot.publication_status !== target) {
      throw new Error("Текущее состояние публикации не подтверждает отзыв. Проверьте состояние.");
    }
    // Owner publication withdrawal is not an authenticated visitor STOP.
    // The local visitor, if any, can belong to a different publication.
    message("Публикация отозвана. Удалённая остановка должна подтверждаться отдельно.");
  }

  el("pause").addEventListener("click", () => busy(async () => {
    await ownerRevoke("/api/rt1/owner/pause");
  }));
  el("unpublish").addEventListener("click", () => busy(async () => {
    await ownerRevoke("/api/rt1/owner/unpublish");
  }));

  async function loadLiveKitSdk() {
    if (window.LivekitClient) return window.LivekitClient;
    await new Promise((resolve, reject) => {
      const script = document.createElement("script");
      script.src = "/vendor/livekit-client.umd.js";
      script.async = true;
      script.onload = resolve;
      script.onerror = () => reject(new Error("Не удалось загрузить LiveKit SDK."));
      document.head.append(script);
    });
    if (!window.LivekitClient) throw new Error("LiveKit SDK недоступен.");
    return window.LivekitClient;
  }

  async function connectLiveKit(transport) {
    if (!transport.server_url || !transport.token) {
      throw new Error("Провайдер не предоставил LiveKit-сессию.");
    }
    const sdk = await loadLiveKitSdk();
    const room = new sdk.Room();
    liveKitRoom = room;
    room.on(sdk.RoomEvent.TrackSubscribed, (track) => {
      if (room !== liveKitRoom) return;
      if (track.kind === "video") {
        liveKitVideoTrack = track;
        track.attach(el("video"));
      } else if (track.kind === "audio") {
        liveKitAudioTrack = track;
        track.attach(el("audio"));
        void el("audio").play().catch(() => {
          message("Нажмите «Включить звук», если браузер блокирует воспроизведение.", true);
        });
      }
      if (liveKitAudioTrack && liveKitVideoTrack) {
        message("Видео и звук Persona подключены.");
      }
    });
    room.on(sdk.RoomEvent.TrackUnsubscribed, (track) => {
      if (room !== liveKitRoom) return;
      if (track === liveKitAudioTrack) {
        track.detach(el("audio"));
        liveKitAudioTrack = null;
        el("audio").srcObject = null;
      }
      if (track === liveKitVideoTrack) {
        track.detach(el("video"));
        liveKitVideoTrack = null;
        el("video").srcObject = null;
      }
    });
    room.on(sdk.RoomEvent.Disconnected, () => {
      if (room === liveKitRoom && sessionId && !stopping) {
        void leave().catch((error) => message(String(error.message || error), true));
      }
    });
    // Disconnecting while connect() is pending does not prove the SDK
    // cancelled its underlying transport. A late successful connection
    // must be torn down again after pagehide/revoke/timeout cleanup.
    const connection = room.connect(transport.server_url, transport.token);
    void connection.then(() => {
      if (room !== liveKitRoom) {
        return Promise.resolve(room.disconnect()).catch(() => {});
      }
    }).catch(() => {});
    let timeoutId;
    try {
      await Promise.race([
        connection,
        new Promise((_, reject) => {
          timeoutId = setTimeout(() => reject(new Error("LiveKit не подключился за 15 секунд.")), 15000);
        })
      ]);
    } finally {
      clearTimeout(timeoutId);
    }
    if (room !== liveKitRoom) {
      throw new Error("LiveKit-сессия уже отозвана.");
    }
    if (room.canPlaybackAudio === false) {
      message("LiveKit подключён. Разрешите воспроизведение звука.", true);
    } else {
      message("LiveKit подключён. Ожидаем голос и видео Persona.");
    }
  }

  function disconnectMicrophone() {
    if (!microphone) return null;
    const capture = microphone;
    microphone = null;
    clearTimeout(capture.timeout);
    if (capture.processor) {
      capture.processor.port.onmessage = null;
      capture.processor.disconnect();
    }
    capture.source.disconnect();
    capture.stream.getTracks().forEach((track) => track.stop());
    void capture.context.close().catch(() => {});
    el("speak").textContent = "Говорить";
    return capture;
  }

  async function beginMicrophone() {
    if (!sessionId || stopping || microphone || microphonePending || !voiceEnabled || voiceInFlight() || textInFlight || turnDeliveryUncertain) return;
    if (!navigator.mediaDevices?.getUserMedia) {
      throw new Error("Микрофон доступен только в защищённом браузере.");
    }
    const id = sessionId;
    const request = ++microphoneRequest;
    microphonePending = true;
    el("speak").disabled = true;
    let stream = null;
    let context = null;
    let capture = null;
    try {
      stream = await navigator.mediaDevices.getUserMedia({
        audio: { echoCancellation: true, noiseSuppression: true },
        video: false
      });
      // The permission prompt can outlive an unsuccessful remote STOP.
      // Session identity alone is not sufficient: a failed close retains it.
      if (request !== microphoneRequest || sessionId !== id || stopping || !voiceEnabled || voiceInFlight()) return;
      // Reuse the canonical RT0 AudioWorklet rather than UI-thread audio capture.
      context = new (window.AudioContext || window.webkitAudioContext)({
        sampleRate: 16000,
        latencyHint: "interactive"
      });
      if (context.sampleRate !== 16000) {
        throw new Error("Браузер не поддерживает запись с частотой 16 кГц.");
      }
      const source = context.createMediaStreamSource(stream);
      const pcm = [];
      const maxBytes = 16000 * 2 * 30;
      capture = { id, stream, context, source, processor: null, pcm, timeout: null };
      microphone = capture;
      await context.audioWorklet.addModule("/mic-worklet.js");
      // Recheck after another async boundary, including failed STOP and pagehide.
      if (microphone !== capture || request !== microphoneRequest ||
          sessionId !== id || stopping || !voiceEnabled || voiceInFlight()) {
        if (microphone === capture) disconnectMicrophone();
        return;
      }
      const processor = new AudioWorkletNode(context, "vpr-mic-capture");
      capture.processor = processor;
      processor.port.onmessage = (event) => {
        if (microphone !== capture || request !== microphoneRequest ||
            sessionId !== id || stopping || !voiceEnabled || voiceInFlight()) return;
        const input = new Float32Array(event.data);
        for (let index = 0; index < input.length && pcm.length < maxBytes; index += 1) {
          const value = Math.max(-1, Math.min(1, input[index]));
          const sample = value < 0 ? Math.round(value * 32768) : Math.round(value * 32767);
          pcm.push(sample & 255, (sample >> 8) & 255);
        }
        if (pcm.length >= maxBytes) void endMicrophone();
      };
      source.connect(processor);
      processor.connect(context.destination);
      capture.timeout = setTimeout(() => void endMicrophone(), 30_000);
      el("speak").textContent = "Отправить речь";
      message("Микрофон включён. Говорите, затем нажмите «Отправить речь».");
    } catch (error) {
      if (capture && microphone === capture) disconnectMicrophone();
      throw error;
    } finally {
      // Ownership transfers to disconnectMicrophone only after capture exists.
      // A rejected AudioContext/source construction must not leak the stream.
      if (!capture) {
        if (context) void context.close().catch(() => {});
        if (stream) stream.getTracks().forEach((track) => track.stop());
      }
      // A stale permission request must not unlock a newer session's controls.
      if (request === microphoneRequest) {
        microphonePending = false;
        el("speak").disabled = !sessionId || stopping || !voiceEnabled || voiceInFlight() || microphonePending || turnDeliveryUncertain;
      }
    }
  }

  async function endMicrophone() {
    const capture = disconnectMicrophone();
    if (!capture || capture.id !== sessionId || stopping) return;
    if (capture.pcm.length < 2) {
      message("Микрофон не получил аудиоданных.", true);
      return;
    }
    if (voiceInFlight()) return;
    const controller = new AbortController();
    voiceController = controller;
    const epoch = voiceRequestEpoch;
    el("speak").disabled = true;
    el("send-text").disabled = true;
    message("Persona обрабатывает голосовой запрос…");
    const currentTurn = () => voiceController === controller && sessionId === capture.id &&
      !stopping && !pageHidden && voiceEnabled && epoch === voiceRequestEpoch;
    try {
      const result = await api("/api/rt1/visitor/voice", {
        session_id: capture.id,
        pcm: capture.pcm
      }, controller.signal);
      if (!currentTurn()) return;
      if (typeof result?.transcript !== "string" || typeof result?.reply !== "string") {
        throw new SyntaxError("RT1_VISITOR_VOICE_RECEIPT_INVALID");
      }
      el("speech-result").textContent =
        "Вы: " + result.transcript + " · Persona: " + result.reply;
      message("Ответ Persona отправлен действующему аватару.");
    } catch (error) {
      // Closing the session wins over any late voice-provider failure.
      // Do not replace a STOP warning or successful close with a stale error.
      if (currentTurn()) {
        if (turnReplyIsUnconfirmed(error)) fenceUnconfirmedTurn();
        else message("Голос недоступен для выбранного провайдера или сессии: " +
          String(error.message || error), true);
      }
    } finally {
      if (voiceController === controller) {
        voiceController = null;
        el("speak").disabled = !sessionId || stopping || pageHidden || !voiceEnabled || textInFlight || turnDeliveryUncertain;
        el("send-text").disabled = !sessionId || stopping || pageHidden || textInFlight || microphonePending || Boolean(microphone) || turnDeliveryUncertain;
      }
    }
  }

  el("interrupt").addEventListener("click", () => busy(async () => {
    if (!sessionId || stopping || (!voiceEnabled && !textInFlight)) return;
    invalidatePendingText();
    if (!voiceEnabled) {
      message("Показ ответа отменён. Уже начатая обработка на сервере может завершиться.");
      return;
    }
    const id = sessionId;
    voiceRequestEpoch += 1;
    disconnectMicrophone();
    let stopped;
    // Match the existing close receipt deadline. Aborting only this HTTP
    // wait is not evidence that the remote sender has stopped.
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), STOP_REPLY_TIMEOUT_MS);
    try {
      stopped = await api("/api/rt1/visitor/interrupt", { session_id: id }, controller.signal);
      if (stopped?.ok !== true || typeof stopped.remote_video_stop_confirmed !== "boolean") {
        throw new Error("RT1_VISITOR_INTERRUPT_RECEIPT_INVALID");
      }
    } catch (error) {
      // A late result must not alter an already closed or superseded session.
      if (sessionId !== id || stopping || pageHidden) return;
      // An uncertain interrupt is a terminal local media fence, exactly as
      // an uncertain close. Neither typed nor microphone turns may resume
      // until the canonical close route confirms the same remote session.
      fenceVisitorTurnsForClose();
      const detail = controller.signal.aborted ? "" : " " + String(error.message || error);
      throw new Error("Остановка не подтверждена. Нажмите «Завершить разговор», чтобы проверить остановку аудио и видео." + detail);
    } finally {
      clearTimeout(timer);
    }
    if (sessionId === id && !stopping && !pageHidden) {
      if (stopped.remote_video_stop_confirmed === true) {
        // This STOP closes the whole worker session. Keep its identity for
        // close, but do not allow either typed or microphone turns.
        fenceVisitorTurnsForClose();
        message("Удалённая остановка аудио и видео подтверждена. Завершите сессию.");
      } else {
        message("Ответ прерван. Удалённая остановка видео этим не подтверждается.");
      }
    }
  }));

  el("speak").addEventListener("click", () => {
    if (microphone) void endMicrophone();
    else void beginMicrophone().catch((error) => message(String(error.message || error), true));
  });

  el("send-text").addEventListener("click", async () => {
    if (!sessionId || stopping || pageHidden || textInFlight || voiceInFlight() || microphonePending || microphone || turnDeliveryUncertain) return;
    const text = el("visitor-text").value.trim();
    if (!text || text.length > 8192) {
      message("Введите вопрос до 8192 символов.", true);
      return;
    }
    const id = sessionId;
    const epoch = ++textRequestEpoch;
    textInFlight = true;
    const controller = new AbortController();
    textController = controller;
    // This request now carries canonical LLM -> TTS/PCM delivery, not just a
    // buffered text completion. Stay below the server's 90s response fence.
    const timeout = setTimeout(() => controller.abort(), 85_000);
    el("send-text").disabled = true;
    el("speak").disabled = true;
    message("Persona формирует и озвучивает ответ…");
    el("interrupt").disabled = !sessionId || stopping || microphonePending;
    try {
      const result = await api("/api/rt1/visitor/text", { session_id: id, text }, controller.signal);
      if (sessionId !== id || stopping || pageHidden || epoch !== textRequestEpoch) return;
      if (typeof result?.reply !== "string") throw new SyntaxError("RT1_VISITOR_TEXT_RECEIPT_INVALID");
      el("speech-result").textContent = "Вы: " + text + " · Persona: " + result.reply;
      el("visitor-text").value = "";
      message("Текстовый ответ передан каноническому голосовому медиатракту Persona.");
    } catch (error) {
      if (sessionId === id && !stopping && !pageHidden && epoch === textRequestEpoch) {
        if (turnReplyIsUnconfirmed(error)) fenceUnconfirmedTurn();
        else message(String(error.message || error), true);
      }
    } finally {
      clearTimeout(timeout);
      if (textController === controller) {
        textController = null;
        textInFlight = false;
        el("send-text").disabled = !sessionId || stopping || pageHidden || voiceInFlight() || microphonePending || Boolean(microphone) || turnDeliveryUncertain;
        el("speak").disabled = !sessionId || stopping || pageHidden || !voiceEnabled || voiceInFlight() || microphonePending || turnDeliveryUncertain;
        el("interrupt").disabled = !sessionId || stopping || pageHidden || (!voiceEnabled && !textInFlight) || microphonePending;
      }
    }
  });

  function clearAudioUnlock() {
    audioUnlockRequest = null;
    el("unlock-audio").disabled = pageHidden;
  }

  function cleanupLocal() {
    clearAudioUnlock();
    // Invalidate pending browser permission prompts even if STOP is unconfirmed.
    microphoneRequest += 1;
    voiceRequestEpoch += 1;
    // End local ownership before aborting: a late response from this turn
    // must not keep a new session locked or clear its pending request.
    const pendingVoice = voiceController;
    voiceController = null;
    pendingVoice?.abort();
    microphonePending = false;
    disconnectMicrophone();
    if (checking) {
      clearInterval(checking);
      checking = null;
    }
    if (peer) {
      peer.ontrack = null;
      peer.onconnectionstatechange = null;
      peer.close();
      peer = null;
    }
    if (liveKitRoom) {
      const room = liveKitRoom;
      liveKitRoom = null;
      try { void Promise.resolve(room.disconnect()).catch(() => {}); } catch (_) { /* Server STOP is separate. */ }
    }
    liveKitAudioTrack = null;
    liveKitVideoTrack = null;
    el("video").srcObject = null;
    el("audio").srcObject = null;
  }

  // A requested close is terminal for local media and new turns, even
  // when the remote receipt is still missing. Keep only the retry identity.
  function fenceVisitorTurnsForClose() {
    invalidateMemorySession();
    invalidatePendingText();
    voiceEnabled = false;
    turnDeliveryUncertain = true;
    cleanupLocal();
    el("send-text").disabled = true;
    el("speak").disabled = true;
    el("interrupt").disabled = true;
  }

  async function leave() {
    if (!sessionId || stopping) return;
    stopping = true;
    const id = sessionId;
    fenceVisitorTurnsForClose();
    renderVisitorActions();
    const controller = new AbortController();
    // A lost response is not a remote STOP receipt. Bound the browser's
    // wait, retain the exact retry identity and never reopen the old session.
    const timer = setTimeout(() => controller.abort(), STOP_REPLY_TIMEOUT_MS);
    try {
      const receipt = await api("/api/rt1/visitor/close", { session_id: id }, controller.signal);
      if (receipt?.remote_stop_confirmed !== true || receipt.active === true) {
        throw new Error("Удалённый STOP ещё не подтверждён.");
      }
      if (sessionId === id || sessionId === null) {
        sessionId = null;
        voiceEnabled = false;
        message("Звонок завершён, остановка аудио и видео подтверждена.");
      }
    } catch (error) {
      // A concurrent verified privacy STOP may already have retired exactly this session.
      if (sessionId !== id) return;
      if (controller.signal.aborted) {
        throw new Error("Подтверждение остановки не получено. Нажмите «Завершить разговор» ещё раз.");
      }
      throw error;
    } finally {
      clearTimeout(timer);
      stopping = false;
      renderVisitorActions();
    }
  }

  // Browser media permission can remain pending indefinitely. It must not
  // take the owner/STOP lock or restart playback on a replacement session.
  el("unlock-audio").addEventListener("click", async () => {
    if (ownerBusy || audioUnlockRequest || stopping || pageHidden) return;
    const request = audioUnlockRequest = { session: sessionId, room: liveKitRoom };
    const current = () => audioUnlockRequest === request && sessionId === request.session &&
      liveKitRoom === request.room && !stopping && !pageHidden;
    el("unlock-audio").disabled = true;
    try {
      if (typeof request.room?.startAudio === "function") await request.room.startAudio();
      if (!current()) return;
      await el("audio").play();
      if (current()) message("Воспроизведение звука разрешено.");
    } catch (error) {
      if (current()) message(String(error.message || error), true);
    } finally {
      if (audioUnlockRequest === request) clearAudioUnlock();
    }
  });

  // Browsers may block muted/unmuted video autoplay even after SDP/RTP is
  // connected. The ontrack message already tells the visitor to tap video;
  // make that action real. It never allocates a new session or overrides STOP.
  el("video").addEventListener("click", async () => {
    const video = el("video");
    if (!sessionId || stopping || pageHidden || !video.srcObject) return;
    const id = sessionId;
    try {
      await video.play();
      if (sessionId === id && !stopping && !pageHidden) {
        message("Воспроизведение видео восстановлено.");
      }
    } catch (_) {
      if (sessionId === id && !stopping && !pageHidden) {
        message("Браузер не разрешил воспроизведение видео. Проверьте разрешения и повторите нажатие.", true);
      }
    }
  });

  el("leave").addEventListener("click", () => { void leave().catch(error => message(String(error.message || error), true)); });

  function waitForIceGathering(connection, timeoutMs = 15000) {
    // A failed/closed peer cannot produce a usable browser SDP answer.
    // Do not stall the visitor journey until timeout after a network failure
    // or after STOP has already closed the local PeerConnection.
    return new Promise((resolve, reject) => {
      let finished = false;
      const timer = setTimeout(() => {
        finish(new Error("ICE-соединение не подготовлено. Проверьте сеть."));
      }, timeoutMs);
      function finish(error) {
        if (finished) return;
        finished = true;
        clearTimeout(timer);
        for (const event of ["icegatheringstatechange", "connectionstatechange", "signalingstatechange"]) {
          connection.removeEventListener(event, check);
        }
        if (error) reject(error);
        else resolve();
      }
      function check() {
        if (connection.signalingState === "closed" ||
            ["failed", "closed"].includes(connection.connectionState)) {
          finish(new Error("WebRTC-соединение закрыто или завершилось ошибкой."));
        } else if (connection.iceGatheringState === "complete") {
          finish();
        }
      }
      for (const event of ["icegatheringstatechange", "connectionstatechange", "signalingstatechange"]) {
        connection.addEventListener(event, check);
      }
      check();
    });
  }

  el("join").addEventListener("click", () => busy(async () => {
    if (sessionId || pageHidden) return;
    if (!csrf) {
      // A retry only refreshes capability. The visitor must deliberately
      // start again after seeing whether a personal memory key is available.
      await ensureBootstrap();
      if (!pageHidden) message("Настройки проверены. При необходимости введите личный ключ и начните разговор.");
      return;
    }
    if (!el("consent").checked) throw new Error("Необходимо согласие на сессию.");
    const visitor_token = el("visitor-token").value.trim();
    if (!visitor_token) throw new Error("Введите код приглашения.");
    invalidateMemorySession();
    clearAudioUnlock();
    message("Устанавливается защищённое медиасоединение…");
    const memory_token = memoryConfigured ? el("memory-token").value.trim() || undefined : undefined;
    const start = await api("/api/rt1/visitor/start", { visitor_token, consent: true, memory_token });
    const joinedId = start.session_id;
    sessionId = joinedId;
    // The tab may have left while CREATE was still in flight and no session
    // ID was available to the pagehide handler. Reconcile that late identity
    // without ever connecting media or reopening a revoked browser session.
    if (pageHidden) {
      voiceEnabled = false;
      stopping = true;
      requestKeepaliveClose(joinedId);
      return;
    }
    // A successful START creates a sender, not yet an accepted browser SDP.
    // Do not expose microphone capture until transport signaling completes.
    const advertisedVoice = start.voice_enabled === true;
    voiceEnabled = false;
    el("send-text").disabled = true;
    el("speak").disabled = true;
    el("interrupt").disabled = true;
    const assertCurrent = () => {
      if (sessionId !== joinedId || stopping) {
        throw new Error("Медиасессия была отозвана во время подключения.");
      }
    };
    try {
      assertCurrent();
      const transport = start.signal.transport;
      if (!transport) throw new Error("Провайдер не предоставил медиасессию.");
      if (transport.kind === "live_kit") {
        await connectLiveKit(transport);
        assertCurrent();
      } else if (transport.kind === "web_rtc" && transport.offer) {
      const offer = transport.offer;
      const connection = new RTCPeerConnection({
        iceServers: Array.isArray(transport.ice_servers)
          ? transport.ice_servers.map((server) => ({
              urls: server.urls,
              username: server.username || undefined,
              credential: server.credential || undefined
            }))
          : []
      });
      peer = connection;
      const gatheredIce = [];
      if (start.diagnostic_rtp === false) {
        connection.onicecandidate = (event) => {
          if (peer !== connection || sessionId !== joinedId || stopping) return;
          if (event.candidate) {
            gatheredIce.push({
              candidate: event.candidate.candidate,
              sdp_mid: event.candidate.sdpMid,
              sdp_mline_index: event.candidate.sdpMLineIndex
            });
          }
        };
      }
      const remoteAudio = new MediaStream();
      const remoteVideo = new MediaStream();
      connection.ontrack = (event) => {
        if (peer !== connection || sessionId !== joinedId || stopping) return;
        const track = event.track;
        if (track.kind === "audio") {
          remoteAudio.addTrack(track);
          el("audio").srcObject = remoteAudio;
          el("audio").play().catch(() => message("Разрешите воспроизведение звука в браузере.", true));
        }
        if (track.kind === "video") {
          remoteVideo.addTrack(track);
          el("video").srcObject = remoteVideo;
          el("video").play().catch(() => message("Нажмите на видео для воспроизведения.", true));
        }
      };
      connection.onconnectionstatechange = () => {
        if (peer !== connection || sessionId !== joinedId || stopping) return;
        if (connection.connectionState === "connected") message("Звук и видео подключены.");
        if (["failed", "disconnected", "closed"].includes(connection.connectionState)) {
          message("Соединение прервано; завершаем удалённую сессию.", true);
          void leave().catch((error) => message(String(error.message || error), true));
        }
      };
      await connection.setRemoteDescription({ type: "offer", sdp: offer.sdp });
      assertCurrent();
      const answer = await connection.createAnswer();
      assertCurrent();
      await connection.setLocalDescription(answer);
      assertCurrent();
      await waitForIceGathering(connection);
      assertCurrent();
      await api("/api/rt1/visitor/answer", {
        session_id: joinedId,
        sdp: connection.localDescription.sdp
      });
      assertCurrent();
      for (const ice of gatheredIce) {
        assertCurrent();
        await api("/api/rt1/visitor/ice", { session_id: joinedId, ...ice });
      }
      } else {
        throw new Error("Неподдерживаемый тип медиасессии.");
      }
      assertCurrent();
      checking = setInterval(async () => {
        if (sessionId !== joinedId || stopping) return;
        try {
          const result = await api("/api/rt1/visitor/status", { session_id: joinedId });
          if (sessionId !== joinedId || stopping) return;
          if (!result.active) {
            message("Владелец завершил доступ. Закрываем соединение.");
            await leave();
          }
        } catch (error) {
          if (sessionId !== joinedId || stopping) return;
          message("Не удаётся проверить полномочия сессии: отключаем медиапоток.", true);
          cleanupLocal();
          try { await leave(); } catch (_) { /* Leave remains retryable. */ }
        }
      }, 2000);
      assertCurrent();
      // A fresh verified session, not a timed-out request, resets the fence.
      turnDeliveryUncertain = false;
      voiceEnabled = advertisedVoice;
      el("speak").disabled = !voiceEnabled || voiceInFlight() || microphonePending || turnDeliveryUncertain;
      el("interrupt").disabled = !voiceEnabled;
      el("send-text").disabled = false;
      if (transport.kind === "web_rtc") message("Ожидаем аудио и видео от Persona…");
    } catch (error) {
      // Late ICE/SDP completion from an old join must never close a newer one.
      if (sessionId === joinedId) {
        cleanupLocal();
        try { await leave(); } catch (_) { /* Keep session id for STOP retry. */ }
      }
      throw error;
    }
  }));

  window.addEventListener("pagehide", () => {
    invalidateMemorySession();
    invalidatePendingText();
    // Invalidate *pending* START as well: its session ID may arrive only
    // after this callback, when no earlier STOP request could name it.
    pageHidden = true;
    clearAudioUnlock();
    if (sessionId) {
      voiceEnabled = false;
      stopping = true;
      requestKeepaliveClose(sessionId);
      cleanupLocal();
    }
  });
  window.addEventListener("pageshow", (event) => {
    // BFCache must never resurrect the old authorization or media sender.
    if (event.persisted && pageHidden) window.location.reload();
  });


  // Memory controls share RT1's canonical CSRF-protected API client and
  // the actual server-owned visitor session. Never use invitation code
  // as a personal identity, or store the memory secret in localStorage.
  let memoryTokenEpoch = 0, memorySessionEpoch = 0, memorySummaryDraft = null;
  let activeMemoryRead = null;
  const memoryReadIds = new Set(["memory-list", "memory-receipt", "memory-contradictions", "memory-summary-draft", "memory-summary-list"]);
  let observedMemoryToken = el("memory-token").value.trim();
  const memoryScopeChanged = Symbol("memory-scope-changed");
  function memoryToken() { return el("memory-token").value.trim(); }
  function memoryPrint(message) { el("memory-output").textContent = message; }
  function clearMemoryDraft() {
    memorySummaryDraft = null;
    el("memory-summary-content").value = "";
    el("memory-summary-key").value = "my-summary";
  }
  function clearMemoryProjection() {
    clearMemoryDraft();
    for (const id of ["memory-key", "memory-content", "memory-valid-from", "memory-valid-until"]) el(id).value = "";
    memoryPrint("");
  }
  function memoryTokenChanged() {
    const next = memoryToken();
    if (observedMemoryToken === next) return;
    observedMemoryToken = next;
    memoryTokenEpoch += 1;
    clearMemoryProjection();
    const read = activeMemoryRead;
    activeMemoryRead = null;
    read?.abort();
  }
  el("memory-token").addEventListener("input", memoryTokenChanged);
  el("memory-token").addEventListener("change", memoryTokenChanged);
  function replaceMemoryToken(value) {
    el("memory-token").value = value;
    memoryTokenChanged();
  }
  function invalidateMemorySession() {
    memorySessionEpoch += 1;
    clearMemoryProjection();
    const read = activeMemoryRead;
    activeMemoryRead = null;
    read?.abort();
  }
  function memoryContext(privacy = false) {
    if (!memoryConfigured) throw new Error("Память в этом интерфейсе недоступна.");
    if (!sessionId || stopping || pageHidden || (!privacy && turnDeliveryUncertain)) {
      throw new Error("Сначала подключитесь к аватару.");
    }
    memoryTokenChanged();
    return Object.freeze({ sessionId, token: memoryToken(), tokenEpoch: memoryTokenEpoch, sessionEpoch: memorySessionEpoch });
  }
  function memoryCredentialCurrent(ctx) {
    return !pageHidden && ctx.tokenEpoch === memoryTokenEpoch && ctx.token === memoryToken();
  }
  function memoryContextCurrent(ctx) {
    return memoryCredentialCurrent(ctx) && ctx.sessionEpoch === memorySessionEpoch &&
      sessionId === ctx.sessionId && !stopping && !turnDeliveryUncertain;
  }
  function privacyMemoryContextCurrent(ctx) {
    return memoryCredentialCurrent(ctx) && (sessionId === ctx.sessionId || sessionId === null);
  }
  async function memoryRequest(ctx, path, data = {}, includeToken = true) {
    if (!memoryContextCurrent(ctx)) throw memoryScopeChanged;
    const result = await api(path, { session_id:ctx.sessionId, ...(includeToken ? { memory_token:ctx.token } : {}), ...data }, ctx.signal);
    if (!memoryContextCurrent(ctx)) throw memoryScopeChanged;
    return result;
  }
  function memoryAction(id, fn, { privacy = false, lockKey = false, credentialMutation = false } = {}) {
    el(id).addEventListener("click", () => busy(async () => {
      let ctx, timer;
      const readOnly = memoryReadIds.has(id);
      const controller = new AbortController();
      const keyInput = el("memory-token");
      const wasDisabled = keyInput.disabled;
      try {
        ctx = Object.freeze({ ...memoryContext(privacy), signal:controller.signal });
        if (lockKey) keyInput.disabled = true;
        if (readOnly) activeMemoryRead = controller;
        timer = setTimeout(() => controller.abort(), readOnly ? 15_000 : STOP_REPLY_TIMEOUT_MS);
        await fn(ctx);
      } catch (error) {
        const terminal = privacy || credentialMutation;
        if (error === memoryScopeChanged || (ctx && !(terminal ? privacyMemoryContextCurrent(ctx) : memoryContextCurrent(ctx)))) return;
        const text = controller.signal.aborted ?
          (credentialMutation ? "Результат операции с личным ключом не подтверждён. Не повторяйте её автоматически." :
            "Результат запроса памяти не подтверждён. Не повторяйте изменение автоматически.") :
          String(error.message || error);
        memoryPrint("Ошибка: " + text);
        // A late memory result cannot overwrite a separately confirmed call STOP.
        if (sessionId !== null) throw new Error(text);
      } finally {
        clearTimeout(timer);
        if (activeMemoryRead === controller) activeMemoryRead = null;
        if (lockKey) keyInput.disabled = wasDisabled;
      }
    }));
  }
  memoryAction("memory-enroll", async (ctx) => {
    if (!memoryContextCurrent(ctx)) throw memoryScopeChanged;
    const response = await api("/api/rt1/visitor/memory/enroll", {session_id:ctx.sessionId}, ctx.signal);
    if (!privacyMemoryContextCurrent(ctx)) throw memoryScopeChanged;
    if (typeof response.memory_token !== "string" || response.memory_token.length !== 64) throw new Error("Сервер не подтвердил личный ключ.");
    replaceMemoryToken(response.memory_token);
    memoryPrint("Личный ключ создан. Сохраните его в менеджере паролей. Теперь нажмите «Разрешить память». ");
  }, { lockKey:true, credentialMutation:true });
  memoryAction("memory-connect", async (ctx) => {
    const response = await memoryRequest(ctx, "/api/rt1/visitor/memory/connect");
    if (response.ok !== true || response.memory_connected !== true) throw new Error("Сервер не подтвердил подключение памяти.");
    memoryPrint("Память подключена к этой беседе.");
  });
  memoryAction("memory-enable", async (ctx) => {
    const consent = await memoryRequest(ctx, "/api/rt1/visitor/memory/consent", { enabled:true });
    if (consent.ok !== true || consent.consent !== true || !Number.isSafeInteger(consent.revision)) throw new Error("Сервер не подтвердил согласие на память.");
    const connected = await memoryRequest(ctx, "/api/rt1/visitor/memory/connect");
    if (connected.ok !== true || connected.memory_connected !== true) throw new Error("Сервер не подтвердил подключение памяти.");
    memoryPrint("Память разрешена и подключена к этой беседе.");
  });
  // Privacy operations can revoke the canonical visitor while STOP remains
  // uncertain. Keep its exact retry identity until the canonical STOP receipt.
  async function privacyStopAction(ctx, path, data) {
    if (!privacyMemoryContextCurrent(ctx) || sessionId !== ctx.sessionId) throw memoryScopeChanged;
    fenceVisitorTurnsForClose();
    const receipt = await api(path, { session_id:ctx.sessionId, memory_token:ctx.token, ...data }, ctx.signal);
    if (receipt.ok !== true || receipt.session_stopped !== true) throw new Error("RT1_MEMORY_REMOTE_STOP_UNCONFIRMED");
    if (sessionId === ctx.sessionId) {
      sessionId = null;
      turnDeliveryUncertain = false;
    }
    if (!privacyMemoryContextCurrent(ctx)) throw memoryScopeChanged;
    return receipt;
  }

  memoryAction("memory-disable", async (ctx) => {
    await privacyStopAction(ctx, "/api/rt1/visitor/memory/consent", { enabled:false });
    memoryPrint("Память отключена и заметки удалены. Разговор остановлен.");
  }, { privacy:true, lockKey:true });
  memoryAction("memory-save", async (ctx) => {
    const content = el("memory-content").value.trim();
    const key = el("memory-key").value.trim();
    const operation_id = crypto.randomUUID();
    const result = await memoryRequest(ctx, "/api/rt1/visitor/memory/remember", { key, content, operation_id });
    if (result.saved !== true || result.ok !== true) throw new Error("Сохранение не подтверждено сервером.");
    memoryPrint("Сервер подтвердил сохранение заметки: " + key);
  });
  memoryAction("memory-list", async (ctx) => {
    const facts = [];
    let cursor = null;
    for (let page = 0; page < 6; page++) {
      const data = await memoryRequest(ctx, "/api/rt1/visitor/memory/list", { cursor });
      facts.push(...data.facts);
      if (!data.next_cursor) { cursor = null; break; }
      if (data.next_cursor === cursor) throw new Error("Повторяющийся курсор памяти.");
      cursor = data.next_cursor;
    }
    if (cursor) throw new Error("Не удалось получить всю память.");
    memoryPrint(facts.length ? facts.map(f => `${f.key}: ${f.content}`).join("\n") : "Память пуста.");
  });
  memoryAction("memory-receipt", async (ctx) => {
    const data = await memoryRequest(ctx, "/api/rt1/visitor/memory/receipt");
    memoryPrint(data.last_explicit_note || "Нет подтверждения запоминания в текущей беседе.");
  });
  memoryAction("memory-forget", async (ctx) => {
    const key = el("memory-key").value.trim();
    const result = await memoryRequest(ctx, "/api/rt1/visitor/memory/forget", { key, operation_id:crypto.randomUUID() });
    if (result.ok !== true || result.forgotten !== true) throw new Error("Сервер не подтвердил удаление заметки.");
    memoryPrint("Сервер подтвердил удаление заметки: " + key);
  });
  memoryAction("memory-erase", async (ctx) => {
    if (!window.confirm("Удалить все воспоминания?")) return;
    await privacyStopAction(ctx, "/api/rt1/visitor/memory/erase", {});
    memoryPrint("Память удалена и разговор остановлен. Для продолжения подключитесь повторно.");
  }, { privacy:true, lockKey:true });
  memoryAction("memory-revoke", async (ctx) => {
    if (!window.confirm("Удалить все воспоминания и навсегда отозвать личный ключ?")) return;
    await privacyStopAction(ctx, "/api/rt1/visitor/memory/revoke", {});
    replaceMemoryToken("");
    memoryPrint("Ключ отозван, память удалена и разговор остановлен. Создайте новую память для следующего сеанса.");
  }, { privacy:true, lockKey:true });
  memoryAction("memory-rotate", async (ctx) => {
    if (!window.confirm("Заменить личный ключ? Старый ключ немедленно перестанет работать.")) return;
    const data = await privacyStopAction(ctx, "/api/rt1/visitor/memory/rotate", {});
    if (typeof data.memory_token !== "string" || data.memory_token.length !== 64) throw new Error("Сервер не подтвердил новый личный ключ.");
    replaceMemoryToken(data.memory_token);
    memoryPrint("Ключ заменён. Сохраните его в менеджере паролей и начните новый разговор; старый разговор остановлен.");
  }, { privacy:true, lockKey:true, credentialMutation:true });

  memoryAction("memory-contradictions", async (ctx) => {
    const data = await memoryRequest(ctx, "/api/rt1/visitor/memory/contradictions", { content:el("memory-content").value.trim() });
    memoryPrint(data.candidates.length ? data.candidates.map(f => `${f.key}: ${f.content}`).join("\n") : "Противоречия не найдены. Автоматическая перезапись запрещена.");
  });
  memoryAction("memory-validity", async (ctx) => {
    const parseOptional = id => el(id).value.trim() ? Number(el(id).value) : null;
    const result = await memoryRequest(ctx, "/api/rt1/visitor/memory/validity", { key:el("memory-key").value.trim(),
      valid_from:parseOptional("memory-valid-from"), valid_until:parseOptional("memory-valid-until") });
    if (result.ok !== true || result.validity_updated !== true) throw new Error("Сервер не подтвердил сроки актуальности.");
    memoryPrint("Сроки актуальности изменены.");
  });
  memoryAction("memory-summary-draft", async (ctx) => {
    clearMemoryDraft();
    const data = await memoryRequest(ctx, "/api/rt1/visitor/memory/summary/draft");
    if (typeof data.source_digest !== "string" || !data.source_digest || typeof data.text !== "string") {
      throw new Error("Сервер не подтвердил проект резюме.");
    }
    memorySummaryDraft = { ctx, digest:data.source_digest };
    el("memory-summary-content").value = data.text;
    memoryPrint("Проверьте текст и подтвердите его явно. Автоматического одобрения нет.");
  });
  memoryAction("memory-summary-approve", async (ctx) => {
    if (!memorySummaryDraft || !memoryContextCurrent(memorySummaryDraft.ctx)) {
      clearMemoryDraft();
      throw new Error("Сначала подготовьте проект резюме.");
    }
    try {
      const result = await memoryRequest(ctx, "/api/rt1/visitor/memory/summary/approve", { source_digest:memorySummaryDraft.digest,
        key:el("memory-summary-key").value.trim(), content:el("memory-summary-content").value.trim() });
      if (result.ok !== true || result.approved !== true) throw new Error("Сервер не подтвердил сохранение резюме.");
    } catch (error) {
      if (error?.httpStatus === 409 && memoryContextCurrent(ctx)) clearMemoryDraft();
      throw error;
    }
    clearMemoryDraft();
    memoryPrint("Резюме подтверждено и записано.");
  });
  memoryAction("memory-summary-list", async (ctx) => {
    const data = await memoryRequest(ctx, "/api/rt1/visitor/memory/summary/list");
    memoryPrint(data.summaries.length ? data.summaries.map(([key,value])=>`${key}: ${value}`).join("\n") : "Резюме пока нет.");
  });

  // Owner-authorized, aggregate-only memory status; no visitor secrets exposed.
  el("memory-admin-refresh").addEventListener("click", () => busy(async () => {
    if (!memoryConfigured || visitorOnly) throw new Error("Память в этом интерфейсе недоступна.");
    const owner_token = el("owner-token").value.trim();
    if (!owner_token) throw new Error("Введите ключ владельца.");
    const data = await api("/api/rt1/owner/memory/admin", { owner_token });
    el("memory-admin-status").textContent =
      `Профилей: ${data.active_subjects}; фактов: ${data.facts}; очередь: ${data.queued_writes}; истекли: ${data.expired_facts}; удаление: ${data.unreconciled_erasures}`;
  }));

  // All handlers above must be installed before the UI is actionable.
  // This is a readiness receipt for the existing single RT1 script, NOT
  // provider/media admission and not permission to reopen a revoked sender.
  el("unlock-audio").disabled = false;
  renderOwnerControls();
  renderVisitorActions();
  status.dataset.rt1Ready = "true";
  void ensureBootstrap().catch(error => {
    if (!pageHidden && !ownerBusy) message(error.message, true);
  });
})();
