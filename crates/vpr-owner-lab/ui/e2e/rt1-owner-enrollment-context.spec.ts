import { expect, test, type Page } from "@playwright/test";

const A = "a".repeat(64), B = "b".repeat(64);
const OWNER_ID = "c".repeat(32), OWNER_TOKEN = "d".repeat(64);
const first = { claim_id: "claim-one", prompt: "Первый вопрос", kind: "factual" };
const second = { claim_id: "claim-two", prompt: "Второй вопрос", kind: "opinion" };
const snapshot = (persona_id: string, count = 0, reviewed = false) => ({
  persona_id, persona_version: 1, capture_state: reviewed ? "reviewed" : "draft",
  answered_count: reviewed ? 2 : count, question_count: 2,
  current_question: reviewed ? null : count === 0 ? first : second,
  claims: reviewed ? [{ claim_id: "reviewed-claim", statement: "Проверено", kind: "factual", owner_reviewed: true }] : [],
});
async function open(page: Page) {
  await page.route("**/api/bootstrap", route => route.fulfill({ json: { csrf_token: "synthetic" } }));
  await page.goto("/rt1");
  await expect(page.locator("#status")).toHaveAttribute("data-rt1-ready", "true");
}

test("switching an enrollment key discards the prior question and late status readback", async ({ page }) => {
  let release!: () => void;
  const gate = new Promise<void>(resolve => { release = resolve; });
  let requests: string[] = [];
  await page.route("**/api/rt1/owner/register/status", async route => {
    const token = route.request().postDataJSON().enrollment_token;
    requests.push(token);
    if (token === A) await gate;
    await route.fulfill({ json: snapshot(token === A ? "owner-a" : "owner-b") });
  });
  await open(page);
  await page.locator("#registration-token").fill(A);
  await page.locator("#registration-status").click();
  await expect.poll(() => requests).toEqual([A]);
  await page.locator("#registration-token").fill(B);
  release();
  await expect(page.locator("#registration-status")).toBeEnabled();
  await expect(page.locator("#registration-state")).not.toContainText("owner-a");
  await expect(page.locator("#registration-submit")).toBeDisabled();
  await page.locator("#registration-status").click();
  await expect(page.locator("#registration-state")).toContainText("owner-b");
  await expect(page.locator("#registration-submit")).toBeEnabled();
  await page.locator("#registration-answer").fill("private draft for B");
  await page.locator("#registration-token").fill(A);
  await expect(page.locator("#registration-answer")).toHaveValue("");
  await expect(page.locator("#registration-submit")).toBeDisabled();
});

test("another answer is blocked after a lost response until canonical registration status is read back", async ({ page }) => {
  let count = 0;
  let statusReads = 0;
  const sent: string[] = [];
  await page.route("**/api/rt1/owner/register/status", route => {
    statusReads++;
    return route.fulfill({ json: snapshot("owner-a", count) });
  });
  await page.route("**/api/rt1/owner/register/answer", route => {
    expect(route.request().postDataJSON()).toEqual({ enrollment_token: A, answer: "answer one",
      answer_contract_version: 1, expected_question_claim_id: first.claim_id, expected_answered_count: 0 });
    sent.push(route.request().postDataJSON().answer);
    count++;
    return route.fulfill({ status: 504, json: { code: "PROVIDER_TIMEOUT" } });
  });
  await open(page);
  await page.locator("#registration-token").fill(A);
  await page.locator("#registration-status").click();
  await expect(page.locator("#registration-question")).toHaveText(first.prompt);
  await page.locator("#registration-answer").fill("answer one");
  await page.locator("#registration-submit").click();
  await expect(page.locator("#registration-status")).toBeEnabled();
  await expect(page.locator("#registration-submit")).toBeDisabled();
  expect(sent).toEqual(["answer one"]);
  await page.locator("#registration-status").click();
  await expect(page.locator("#registration-question")).toHaveText(second.prompt);
  await expect(page.locator("#registration-answer")).toHaveValue("");
  await expect(page.locator("#registration-submit")).toBeEnabled();
  expect(statusReads).toBe(2);
});

