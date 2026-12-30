import { expect, test } from "@playwright/test";

const base = "http://127.0.0.1:18787";
const provider = "http://127.0.0.1:18788";
const csrfHeaders = (csrf: string) => ({
  "content-type": "application/json",
  "x-vpr-csrf": csrf,
  origin: base,
});

test("RT1 owner cannot publish a D-ID fixture invitation without confirmed remote video STOP", async ({ page, request }) => {
  // Module scripts must execute before we interpret Owner Lab bootstrap status.
  // Keep the real browser/assets/backend path: no mocked bootstrap or retries.
  const browserErrors: string[] = [];
  const failedRequests: string[] = [];
  const pendingRequests = new Set<string>();
  page.on("pageerror", (error) => browserErrors.push(error.message));
  page.on("request", (request) => pendingRequests.add(request.url()));
  page.on("requestfinished", (request) => pendingRequests.delete(request.url()));
  page.on("requestfailed", (request) => {
    pendingRequests.delete(request.url());
    failedRequests.push(`${request.url()}: ${request.failure()?.errorText ?? "unknown"}`);
  });
  page.on("response", (response) => {
    if (response.status() >= 400 && new URL(response.url()).origin === base) {
      failedRequests.push(`${response.status()} ${response.url()}`);
    }
  });
  try {
    await page.goto("/", { waitUntil: "commit", timeout: 30_000 });
    // The independent watchdog may replace "Загрузка…" with an error while
    // the owner application never initialized. Only the actual canonical
    // workflow state is proof that the ES module graph and backend are ready.
    await expect(page.locator("#workflow-state")).toContainText(
      "Ожидает проверки владельцем", { timeout: 25_000 },
    );
    await expect(page.locator("#status")).not.toContainText("Интерфейс не загрузился");
  } catch (error) {
    throw new Error(`Canonical Owner Lab did not initialize; browserErrors=${JSON.stringify(browserErrors)}; pendingRequests=${JSON.stringify([...pendingRequests])}; failedRequests=${JSON.stringify(failedRequests)}; assertion=${String(error)}`);
  }
  expect(browserErrors, "Owner Lab must initialize without uncaught browser exceptions").toEqual([]);
  await page.getByLabel("Идентификатор Persona").fill("canonical-rt1-e2e");
  await page.getByRole("button", { name: "Создать Persona" }).click();
  const answers = ["Разговариваю спокойно", "Предпочитаю точность", "Объясняю кратко"];
  for (const [index, answer] of answers.entries()) {
    await page.getByPlaceholder("Ответьте своими словами").fill(answer);
    await page.getByRole("button", { name: "Сохранить ответ" }).click();
    await expect(page.locator("#persona-progress")).toContainText(`${index + 1}/${answers.length}`);
  }
  await page.getByRole("button", { name: "Перейти к проверке" }).click();
  const accept = page.getByRole("button", { name: "Подтвердить без изменений" });
  for (let i = 0; i < answers.length; i += 1) {
    await accept.first().click();
  }
  await page.getByRole("button", { name: "Подтвердить Persona" }).click();
  await expect(page.locator("#persona-progress")).toContainText("версия 2");

  const boot = await request.get(`${base}/api/bootstrap`);
  expect(boot.ok()).toBeTruthy();
  const csrf = String((await boot.json()).csrf_token);
  const call = async (path: string, data: object) => {
    const result = await request.post(`${base}${path}`, { headers: csrfHeaders(csrf), data });
    return { status: result.status(), body: await result.json() };
  };
  const provision = await call("/api/rt1/owner/provision", {});
  expect(provision.status).toBe(200);
  const owner_token = String(provision.body.owner_token);
  const publish = await call("/api/rt1/owner/publish", {
    owner_token,
    expected_persona_version: 2,
  });
  // Publication itself must refuse an unusable invitation. The old sequence
  // issued a token and only then blocked visitor START with 503.
  expect(publish.status, JSON.stringify(publish.body)).toBe(503);
  expect(publish.body.code).toBe("RT1_REMOTE_VIDEO_STOP_UNCONFIRMED");
  expect(publish.body).not.toHaveProperty("visitor_token");

  // Even a forged visitor token must not allocate remote D-ID media.
  const start = await call("/api/rt1/visitor/start", {
    visitor_token: "unpublished-visitor-token", consent: true,
  });
  expect(start.status).not.toBe(200);
  expect(start.body).not.toHaveProperty("session_id");

  const forgedText = await request.post(`${base}/api/rt1/visitor/text`, {
    headers: { "content-type": "application/json", origin: base },
    data: { session_id: "forged-session", text: "CSRF bypass attempt" },
  });
  expect(forgedText.status()).toBe(403);
  expect((await forgedText.json()).code).toBe("CSRF_DENIED");

  const deniedText = await call("/api/rt1/visitor/text", {
    session_id: "forged-session", text: "No unfenced LLM egress",
  });
  expect(deniedText.status).not.toBe(200);
  expect(deniedText.body).not.toHaveProperty("reply");
  const deniedVoice = await call("/api/rt1/visitor/voice", {
    session_id: "forged-session", pcm: [0, 0, 0, 0],
  });
  expect(deniedVoice.status).not.toBe(200);

  const providerRequests = async () =>
    (await (await request.get(`${provider}/__state`)).json()).requests as
      { method: string; path: string }[];
  const creates = (await providerRequests()).filter(
    (item) => item.method === "POST" && item.path === "/agents/backend-e2e-agent/streams",
  );
  expect(creates).toHaveLength(0);

  // A second publish attempt still cannot turn invalid D-ID STOP evidence
  // into a usable public invitation or trigger provider CREATE.
  const retry = await call("/api/rt1/owner/publish", {
    owner_token, expected_persona_version: 2,
  });
  expect(retry.status).toBe(503);
  expect(retry.body).not.toHaveProperty("visitor_token");
  expect((await providerRequests()).filter(
    (item) => item.method === "POST" && item.path === "/agents/backend-e2e-agent/streams",
  )).toHaveLength(0);

  // Real localhost HTTP + browser journey for an independent second owner.
  // Uses the same interview/owner/Persona runtime and no mocked endpoints.
  await page.goto("/rt1");
  await page.locator("#registration-persona-id").fill("canonical-owner-b");
  await page.locator("#registration-begin").click();
  await expect(page.locator("#registration-token")).toHaveValue(/^[a-f0-9]{64}$/);
  for (const answer of [
    "Это отдельная Persona владельца B",
    "Предпочитаю точные ответы",
    "Не смешивать чужие данные",
  ]) {
    await expect(page.locator("#registration-submit")).toBeEnabled();
    await page.locator("#registration-answer").fill(answer);
    await page.locator("#registration-submit").click();
  }
  await expect(page.locator("#registration-finish")).toBeEnabled();
  await page.locator("#registration-finish").click();
  for (let index = 0; index < 3; index += 1) {
    const approve = page.locator("#registration-claims button:not([disabled])");
    await expect(approve.first()).toBeVisible();
    await approve.first().click();
  }
  await expect(page.locator("#registration-complete")).toBeEnabled();
  await page.locator("#registration-complete").click();
  await expect(page.locator("#owner-token")).toHaveValue(/^[a-f0-9]{64}$/);
  const ownerBToken = await page.locator("#owner-token").inputValue();
  const ownerB = await call("/api/rt1/owner/status", { owner_token: ownerBToken });
  expect(ownerB.status).toBe(200);
  expect(ownerB.body.persona_id).toBe("canonical-owner-b");
  expect(ownerB.body.persona_version).toBe(2);
  expect(ownerB.body.publication_status).toBeNull();

  const ownerA = await call("/api/rt1/owner/status", { owner_token });
  expect(ownerA.status).toBe(200);
  expect(ownerA.body.persona_id).toBe("canonical-rt1-e2e");
  expect(ownerA.body.owner_id).not.toBe(ownerB.body.owner_id);

  // No owner-specific media credentials => owner B cannot fall back to A's
  // shared credentials, even if the A engine is otherwise ready.
  const blockedB = await call("/api/rt1/owner/publish", {
    owner_token: ownerBToken,
    expected_persona_version: 2,
  });
  expect(blockedB.status).toBe(503);
  expect(blockedB.body).not.toHaveProperty("visitor_token");

  // Two tabs may hold the same authenticated enrollment and question.
  // The actual server must consume that question at most once, even when
  // the two requests race; invalid and legacy uncorrelated bodies cannot
  // attach an answer to a later claim.
  const concurrent = await call("/api/rt1/owner/register/begin", { persona_id: "canonical-e2e-two-tabs" });
  expect(concurrent.status).toBe(201);
  const enrollment_token = String(concurrent.body.enrollment_token);
  const initial = concurrent.body.capture;
  const context = { enrollment_token, answer_contract_version: 1,
    expected_question_claim_id: initial.current_question.claim_id,
    expected_answered_count: initial.answered_count };
  const results = await Promise.all(["First tab answer", "Second tab answer"].map(answer =>
    call("/api/rt1/owner/register/answer", { ...context, answer })));
  expect(results.map(r => r.status).sort()).toEqual([200, 409]);
  expect(results.find(r => r.status === 409)?.body.code).toBe("RT1_CAPTURE_ANSWER_STALE");
  const readEnrollment = () => call("/api/rt1/owner/register/status", { enrollment_token });
  const winner = (await readEnrollment()).body;
  expect(winner).toEqual(results.find(r => r.status === 200)?.body);
  expect(winner.answered_count).toBe(1);
  expect(winner.claims).toHaveLength(1);
  expect(winner.claims[0].claim_id).toBe(context.expected_question_claim_id);
  expect(["First tab answer", "Second tab answer"]).toContain(winner.claims[0].statement);
  const current = { ...context, expected_question_claim_id: winner.current_question.claim_id, expected_answered_count: 1 };
  for(const payload of [
    { ...context, answer: "stale replay" },
    { ...current, expected_question_claim_id: context.expected_question_claim_id, answer: "wrong claim" },
    { ...current, expected_answered_count: 0, answer: "wrong count" },
    { ...current, answer_contract_version: 0, answer: "old protocol" },
    { enrollment_token, answer: "uncorrelated legacy" },
  ]) {
    const denied = await call("/api/rt1/owner/register/answer", payload);
    expect([400,409]).toContain(denied.status);
    expect((await readEnrollment()).body).toEqual(winner);
  }
  const next = await call("/api/rt1/owner/register/answer", { ...current, answer: "Current second answer" });
  expect(next.status).toBe(200);
  expect(next.body.answered_count).toBe(2);
});
