// Showing a pairing code in the Sync screen (ADR 0006): after a failed pairing the code on screen may be exposed, so it goes away and
// the button to ask for a new one comes back. Against the pretend backend of `harness.mjs`; run with `npm run test:e2e` after
// `npm run build`.

import assert from "node:assert/strict";
import { after, before, describe, test } from "node:test";
import { launchBrowser, openApp, serveDist } from "./harness.mjs";

const TIMEOUT = 120_000;
const FAILURE = "An outdated Warden tried to pair and exposed this code.";

let browser;
let app;
before(async () => {
  browser = await launchBrowser();
  app = await serveDist();
});
after(async () => {
  await browser?.close();
  await app?.stop();
});

async function openSync(codes) {
  const handlers = {
    pairing_start: () => ({ code: codes.shift() }),
    arca_mode_status: { hasKey: true, on: false, pendingSend: false },
    arca_epochs_pending: [],
    list_hubs: [],
    list_conversations: [],
    list_projects: [],
    shared_conversation_ids: [],
    get_settings: { providers: [], activeProvider: "", combos: [], modelPolicies: [], outreach: [], toolCategories: [], persistGrants: true, grantTtlDays: 0, vaultPath: "", generatedPath: "", tavilyKey: "", whisperKey: "", enableShell: false, defaultModels: {}, mcpServers: [], agents: [], sshHosts: [], gitSync: null, limits: null, defaultLimits: [], limitsDisabledByEnv: false, prices: [], version: "0.0.0" },
    sync_status: { paired: true, deviceId: "d", ownerAddress: "0x0", lastTxId: null, lastSyncedAtMs: null, pendingVaultChanges: 0, pendingConfigChanged: false, pendingOauthChanges: 0, syncignorePatternCount: 0 },
    git_sync_configured: false,
    arca_pair_role: "grant",
  };
  const opened = await openApp(browser, app, { handlers });
  await opened.page.getByRole("button", { name: "Sync", exact: true }).click();
  return opened;
}

/** Waits for the screen to listen for `pairing-failed` for the `nth` time, then sends it. */
async function fail(opened, nth) {
  const listens = () => opened.calls.filter((c) => c.cmd === "plugin:event|listen" && c.args.event === "pairing-failed");
  for (let i = 0; i < 100 && listens().length < nth; i++) await opened.page.waitForTimeout(50);
  assert.equal(listens().length, nth, "the screen listens for the failure");
  await opened.page.evaluate(
    ({ handler, payload }) => window.__TAURI_INTERNALS__.runCallback(handler, { event: "pairing-failed", id: 1, payload }),
    { handler: listens()[nth - 1].args.handler, payload: FAILURE },
  );
}

describe("showing a pairing code on the desktop", () => {
  test("a failed pairing hides the exposed code and offers a new one", { timeout: TIMEOUT }, async () => {
    const opened = await openSync(["ABCD23456789", "EFGH23456789"]);
    const { context, page, errors } = opened;
    try {
      const show = page.getByRole("button", { name: "Show pairing code", exact: true });
      const first = page.getByText("ABCD23456789", { exact: true });
      await show.click();
      await first.waitFor();

      await fail(opened, 1);
      await page.getByText(FAILURE).waitFor();
      assert.equal(await first.count(), 0, "the exposed code is still on screen");
      assert.equal(await show.count(), 1, "no way to ask for a new code");

      await show.click();
      await page.getByText("EFGH23456789", { exact: true }).waitFor();
      assert.equal(await page.getByText(FAILURE).count(), 0, "the old failure is still on screen");
      assert.equal(await page.getByPlaceholder("XXXXXXXXXXXX", { exact: true }).count(), 1, "the field does not ask for 12 characters");
      assert.deepEqual(errors, []);
    } finally {
      await context.close();
    }
  });
});
