import { defineConfig } from "@playwright/test";
import voice from "./playwright.rt1.voice.config";
export default defineConfig(voice, {
  testMatch: ["rt1-worker-memory-privacy.spec.ts"],
  timeout: 240_000,
  use: {
    launchOptions: {
      ...voice.use?.launchOptions,
      ...(process.env.VPR_E2E_CHROMIUM_BINARY ? { executablePath: process.env.VPR_E2E_CHROMIUM_BINARY } : {}),
    },
  },
});
