// "Pair a device with arca" in the Sync screen (P182 item 2): the person types both codes, and the field refuses to be filled by a
// paste. Against the pretend backend of `harness.mjs`: the events and the answers are invented here, so what is proved is the screen
// and what it sends back; the conversation itself is the business of the Rust tests. Run with `npm run test:e2e` after `npm run build`.

import assert from "node:assert/strict";
import { after, before, describe, test } from "node:test";
import { deferred, launchBrowser, openApp, serveDist } from "./harness.mjs";

const TIMEOUT = 120_000;
const HUB = { id: "hub-1", name: "Home hub", url: "https://hub.example.test", open: false };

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

/** Opens the Sync screen as a computer that `role` ("grant" has the key, "offer" has none); `run` is the pairing, settled by the test. */
async function openSync(role, run, extra = {}) {
  const handlers = {
    arca_swap_run: () => run.promise,
    arca_mode_status: { hasKey: true, on: true, pendingSend: false },
    arca_epochs_pending: [],
    ...extra,
    list_hubs: [HUB],
    list_conversations: [],
    list_projects: [],
    shared_conversation_ids: [],
    get_settings: { providers: [], activeProvider: "", combos: [], modelPolicies: [], outreach: [], toolCategories: [], persistGrants: true, grantTtlDays: 0, vaultPath: "", generatedPath: "", tavilyKey: "", whisperKey: "", enableShell: false, defaultModels: {}, mcpServers: [], agents: [], sshHosts: [], gitSync: null, limits: null, defaultLimits: [], limitsDisabledByEnv: false, prices: [], version: "0.0.0" },
    sync_status: { paired: true, deviceId: "d", ownerAddress: "0x0", lastTxId: null, lastSyncedAtMs: null, pendingVaultChanges: 0, pendingConfigChanged: false, pendingOauthChanges: 0, syncignorePatternCount: 0 },
    git_sync_configured: false,
    arca_pair_role: role,
    arca_pair_run: () => run.promise,
  };
  const opened = await openApp(browser, app, { handlers });
  await opened.page.getByRole("button", { name: "Sync", exact: true }).click();
  await opened.page.getByRole("heading", { name: "Pair a device with arca" }).waitFor();
  return opened;
}

/** What the backend sends the page: the `arca-pair-event` the page listens for. */
async function send(opened, payload) {
  const listener = opened.calls.find((c) => c.cmd === "plugin:event|listen" && c.args.event === "arca-pair-event");
  assert.ok(listener, "the screen listens for the pairing events");
  await opened.page.evaluate(
    ({ handler, payload }) => window.__TAURI_INTERNALS__.runCallback(handler, { event: "arca-pair-event", id: 1, payload }),
    { handler: listener.args.handler, payload },
  );
}