test("completion protects the current enrollment and owner identity until its one-time account receipt arrives", async ({ page }) => {
  let release!: () => void;
  const gate = new Promise<void>(resolve => { release = resolve; });
  let completing = false;
  await page.route("**/api/rt1/owner/register/status", route => route.fulfill({ json: snapshot("owner-a", 2, true) }));
  await page.route("**/api/rt1/owner/register/complete", async route => {
    expect(route.request().postDataJSON().enrollment_token).toBe(A);
    completing = true;
    await gate;
    return route.fulfill({ json: { owner_id: OWNER_ID, owner_token: OWNER_TOKEN, publication_status: "private" } });
  });
  await page.route("**/api/rt1/owner/status", route => route.fulfill({ json: { owner_id: OWNER_ID, persona_id: "owner-a", persona_version: 2, publication_status: "private" } }));
  await open(page);
  await page.locator("#registration-token").fill(A);
  await page.locator("#registration-status").click();
  await expect(page.locator("#registration-complete")).toBeEnabled();
  await page.locator("#registration-complete").click();
  await expect.poll(() => completing).toBe(true);
  try {
    await expect(page.locator("#registration-token")).toBeDisabled();
    await expect(page.locator("#owner-token")).toBeDisabled();
  } finally { release(); }
  await expect(page.locator("#owner-token")).toHaveValue(OWNER_TOKEN);
  await expect(page.locator("#owner-token")).toBeEnabled();
  await expect(page.locator("#registration-token")).toHaveValue("");
  await expect(page.locator("#owner-state")).toContainText("owner-a");
});

test("a routine refresh preserves a draft only while the same canonical unanswered question remains", async ({ page }) => {
  let count = 0;
  await page.route("**/api/rt1/owner/register/status", route => route.fulfill({ json: snapshot("owner-a", count) }));
  await open(page);
  await page.locator("#registration-token").fill(A);
  await page.locator("#registration-status").click();
  await expect(page.locator("#registration-question")).toHaveText(first.prompt);
  await page.locator("#registration-answer").fill("unfinished answer");
  await page.locator("#registration-status").click();
  await expect(page.locator("#registration-submit")).toBeEnabled();
  await expect(page.locator("#registration-answer")).toHaveValue("unfinished answer");
  count = 1;
  await page.locator("#registration-status").click();
  await expect(page.locator("#registration-question")).toHaveText(second.prompt);
  await expect(page.locator("#registration-answer")).toHaveValue("");
});

test("HTTP success without the actual one-time owner credential cannot be displayed as a completed account", async ({ page }) => {
  await page.route("**/api/rt1/owner/register/status", route => route.fulfill({ json: snapshot("owner-a", 2, true) }));
  await page.route("**/api/rt1/owner/register/complete", route => route.fulfill({ json: { owner_id: OWNER_ID, publication_status: "private" } }));
  await open(page);
  await page.locator("#registration-token").fill(A);
  await page.locator("#registration-status").click();
  await expect(page.locator("#registration-complete")).toBeEnabled();
  await page.locator("#registration-complete").click();
  await expect(page.locator("#registration-status")).toBeEnabled();
  await expect(page.locator("#registration-token")).toHaveValue(A);
  await expect(page.locator("#owner-token")).toHaveValue("");
  await expect(page.locator("#registration-complete")).toBeDisabled();
  await expect(page.locator("#status")).toContainText("Создание кабинета не подтверждено");
});

