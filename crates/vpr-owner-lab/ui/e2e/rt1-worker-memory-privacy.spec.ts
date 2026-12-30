// Canonical HTTP + PostgreSQL + actual local aiortc RTP STOP. Only synthetic
// data, isolated database and reviewed test Persona; not external provider proof.
import { expect, test, type BrowserContext, type Page } from "@playwright/test";

const base = "http://127.0.0.1:18787";
const worker = "http://127.0.0.1:18789";

async function provision(owner: Page): Promise<string> {
  await owner.goto(base + "/", { waitUntil: "domcontentloaded" });
  await expect(owner.locator("#workflow-state")).toContainText("Ожидает проверки владельцем", { timeout: 25_000 });
  await owner.getByLabel("Идентификатор Persona").fill("rt1-memory-privacy-e2e");
  await owner.getByRole("button", { name: "Создать Persona" }).click();
  const answers = ["Слушаю внимательно", "Говорю спокойно", "Отвечаю кратко"];
  for (const [index, answer] of answers.entries()) {
    await owner.getByPlaceholder("Ответьте своими словами").fill(answer);
    await owner.getByRole("button", { name: "Сохранить ответ" }).click();
    await expect(owner.locator("#persona-progress")).toContainText(`${index + 1}/${answers.length}`);
  }
  await owner.getByRole("button", { name: "Перейти к проверке" }).click();
  const accept = owner.getByRole("button", { name: "Подтвердить без изменений" });
  await expect(accept).toHaveCount(answers.length);
  for (const _ of answers) await accept.first().click();
  await owner.getByRole("button", { name: "Подтвердить Persona" }).click();
  await expect(owner.locator("#persona-progress")).toContainText("версия 2");
  await owner.goto(base + "/rt1");
  await owner.locator("#provision").click();
  await expect(owner.locator("#status")).toContainText("Кабинет создан");
  await owner.locator("#publish").click();
  await expect(owner.locator("#status")).toContainText("Persona опубликована");
  return owner.locator("#invite-token").inputValue();
}

async function join(context: BrowserContext, invite: string, key?: string) {
  const page = await context.newPage();
  await page.goto(base + "/rt1", {waitUntil:"domcontentloaded",timeout:30_000});
  await page.locator("#visitor-token").fill(invite);
  await page.locator("#consent").check();
  if (key) {
    await expect(page.locator("#memory-panel")).toBeVisible();
    await expect(page.locator("#memory-token")).toBeEnabled();
    await page.locator("#memory-token").fill(key);
  }
  const startedRequest = page.waitForRequest(request =>
    request.method() === "POST" && new URL(request.url()).pathname === "/api/rt1/visitor/start",
    {timeout:30_000});
  const started = page.waitForResponse(response => new URL(response.url()).pathname === "/api/rt1/visitor/start", {timeout:30_000});
  await page.locator("#join").click();
  // Compare as a boolean so even synthetic keys are not emitted in assertions.
  expect((await startedRequest).postDataJSON().memory_token === key).toBe(true);
  const response = await started;
  expect(response.ok()).toBeTruthy();
  const id = String((await response.json()).session_id);
  await expect(page.locator("#status")).toContainText("Звук и видео подключены", { timeout: 40_000 });
  await expect.poll(() => page.locator("#video").evaluate((video: HTMLVideoElement) => video.videoWidth), { timeout: 40_000 }).toBeGreaterThan(0);
  const bootstrap = await context.request.get(base + "/api/bootstrap");
  const headers = { "content-type": "application/json", "x-vpr-csrf": String((await bootstrap.json()).csrf_token), origin: base };
  return { page, id, context, headers };
}

async function enroll(page: Page): Promise<string> {
  await page.locator("#memory-enroll").click();
  await expect(page.locator("#memory-output")).toContainText("Личный ключ создан");
  const key = await page.locator("#memory-token").inputValue();
  expect(key.length).toBe(64);
  await page.locator("#memory-enable").click();
  await expect(page.locator("#memory-output")).toContainText("Память разрешена и подключена");
  return key;
}