describe("pairing a device with arca on the desktop", () => {
  test("the side to play is the one the computer can play, and the codes are typed, never pasted", { timeout: TIMEOUT }, async () => {
    const run = deferred();
    const opened = await openSync("grant", run);
    const { context, page, calls, errors } = opened;
    try {
      await page.getByText("This computer has the vault key").waitFor();
      await page.getByRole("button", { name: "Start", exact: true }).click();
      assert.ok(calls.some((c) => c.cmd === "arca_pair_run" && c.args.hubId === HUB.id), "it starts the pairing with the hub picked");

      await send(opened, { kind: "choose", devices: ["dev-b"] });
      await page.getByRole("button", { name: "dev-b", exact: true }).click();
      assert.deepEqual(calls.findLast((c) => c.cmd === "arca_pair_answer").args.reply, { kind: "picked", index: 0 });

      await send(opened, { kind: "ask", ask: "codeShownByTheNewDevice" });
      const field = page.getByLabel("Code the new device shows");
      await field.waitFor();
      assert.equal(await field.inputValue(), "", "a question opens an empty field, nothing to confirm by clicking");

      // A real paste (the code on the clipboard, Ctrl+V) does not fill the field...
      await context.grantPermissions(["clipboard-read", "clipboard-write"]);
      await page.evaluate(() => navigator.clipboard.writeText("7f3a-91c2-0b4d-e8a5"));
      await field.focus();
      await page.keyboard.press("ControlOrMeta+V");
      assert.equal(await field.inputValue(), "", "a pasted code is not taken");

      // ...and typing does.
      await field.pressSequentially("7f3a-91c2-0b4d-e8a5");
      assert.equal(await field.inputValue(), "7f3a-91c2-0b4d-e8a5");
      await page.getByRole("button", { name: "Confirm", exact: true }).click();
      assert.deepEqual(calls.findLast((c) => c.cmd === "arca_pair_answer").args.reply, { kind: "typed", text: "7f3a-91c2-0b4d-e8a5" });
      assert.equal(await field.inputValue(), "", "the field is emptied once sent");

      await send(opened, { kind: "show", what: "keyFingerprint", value: "aaaa-bbbb-cccc-dddd" });
      await page.getByText("aaaa-bbbb-cccc-dddd").waitFor();
      assert.equal(await page.locator("#arca-pair-typed").count(), 0, "a computed value is never in a field");

      run.resolve("done");
      await page.getByText("Key handed over. The new device still has to check the fingerprint and the head code.").waitFor();
      assert.deepEqual(errors, [], "the page raised no error");
    } finally {
      await context.close();
    }
  });

  test("the fingerprint A hands over stays on the screen after the pairing ends, whichever arrives first", { timeout: TIMEOUT }, async () => {
    // The command returns right after the fingerprint is shown, and the event and the answer travel separately.
    for (const order of ["event first", "answer first"]) {
      const run = deferred();
      const opened = await openSync("grant", run);
      const { context, page, errors } = opened;
      try {
        await page.getByRole("button", { name: "Start", exact: true }).click();
        const fingerprint = { kind: "show", what: "keyFingerprint", value: "aaaa-bbbb-cccc-dddd" };
        if (order === "event first") {
          await send(opened, fingerprint);
          run.resolve("done");
        } else {
          run.resolve("done");
          await page.getByText("Key handed over. The new device still has to check the fingerprint and the head code.").waitFor();
          await send(opened, fingerprint);
        }
        await page.getByText("Key handed over. The new device still has to check the fingerprint and the head code.").waitFor();
        await page.getByText("aaaa-bbbb-cccc-dddd").waitFor({ timeout: 3000 });
        assert.deepEqual(errors, [], `the page raised no error (${order})`);
      } finally {
        await context.close();
      }
    }
  });

  test("text that arrives by autofill or replacement is not taken, only typing is", { timeout: TIMEOUT }, async () => {
    const run = deferred();
    const opened = await openSync("grant", run);
    const { context, page } = opened;
    try {
      await page.getByRole("button", { name: "Start", exact: true }).click();
      await send(opened, { kind: "ask", ask: "codeShownByTheNewDevice" });
      const field = page.getByLabel("Code the new device shows");
      await field.waitFor();
      await page.evaluate(() => {
        const input = document.getElementById("arca-pair-typed");
        Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set.call(input, "7f3a-91c2-0b4d-e8a5");
        input.dispatchEvent(new InputEvent("input", { inputType: "insertReplacementText", data: "7f3a-91c2-0b4d-e8a5", bubbles: true }));
      });
      assert.equal(await field.inputValue(), "", "text put in by replacement/autofill is not taken");
      await field.pressSequentially("7f3a");
      assert.equal(await field.inputValue(), "7f3a", "typing still works");
    } finally {
      await context.close();
    }
  });

  test("a computer with no key shows its code as text and asks for the fingerprint in an empty field", { timeout: TIMEOUT }, async () => {
    const run = deferred();
    const opened = await openSync("offer", run);
    const { context, page, errors } = opened;
    try {
      await page.getByText("This computer will receive the vault key from another device").waitFor();
      await page.getByRole("button", { name: "Start", exact: true }).click();

      await send(opened, { kind: "show", what: "offerCode", value: "7f3a-91c2-0b4d-e8a5" });
      await page.getByText("7f3a-91c2-0b4d-e8a5").waitFor();
      assert.equal(await page.locator("#arca-pair-typed").count(), 0, "its own code is not in a field");

      await send(opened, { kind: "ask", ask: "fingerprintShownByTheOldDevice" });
      const field = page.getByLabel("Fingerprint and head code the old device shows (or none)");
      await field.waitFor();
      assert.equal(await field.inputValue(), "");
      assert.equal(await page.getByText("7f3a-91c2-0b4d-e8a5").count(), 0, "the question replaces what was shown");

      run.resolve("done");
      await page.getByText("Key stored on this device.").waitFor();
      assert.deepEqual(errors, [], "the page raised no error");
    } finally {
      await context.close();
    }
  });

  test("giving up reaches the backend and says so, and an error from the backend is shown", { timeout: TIMEOUT }, async () => {
    const run = deferred();
    const opened = await openSync("offer", run);
    const { context, page, calls, errors } = opened;
    try {
      await page.getByRole("button", { name: "Start", exact: true }).click();
      await page.getByRole("button", { name: "Cancel", exact: true }).click();
      assert.ok(calls.some((c) => c.cmd === "arca_pair_cancel"), "cancel reaches the backend");
      run.resolve("cancelled");
      await page.getByText("Cancelled.").waitFor();
      assert.deepEqual(errors, [], "the page raised no error");
    } finally {
      await context.close();
    }

    const failing = deferred();
    const second = await openSync("offer", failing);
    try {
      await second.page.getByRole("button", { name: "Start", exact: true }).click();
      failing.reject("not signed in to 'Home hub' yet: sign in to this hub first");
      await second.page.getByText("Pairing failed: not signed in to 'Home hub' yet: sign in to this hub first").waitFor();
      assert.deepEqual(second.errors, [], "the page raised no error");
    } finally {
      await second.context.close();
    }
  });

  // P-49: the key swap. Both devices have a key, so the person says which side this computer plays; the same events and the same
  // typed-only field carry the conversation, and `arca_swap_run` (not `arca_pair_run`) is what starts it.
  describe("swapping the key after a lost device", () => {
    const NEWER = { epoch: 1, id: `manifest/${"ab".repeat(32)}` };
    const SWAP_GRANT = "Hand the new key to a device on the old key";
    const SWAP_REPLACE = "Replace this device's key with the newer one";
    const FINGERPRINT_AND_HEAD = "0123-4567-89ab-cdef 0123-4567-89ab-cdef-0123-4567-89ab-cdef";

    test("the device that switched hands the new key over with its own command and shows the fingerprint and the head code", { timeout: TIMEOUT }, async () => {
      const run = deferred();
      const opened = await openSync("grant", run);
      const { context, page, calls, errors } = opened;
      try {
        await page.getByRole("button", { name: SWAP_GRANT, exact: true }).click();
        const started = calls.filter((c) => c.cmd === "arca_swap_run");
        assert.deepEqual(started.map((c) => c.args), [{ hubId: HUB.id, side: "grant" }]);
        assert.equal(calls.filter((c) => c.cmd === "arca_pair_run").length, 0, "the ordinary pairing was not started");

        await send(opened, { kind: "show", what: "keyFingerprint", value: FINGERPRINT_AND_HEAD });
        await page.getByText(FINGERPRINT_AND_HEAD).waitFor();
        await page.getByText(/head code of the vault it opens/).waitFor();
        assert.equal(await page.locator("#arca-pair-typed").count(), 0, "a computed value is never in a field");

        run.resolve("done");
        await page.getByText("Key handed over. The other device still has to check the fingerprint and the head code.").waitFor();
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("the swap buttons are offered to a computer with a key, and the one that replaces only while a newer epoch is pending", { timeout: TIMEOUT }, async () => {
      const nothing = await openSync("grant", deferred(), { arca_epochs_pending: [] });
      try {
        await nothing.page.getByRole("button", { name: SWAP_GRANT, exact: true }).waitFor();
        assert.equal(await nothing.page.getByRole("button", { name: SWAP_REPLACE, exact: true }).count(), 0, "no newer epoch, nothing to swap to");
      } finally {
        await nothing.context.close();
      }
      const pending = await openSync("grant", deferred(), { arca_epochs_pending: [NEWER] });
      try {
        await pending.page.getByRole("button", { name: SWAP_REPLACE, exact: true }).waitFor();
      } finally {
        await pending.context.close();
      }
      const keyless = await openSync("offer", deferred(), { arca_epochs_pending: [NEWER] });
      try {
        await keyless.page.getByRole("button", { name: "Start", exact: true }).waitFor();
        assert.equal(await keyless.page.getByRole("button", { name: SWAP_GRANT, exact: true }).count(), 0, "a computer with no key has nothing to hand over");
        assert.equal(await keyless.page.getByRole("button", { name: SWAP_REPLACE, exact: true }).count(), 0, "and no key to replace");
      } finally {
        await keyless.context.close();
      }
    });

    test("with the arca mode off there is no swap, and the backend is not asked for epochs", { timeout: TIMEOUT }, async () => {
      const off = await openSync("grant", deferred(), { arca_mode_status: { hasKey: true, on: false, pendingSend: false }, arca_epochs_pending: [NEWER] });
      try {
        await off.page.getByRole("button", { name: "Start", exact: true }).waitFor();
        assert.equal(await off.page.getByRole("button", { name: SWAP_GRANT, exact: true }).count(), 0);
        assert.equal(await off.page.getByRole("button", { name: SWAP_REPLACE, exact: true }).count(), 0);
        assert.equal(off.calls.filter((c) => c.cmd === "arca_epochs_pending").length, 0, "mode off: nothing to ask");
      } finally {
        await off.context.close();
      }
    });

    test("replacing the key asks first, lists the newer epoch, publishes nothing until the second click, and the codes are typed", { timeout: TIMEOUT }, async () => {
      const run = deferred();
      const opened = await openSync("grant", run, { arca_epochs_pending: [NEWER] });
      const { context, page, calls, errors } = opened;
      try {
        await page.getByRole("button", { name: SWAP_REPLACE, exact: true }).click();
        await page.getByText(/erased and rebuilt from the hub/).waitFor();
        // The Arca mode section lists the same epoch above; this one is the pairing section's own.
        await page.locator("section").filter({ hasText: "Pair a device with arca" }).getByText(/Epoch 1/).waitFor();
        assert.equal(calls.filter((c) => c.cmd === "arca_swap_run").length, 0, "one click publishes no offer");

        await page.getByRole("button", { name: "Cancel", exact: true }).click();
        await page.getByRole("button", { name: SWAP_REPLACE, exact: true }).waitFor();
        assert.equal(calls.filter((c) => c.cmd === "arca_swap_run").length, 0, "cancelling publishes nothing");

        await page.getByRole("button", { name: SWAP_REPLACE, exact: true }).click();
        await page.getByRole("button", { name: "Yes, replace the key", exact: true }).click();
        assert.deepEqual(calls.filter((c) => c.cmd === "arca_swap_run").map((c) => c.args), [{ hubId: HUB.id, side: "replace" }]);

        await send(opened, { kind: "show", what: "offerCode", value: "7f3a-91c2-0b4d-e8a5" });
        await page.getByText(/On the device that switched to the new key/).waitFor();
        await send(opened, { kind: "ask", ask: "fingerprintShownByTheOldDevice" });
        const field = page.getByLabel("Fingerprint and head code the other device shows");
        await field.waitFor();
        assert.equal(await field.inputValue(), "");
        await context.grantPermissions(["clipboard-read", "clipboard-write"]);
        await page.evaluate((text) => navigator.clipboard.writeText(text), FINGERPRINT_AND_HEAD);
        await field.focus();
        await page.keyboard.press("ControlOrMeta+V");
        assert.equal(await field.inputValue(), "", "a pasted code is not taken");
        await field.pressSequentially(FINGERPRINT_AND_HEAD);
        await page.getByRole("button", { name: "Confirm", exact: true }).click();
        assert.deepEqual(calls.findLast((c) => c.cmd === "arca_pair_answer").args.reply, { kind: "typed", text: FINGERPRINT_AND_HEAD });
        // From here the core reads no more answers: a Cancel would promise what it cannot do, so it is not offered.
        await page.getByText(/Replacing the key… This cannot be cancelled now/).waitFor();
        assert.equal(await page.getByRole("button", { name: "Cancel", exact: true }).count(), 0, "no Cancel once the codes were sent");

        run.resolve("done");
        await page.getByText("Key replaced on this device.").waitFor();
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("the confirmation to replace uses the epochs as they are when it is clicked, not as they were when the screen opened", { timeout: TIMEOUT }, async () => {
      // Pending when the screen opens; gone by the click (acknowledged or rotated from the Arca mode section).
      let pending = [NEWER];
      const loop = cycle();
      const opened = await openSync("grant", deferred(), { arca_epochs_pending: () => pending, arca_loop_last: loop.arca_loop_last });
      const { context, page, calls, errors } = opened;
      try {
        const button = page.getByRole("button", { name: SWAP_REPLACE, exact: true });
        await button.waitFor();
        await opening(opened);
        pending = [];
        await button.click();
        await page.getByText(/No newer key epoch is pending on this device any more/).waitFor();
        assert.equal(await page.getByRole("button", { name: "Yes, replace the key", exact: true }).count(), 0, "no confirmation for something that is gone");
        assert.equal(calls.filter((c) => c.cmd === "arca_swap_run").length, 0, "nothing was published");
        // The sentence goes when an epoch is pending again.
        pending = [NEWER];
        await loop.run(opened);
        await button.waitFor(WAIT);
        await page.getByText(/No newer key epoch is pending on this device any more/).waitFor({ state: "detached", ...WAIT });
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("giving up a swap reaches the backend, and an error from it is shown as a swap failure", { timeout: TIMEOUT }, async () => {
      const run = deferred();
      const opened = await openSync("grant", run);
      try {
        await opened.page.getByRole("button", { name: SWAP_GRANT, exact: true }).click();
        await opened.page.getByRole("button", { name: "Cancel", exact: true }).click();
        assert.ok(opened.calls.some((c) => c.cmd === "arca_pair_cancel"), "cancel reaches the backend");
        run.resolve("cancelled");
        await opened.page.getByText("Cancelled.").waitFor();
      } finally {
        await opened.context.close();
      }
      const failing = deferred();
      const second = await openSync("grant", failing);
      try {
        await second.page.getByRole("button", { name: SWAP_GRANT, exact: true }).click();
        failing.reject("no device is waiting for a key: start the swap on the device that is replacing its key, then try again");
        await second.page.getByText(/Pairing failed: no device is waiting for a key/).waitFor();
        assert.deepEqual(second.errors, [], "the page raised no error");
      } finally {
        await second.context.close();
      }
    });

    // P224 (1): the Arca mode section is who learns about a newer epoch (after a cycle, a sync, turning the mode on or an
    // acknowledgement); this section has to follow it without the screen being reopened.
    const NOTHING_NEWER = /No newer key epoch is pending on this device any more/;
    const WAIT = { timeout: 10_000 };
    const replaceButton = (page) => page.getByRole("button", { name: SWAP_REPLACE, exact: true });
    const asked = (calls, cmd) => calls.filter((c) => c.cmd === cmd).length;

    /** Waits for the epochs to have been asked `count` times and no more: a read still in flight would pick up what a test changes
     * next, and two sections feeding each other would never stop. */
    async function reads(opened, count) {
      for (let i = 0; i < 100 && asked(opened.calls, "arca_epochs_pending") < count; i++) await opened.page.waitForTimeout(100);
      await opened.page.waitForTimeout(300);
      assert.equal(asked(opened.calls, "arca_epochs_pending"), count, "the epochs asked, and then no more");
    }
    /** The two reads of the opening screen: one of each section. */
    const opening = (opened) => reads(opened, 2);

    /** A round of the automatic cycle: the loop's event, with `arca_loop_last` answering a newer time each round. */
    function cycle() {
      let atMs = 0;
      return {
        arca_loop_last: () => (atMs === 0 ? null : { atMs, report: null, error: null, stopped: false }),
        async run(opened) {
          atMs += 1000;
          let listener;
          for (let i = 0; i < 100 && !listener; i++) {
            listener = opened.calls.find((c) => c.cmd === "plugin:event|listen" && c.args.event === "arca-loop-report");
            if (!listener) await opened.page.waitForTimeout(100);
          }
          assert.ok(listener, "the screen listens to the cycle");
          await opened.page.evaluate(
            (handler) => window.__TAURI_INTERNALS__.runCallback(handler, { event: "arca-loop-report", id: 1, payload: null }),
            listener.args.handler,
          );
        },
      };
    }

    async function acknowledge(page) {
      await page.getByRole("button", { name: "Acknowledge and keep syncing", exact: true }).click();
      await page.getByRole("button", { name: "Yes, acknowledge", exact: true }).click();
      await page.getByText("Acknowledged. Syncing can go on.").waitFor(WAIT);
    }

    test("an epoch found by a cycle while the screen is open brings the replace button", { timeout: TIMEOUT }, async () => {
      let pending = [];
      const loop = cycle();
      const opened = await openSync("grant", deferred(), { arca_epochs_pending: () => pending, arca_loop_last: loop.arca_loop_last });
      try {
        await opened.page.getByRole("button", { name: SWAP_GRANT, exact: true }).waitFor();
        await opening(opened);
        assert.equal(await replaceButton(opened.page).count(), 0, "nothing pending when the screen opens");
        pending = [NEWER];
        await loop.run(opened);
        await replaceButton(opened.page).waitFor(WAIT);
        // Only the Arca mode section asks: the list comes with its notice.
        await reads(opened, 3);
        assert.deepEqual(opened.errors, [], "the page raised no error");
      } finally {
        await opened.context.close();
      }
    });

    test("turning the arca mode on brings the swap buttons without reopening the screen", { timeout: TIMEOUT }, async () => {
      let status = { hasKey: true, on: false, pendingSend: false };
      const opened = await openSync("grant", deferred(), {
        arca_mode_status: () => status,
        arca_epochs_pending: () => [NEWER],
        arca_mode_enable: () => {
          status = { hasKey: true, on: true, pendingSend: false };
          return { needsReload: false };
        },
      });
      const { context, page, errors } = opened;
      try {
        await page.getByRole("button", { name: "Turn on arca mode", exact: true }).click();
        assert.equal(await page.getByRole("button", { name: SWAP_GRANT, exact: true }).count(), 0, "mode off: no swap yet");
        await page.getByRole("button", { name: "Yes, turn it on", exact: true }).click();
        await page.getByRole("button", { name: SWAP_GRANT, exact: true }).waitFor(WAIT);
        await replaceButton(page).waitFor(WAIT);
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("acknowledging the epoch takes the replace button away", { timeout: TIMEOUT }, async () => {
      let pending = [NEWER];
      const opened = await openSync("grant", deferred(), {
        arca_epochs_pending: () => pending,
        arca_epochs_acknowledge: () => {
          pending = [];
        },
      });
      const { context, page, errors } = opened;
      try {
        await replaceButton(page).waitFor();
        await opening(opened);
        await acknowledge(page);
        await replaceButton(page).waitFor({ state: "detached", ...WAIT });
        assert.equal(await page.getByRole("button", { name: SWAP_GRANT, exact: true }).count(), 1, "the other side of the swap stays");
        assert.equal(await page.getByText(NOTHING_NEWER).count(), 0, "no confirmation was open: nothing to say");
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("an epoch acknowledged under an open confirmation closes it and says why, until another epoch turns up", { timeout: TIMEOUT }, async () => {
      let pending = [NEWER];
      const loop = cycle();
      const opened = await openSync("grant", deferred(), {
        arca_loop_last: loop.arca_loop_last,
        arca_epochs_pending: () => pending,
        arca_epochs_acknowledge: () => {
          pending = [];
        },
      });
      const { context, page, calls, errors } = opened;
      try {
        await replaceButton(page).waitFor();
        await opening(opened);
        await replaceButton(page).click();
        const yes = page.getByRole("button", { name: "Yes, replace the key", exact: true });
        await yes.waitFor();
        await acknowledge(page);
        await page.getByText(NOTHING_NEWER).waitFor(WAIT);
        assert.equal(await yes.count(), 0, "no confirmation for something that is gone");
        assert.equal(asked(calls, "arca_swap_run"), 0, "nothing was published");

        pending = [{ epoch: 2, id: `manifest/${"cd".repeat(32)}` }];
        await loop.run(opened);
        await replaceButton(page).waitFor(WAIT);
        await page.getByText(NOTHING_NEWER).waitFor({ state: "detached", ...WAIT });
        assert.equal(await yes.count(), 0, "a new epoch does not reopen the confirmation");
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("a read that fails after a swap keeps the replace button", { timeout: TIMEOUT }, async () => {
      let failing = false;
      const run = deferred();
      const opened = await openSync("grant", run, {
        arca_epochs_pending: () => (failing ? Promise.reject("the state file could not be read") : [NEWER]),
      });
      const { context, page, errors } = opened;
      try {
        await replaceButton(page).waitFor();
        await opening(opened);
        await page.getByRole("button", { name: SWAP_GRANT, exact: true }).click();
        failing = true;
        run.resolve("done");
        await page.getByText("Key handed over.", { exact: false }).waitFor(WAIT);
        // Both sections ask again after a swap, and both fail.
        await reads(opened, 4);
        assert.equal(await replaceButton(page).count(), 1, "a failed read is not an empty list");
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("of two clicks on 'replace' waiting on the backend, only the answer of the last one counts", { timeout: TIMEOUT }, async () => {
      let held = null;
      const opened = await openSync("grant", deferred(), { arca_epochs_pending: () => (held ? held.promise : [NEWER]) });
      const { context, page, errors } = opened;
      try {
        await replaceButton(page).waitFor();
        await opening(opened);
        const first = deferred();
        held = first;
        await replaceButton(page).click();
        await reads(opened, 3);
        const second = deferred();
        held = second;
        await replaceButton(page).click();
        await reads(opened, 4);
        const yes = page.getByRole("button", { name: "Yes, replace the key", exact: true });
        first.resolve([NEWER]);
        await page.waitForTimeout(500);
        assert.equal(await yes.count(), 0, "the answer of the first click is left behind");
        second.resolve([NEWER]);
        await yes.waitFor(WAIT);
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("an answer to 'replace' that arrives while another swap runs opens no confirmation", { timeout: TIMEOUT }, async () => {
      let held = null;
      const run = deferred();
      const opened = await openSync("grant", run, { arca_epochs_pending: () => (held ? held.promise : [NEWER]) });
      const { context, page, errors } = opened;
      try {
        await replaceButton(page).waitFor();
        await opening(opened);
        const answer = deferred();
        held = answer;
        await replaceButton(page).click();
        await reads(opened, 3);
        await page.getByRole("button", { name: SWAP_GRANT, exact: true }).click();
        held = null;
        answer.resolve([NEWER]);
        await page.waitForTimeout(500);
        run.resolve("done");
        await page.getByText("Key handed over.", { exact: false }).waitFor(WAIT);
        await reads(opened, 5);
        assert.equal(await page.getByRole("button", { name: "Yes, replace the key", exact: true }).count(), 0, "nothing opens by itself");
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("a late answer to 'replace' changes nothing after another swap was started and finished", { timeout: TIMEOUT }, async () => {
      // The read waits on the backend behind a sync cycle, so the person may start, and finish, something else meanwhile.
      const late = [
        ["an epoch", (answer) => answer.resolve([NEWER])],
        ["an empty list", (answer) => answer.resolve([])],
        ["a failure", (answer) => answer.reject("the state file could not be read")],
      ];
      for (const [name, settle] of late) {
        let held = null;
        const run = deferred();
        const opened = await openSync("grant", run, { arca_epochs_pending: () => (held ? held.promise : [NEWER]) });
        const { context, page, errors } = opened;
        try {
          await replaceButton(page).waitFor();
          await opening(opened);
          const answer = deferred();
          held = answer;
          await replaceButton(page).click();
          await reads(opened, 3);
          await page.getByRole("button", { name: SWAP_GRANT, exact: true }).click();
          held = null;
          run.resolve("done");
          await page.getByText("Key handed over.", { exact: false }).waitFor(WAIT);
          await reads(opened, 5);
          settle(answer);
          await page.waitForTimeout(500);
          assert.equal(await page.getByRole("button", { name: "Yes, replace the key", exact: true }).count(), 0, `${name}: nothing opens by itself`);
          assert.equal(await page.getByText("Key handed over.", { exact: false }).count(), 1, `${name}: what was said stays`);
          assert.equal(await page.getByText(/Pairing failed/).count(), 0, `${name}: no failure of a click that was left behind`);
          assert.deepEqual(errors, [], "the page raised no error");
        } finally {
          await context.close();
        }
      }
    });

    // P224 (15): the core can also be the one that finds nothing newer when the person clicks "Yes" (the epoch went away between the
    // confirmation and the precheck). The screen shows the core's sentence without it changing anything, and that sentence is no
    // longer true when a newer epoch is pending again: it must leave on its own, like the one the screen itself finds.
    test("a swap the core says found nothing newer leaves the screen when a newer epoch is pending again", { timeout: TIMEOUT }, async () => {
      let pending = [NEWER];
      const run = deferred();
      const loop = cycle();
      const opened = await openSync("grant", run, { arca_epochs_pending: () => pending, arca_loop_last: loop.arca_loop_last });
      const { context, page, errors } = opened;
      try {
        await replaceButton(page).waitFor();
        await opening(opened);
        await replaceButton(page).click();
        await page.getByRole("button", { name: "Yes, replace the key", exact: true }).click();
        // The epoch went away between the confirmation and the core's precheck, so the swap ends without changing anything.
        pending = [];
        run.resolve({ nothingNewer: "no newer key epoch is pending on this device, so there is nothing to swap to. Nothing was changed." });
        await page.locator("p.settings-error-banner").getByText(/Pairing failed: no newer key epoch is pending on this device/).waitFor(WAIT);
        assert.equal(await page.locator("p.settings-success-banner").count(), 0, "finding nothing newer is not a success");
        assert.equal(await page.getByText(/Key replaced on this device/).count(), 0, "nothing was replaced");
        pending = [NEWER];
        await loop.run(opened);
        await replaceButton(page).waitFor(WAIT);
        await page.getByText(/Pairing failed: no newer key epoch is pending on this device/).waitFor({ state: "detached", ...WAIT });
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });
  });
});