test("owner completes the existing enrollment API journey from begin through reviewed claims and usable private account", async ({ page }) => {
  const actions: string[] = [];
  const ownerCapture = (stage: "answered" | "captured" | "reviewed", reviewed = false) => ({
    ...snapshot("owner-a", 2, true), capture_state: stage === "answered" ? "draft" : stage,
    claims: [{ claim_id: "claim-one", statement: "Первый ответ", kind: "factual", owner_reviewed: reviewed }],
  });
  await page.route("**/api/rt1/owner/register/begin", route => {
    expect(route.request().postDataJSON().persona_id).toBe("owner-a");
    actions.push("begin");
    return route.fulfill({ json: { enrollment_token: A, capture: snapshot("owner-a") } });
  });
  let answers = 0;
  await page.route("**/api/rt1/owner/register/answer", route => {
    const data = route.request().postDataJSON();
    expect(data).toEqual({ enrollment_token: A, answer: answers === 0 ? "first answer" : "second answer",
      answer_contract_version: 1, expected_question_claim_id: (answers === 0 ? first : second).claim_id,
      expected_answered_count: answers });
    actions.push(data.answer);
    answers++;
    return route.fulfill({ json: answers === 1 ? snapshot("owner-a", 1) : ownerCapture("answered") });
  });
  await page.route("**/api/rt1/owner/register/finish", route => {
    expect(route.request().postDataJSON().enrollment_token).toBe(A);
    actions.push("finish");
    return route.fulfill({ json: ownerCapture("captured") });
  });
  await page.route("**/api/rt1/owner/register/approve", route => {
    expect(route.request().postDataJSON()).toEqual({ enrollment_token: A, claim_id: "claim-one" });
    actions.push("approve");
    return route.fulfill({ json: ownerCapture("captured", true) });
  });
  await page.route("**/api/rt1/owner/register/complete", route => {
    expect(route.request().postDataJSON().enrollment_token).toBe(A);
    actions.push("complete");
    return route.fulfill({ json: { owner_id: OWNER_ID, owner_token: OWNER_TOKEN, publication_status: "private" } });
  });
  await page.route("**/api/rt1/owner/status", route => {
    expect(route.request().postDataJSON().owner_token).toBe(OWNER_TOKEN);
    actions.push("owner-status");
    return route.fulfill({ json: { owner_id: OWNER_ID, persona_id: "owner-a", persona_version: 2, publication_status: "private" } });
  });
  await open(page);
  await page.locator("#registration-persona-id").fill("owner-a");
  await page.locator("#registration-begin").click();
  await expect(page.locator("#registration-token")).toHaveValue(A);
  for (const [question, answer] of [[first, "first answer"], [second, "second answer"]] as const) {
    await expect(page.locator("#registration-question")).toHaveText(question.prompt);
    await page.locator("#registration-answer").fill(answer);
    await page.locator("#registration-submit").click();
  }
  await expect(page.locator("#registration-finish")).toBeEnabled();
  await page.locator("#registration-finish").click();
  await expect(page.locator("#registration-claims button")).toBeEnabled();
  await page.locator("#registration-claims button").click();
  await expect(page.locator("#registration-complete")).toBeEnabled();
  await page.locator("#registration-complete").click();
  await expect(page.locator("#owner-token")).toHaveValue(OWNER_TOKEN);
  await expect(page.locator("#owner-state")).toContainText("owner-a");
  expect(actions).toEqual(["begin", "first answer", "second answer", "finish", "approve", "complete", "owner-status"]);
});


test("stale question response requires an explicit current status before another answer", async ({ page }) => {
  let count = 0;
  let requests = 0;
  await page.route("**/api/rt1/owner/register/status", route => route.fulfill({ json: snapshot("owner-a", count) }));
  await page.route("**/api/rt1/owner/register/answer", route => {
    const data = route.request().postDataJSON();
    requests++;
    if (requests === 1) {
      expect(data).toEqual({ enrollment_token: A, answer: "old answer", answer_contract_version: 1,
        expected_question_claim_id: first.claim_id, expected_answered_count: 0 });
      count = 1; // Another tab advanced the canonical question before this request.
      return route.fulfill({ status: 409, json: { code: "RT1_CAPTURE_ANSWER_STALE" } });
    }
    expect(data).toEqual({ enrollment_token: A, answer: "new answer", answer_contract_version: 1,
      expected_question_claim_id: second.claim_id, expected_answered_count: 1 });
    count = 2;
    return route.fulfill({ json: {...snapshot("owner-a", 2), current_question: null} });
  });
  await open(page);
  await page.locator("#registration-token").fill(A);
  await page.locator("#registration-status").click();
  await expect(page.locator("#registration-question")).toHaveText(first.prompt);
  await page.locator("#registration-answer").fill("old answer");
  await page.locator("#registration-submit").click();
  await expect(page.locator("#registration-status")).toBeEnabled();
  await expect(page.locator("#registration-submit")).toBeDisabled();
  await expect(page.locator("#registration-answer")).toHaveValue("");
  expect(requests).toBe(1);
  await page.locator("#registration-status").click();
  await expect(page.locator("#registration-question")).toHaveText(second.prompt);
  await page.locator("#registration-answer").fill("new answer");
  await page.locator("#registration-submit").click();
  await expect(page.locator("#registration-finish")).toBeEnabled();
  expect(requests).toBe(2);
});
