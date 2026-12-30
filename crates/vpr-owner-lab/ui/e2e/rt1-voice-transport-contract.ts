import { expect, type Request } from "@playwright/test";

// A server-declined turn may return HTTP 409 before the browser closes its
// local fetch. Once local close aborts the same request, Chromium instead emits
// ERR_ABORTED with no response. Neither outcome proves remote STOP; callers
// must independently assert the canonical worker/close receipts and no late
// media or provider effects. Other transport failures are not accepted.
export async function assertStoppedVoiceTransport(request: Request): Promise<void> {
  const response = await request.response();
  if (response) {
    expect(response.status()).toBe(409);
  } else {
    expect(request.failure()?.errorText).toBe("net::ERR_ABORTED");
  }
}