async function assertClosed(visitor: Awaited<ReturnType<typeof join>>) {
  for (const route of ["status", "close"]) {
    const response = await visitor.context.request.post(base + "/api/rt1/visitor/" + route, {
      headers: visitor.headers, data: { session_id: visitor.id },
    });
    expect(response.status(), "terminal receipt must survive registration removal").toBe(200);
    const receipt = await response.json();
    expect(receipt.remote_stop_confirmed).toBe(true);
    expect(receipt.remote_video_stop_confirmed).toBe(true);
  }
}

async function liveSenders(context: BrowserContext, count: number) {
  await expect.poll(async () => {
    const response = await context.request.get(worker + "/__state", {
      headers: { authorization: "Bearer rt1-local-e2e-secret" },
    });
    expect(response.ok()).toBeTruthy();
    const state = await response.json();
    return [state.audio_senders_live, state.video_senders_live];
  }, { timeout: 25_000 }).toEqual([count, count]);
}

test("privacy STOP closes exact unbound or differently bound caller; terminal receipt is retryable", async ({ browser }) => {
  const contexts: BrowserContext[] = [];
  const newContext = async () => {
    const context = await browser.newContext();
    context.setDefaultTimeout(20_000);
    context.setDefaultNavigationTimeout(30_000);
    contexts.push(context);
    return context;
  };
  try {
    const ownerContext = await newContext();
    const invite = await provision(await ownerContext.newPage());
    // The local worker admits one active sender operation. Close each
    // earlier session before the next admission; simultaneous multi-binding
    // selection remains covered by the Rust registry tests.
    const original = await join(await newContext(), invite);
    const operated = await enroll(original.page);
    await liveSenders(ownerContext, 1);
    await original.page.locator("#leave").click();
    await expect(original.page.locator("#status")).toContainText("остановка аудио и видео подтверждена");
    await assertClosed(original);
    await liveSenders(ownerContext, 0);

    await original.context.close();
    console.log("RT1_MEMORY_STOP_STEP original closed");
    const caller = await join(await newContext(), invite);
    await liveSenders(ownerContext, 1);
    // Typing the personal key does not bind it to the caller's live engine.
    await caller.page.locator("#memory-token").fill(operated);
    caller.page.once("dialog", dialog => dialog.accept());
    await caller.page.locator("#memory-rotate").click();
    await expect(caller.page.locator("#memory-output")).toContainText("Ключ заменён", { timeout: 30_000 });
    const rotated = await caller.page.locator("#memory-token").inputValue();
    expect(rotated.length).toBe(64);
    expect(rotated !== operated).toBe(true);
    await assertClosed(caller);
    await liveSenders(ownerContext, 0);

    // A caller whose engine is bound to another key still explicitly
    // authorizes its own STOP while operating the earlier personal key.
    await caller.context.close();
    console.log("RT1_MEMORY_STOP_STEP unbound caller closed");
    const different = await join(await newContext(), invite);
    const differentKey = await enroll(different.page);
    await liveSenders(ownerContext, 1);
    await different.page.locator("#memory-token").fill(rotated);
    await different.page.locator("#memory-disable").click();
    await expect(different.page.locator("#memory-output")).toContainText("Память отключена", { timeout: 30_000 });
    await assertClosed(different);
    await liveSenders(ownerContext, 0);

    await different.context.close();
    console.log("RT1_MEMORY_STOP_STEP different-bound caller closed");
    const rejoined = await join(await newContext(), invite, differentKey);
    console.log("RT1_MEMORY_STOP_STEP preserved key rejoined");
    await rejoined.page.locator("#memory-list").click();
    await expect(rejoined.page.locator("#memory-output")).toContainText("Память пуста");
    await rejoined.page.locator("#leave").click();
    await expect(rejoined.page.locator("#status")).toContainText("остановка аудио и видео подтверждена");
    await assertClosed(rejoined);
    await liveSenders(ownerContext, 0);
  } finally {
    for (const context of contexts.reverse()) await context.close().catch(() => undefined);
  }
});
