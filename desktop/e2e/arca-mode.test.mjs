// "Arca mode" in the Sync screen (Warden P183): turning the arca mode on takes two clicks (it cannot be undone), and once it is on
// the screen syncs with the hub picked. Against the pretend backend of `harness.mjs`: the answers are invented here, so what is proved
// is the screen and what it sends; the real work is the business of the Rust tests. Run with `npm run test:e2e` after `npm run build`.

import assert from "node:assert/strict";
import { after, before, describe, test } from "node:test";
import { deferred, launchBrowser, openApp, serveDist, snap } from "./harness.mjs";

const TIMEOUT = 120_000;
// What `arca_sync_run` answers when nothing moved and nothing needs a warning (the shape of `SyncPayload`).
const CLEAN_CYCLE = { snapshotCreated: false, pulled: 0, merges: 0, conflicts: 0, filesChanged: 0, pushed: 0, secretLosersSaved: 0, secretIgnored: 0, secretSkipped: [], vaultSkipped: [], vaultSkippedMore: 0, recoveredKept: 0, entriesSkipped: 0, forged: 0, secretFolderMissing: false, vaultEmptied: false, secretEmptied: false, cycleSkipped: false };
const HUB = { id: "hub-1", name: "Home hub", url: "https://hub.example.test", open: false };
const WORK = { id: "hub-2", name: "Work hub", url: "https://work.example.test", open: false };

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

/** Opens the Sync screen as a computer whose arca status is `status()` at each ask; `extra` adds or replaces backend answers. */
async function openSync(status, extra = {}, { hubs = [HUB], colorScheme = "light", locale = "en-US" } = {}) {
  const handlers = {
    list_hubs: hubs,
    list_conversations: [],
    list_projects: [],
    shared_conversation_ids: [],
    get_settings: { providers: [], activeProvider: "", combos: [], modelPolicies: [], outreach: [], toolCategories: [], persistGrants: true, grantTtlDays: 0, vaultPath: "", generatedPath: "", tavilyKey: "", whisperKey: "", enableShell: false, defaultModels: {}, mcpServers: [], agents: [], sshHosts: [], gitSync: null, limits: null, defaultLimits: [], limitsDisabledByEnv: false, prices: [], version: "0.0.0" },
    sync_status: { paired: true, deviceId: "d", ownerAddress: "0x0", lastTxId: null, lastSyncedAtMs: null, pendingVaultChanges: 0, pendingConfigChanged: false, pendingOauthChanges: 0, syncignorePatternCount: 0 },
    git_sync_configured: false,
    arca_pair_role: "grant",
    arca_mode_status: () => status(),
    ...extra,
  };
  const opened = await openApp(browser, app, { handlers, colorScheme, locale });
  await opened.page.getByRole("button", { name: "Sync", exact: true }).click();
  await opened.page.getByRole("heading", { name: locale === "pt-BR" ? "Modo arca" : "Arca mode" }).waitFor();
  return opened;
}

const asked = (calls, cmd) => calls.filter((c) => c.cmd === cmd);
const heading = (page, name = "Arca mode") => page.getByRole("heading", { name });

describe("the arca mode of the vault on the desktop", () => {
  test("turning it on takes a second click that says it cannot be undone, and then the screen offers to sync", { timeout: TIMEOUT }, async () => {
    let current = { hasKey: true, on: false, pendingSend: false };
    const { context, page, calls, errors } = await openSync(() => current, {
      arca_mode_enable: () => {
        current = { hasKey: true, on: true, pendingSend: false };
        return { needsReload: false };
      },
    });
    try {
      await page.getByText("It replaces the Arweave and git sync for this vault").waitFor();
      await snap(page, "desktop-arca-mode-ready", { focus: heading(page), top: true });

      // The first click only asks; nothing is sent to the backend.
      await page.getByRole("button", { name: "Turn on arca mode", exact: true }).click();
      await page.getByText("This cannot be undone").waitFor();
      assert.equal(asked(calls, "arca_mode_enable").length, 0, "one click does not turn it on");
      await snap(page, "desktop-arca-mode-confirm", { focus: heading(page), top: true });

      // Cancelling goes back, still off.
      await page.getByRole("button", { name: "Cancel", exact: true }).click();
      await page.getByRole("button", { name: "Turn on arca mode", exact: true }).waitFor();
      assert.equal(asked(calls, "arca_mode_enable").length, 0);

      // Confirming turns it on, and the screen now shows what the backend says.
      await page.getByRole("button", { name: "Turn on arca mode", exact: true }).click();
      await page.getByRole("button", { name: "Yes, turn it on", exact: true }).click();
      await page.getByText("Done: this vault is now synced by the arca.").waitFor();
      assert.equal(asked(calls, "arca_mode_enable").length, 1);
      await page.getByRole("button", { name: "Sync now", exact: true }).waitFor();
      assert.equal(await page.getByRole("button", { name: "Turn on arca mode" }).count(), 0, "there is no way back");
      assert.deepEqual(errors, [], "the page raised no error");
    } finally {
      await context.close();
    }
  });

  test("the confirmation has a box for the MCP logins, off by default, and what it says is what the backend gets", { timeout: TIMEOUT }, async () => {
    for (const ticked of [false, true]) {
      let current = { hasKey: true, on: false, pendingSend: false, loginsAccepted: false };
      const { context, page, calls, errors } = await openSync(() => current, {
        arca_mode_enable: () => {
          current = { hasKey: true, on: true, pendingSend: false, loginsAccepted: ticked };
          return { needsReload: false };
        },
      });
      try {
        await page.getByRole("button", { name: "Turn on arca mode", exact: true }).click();
        const box = page.getByRole("checkbox", { name: /Also sync the MCP logins/ });
        assert.equal(await box.isChecked(), false, "the logins are never on by default");
        if (ticked) await box.check();
        await page.getByRole("button", { name: "Yes, turn it on", exact: true }).click();
        await page.getByText("Done: this vault is now synced by the arca.").waitFor();
        assert.deepEqual(asked(calls, "arca_mode_enable").map((c) => c.args.syncLogins), [ticked]);
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    }
  });

  test("a mode that was turned on before the consent says the logins are not syncing, and accepting takes a second click", { timeout: TIMEOUT }, async () => {
    let current = { hasKey: true, on: true, pendingSend: false, hubId: HUB.id, loginsAccepted: false };
    const { context, page, calls, errors } = await openSync(() => current, {
      arca_mode_accept_logins: () => {
        current = { ...current, loginsAccepted: true };
        return null;
      },
    });
    try {
      await page.getByText(/MCP logins are not being synced/).waitFor();
      await page.getByRole("button", { name: "Sync MCP logins", exact: true }).click();
      await page.getByText(/You can stop at any time, on this screen; what was already sent stays on the hub and on your other devices/).waitFor();
      assert.equal(asked(calls, "arca_mode_accept_logins").length, 0, "one click does not accept");

      await page.getByRole("button", { name: "Cancel", exact: true }).click();
      assert.equal(asked(calls, "arca_mode_accept_logins").length, 0);
      await page.getByRole("button", { name: "Sync MCP logins", exact: true }).click();
      await page.getByRole("button", { name: "Yes, sync them", exact: true }).click();
      await page.getByText("MCP logins are being synced.").waitFor();
      assert.equal(asked(calls, "arca_mode_accept_logins").length, 1);
      assert.equal(await page.getByRole("button", { name: "Sync MCP logins" }).count(), 0, "nothing left to accept");
      assert.deepEqual(errors, [], "the page raised no error");
    } finally {
      await context.close();
    }
  });

  test("a refused acceptance shows why and leaves the logins not syncing", { timeout: TIMEOUT }, async () => {
    const { context, page, errors } = await openSync(() => ({ hasKey: true, on: true, pendingSend: false, hubId: HUB.id, loginsAccepted: false }), {
      arca_mode_accept_logins: () => Promise.reject("the logins folder /x/mcp_oauth is a link"),
    });
    try {
      await page.getByRole("button", { name: "Sync MCP logins", exact: true }).click();
      await page.getByRole("button", { name: "Yes, sync them", exact: true }).click();
      await page.getByText(/Could not start syncing the logins: the logins folder \/x\/mcp_oauth is a link/).waitFor();
      await page.getByText(/MCP logins are not being synced/).waitFor();
      assert.deepEqual(errors, [], "a refusal is shown, not raised");
    } finally {
      await context.close();
    }
  });

  test("a computer without the key, or with a Send waiting, is told why and has nothing to turn on", { timeout: TIMEOUT }, async () => {
    for (const [status, text] of [
      [{ hasKey: false, on: false, pendingSend: false }, "This computer has no vault key yet"],
      [{ hasKey: true, on: false, pendingSend: true }, "A Send is waiting for the phone"],
    ]) {
      const { context, page, errors } = await openSync(() => status);
      try {
        await page.getByText(text).first().waitFor();
        assert.equal(await page.getByRole("button", { name: "Turn on arca mode" }).count(), 0);
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    }
  });

  test("when turning it on is refused the reason is shown and nothing changes", { timeout: TIMEOUT }, async () => {
    const { context, page, errors } = await openSync(() => ({ hasKey: true, on: false, pendingSend: false }), {
      arca_mode_enable: () => Promise.reject("the Pull before turning the arca mode on failed, so it was not turned on: no network"),
    });
    try {
      await page.getByRole("button", { name: "Turn on arca mode", exact: true }).click();
      await page.getByRole("button", { name: "Yes, turn it on", exact: true }).click();
      await page.getByText(/Could not turn it on: the Pull before turning/).waitFor();
      await page.getByRole("button", { name: "Turn on arca mode", exact: true }).waitFor();
      assert.deepEqual(errors, [], "a refusal is shown, not raised");
    } finally {
      await context.close();
    }
  });

  test("sync now sends the hub picked, waits without a second click, and says what happened", { timeout: TIMEOUT }, async () => {
    const running = deferred();
    const { context, page, calls, errors } = await openSync(() => ({ hasKey: true, on: true, pendingSend: false, hubId: HUB.id }), { arca_sync_run: () => running.promise });
    try {
      await page.getByRole("button", { name: "Sync now", exact: true }).click();
      await page.getByRole("button", { name: "Syncing…" }).waitFor();
      assert.equal(await page.getByRole("button", { name: "Syncing…" }).isDisabled(), true, "a second click cannot start a second cycle");
      assert.deepEqual(asked(calls, "arca_sync_run").map((c) => c.args.hubId), [HUB.id]);

      running.resolve({ ...CLEAN_CYCLE, snapshotCreated: true, pulled: 4, merges: 1, conflicts: 2, filesChanged: 2, pushed: 5 });
      await page.getByText("Synced: 2 files changed here, 5 objects sent to the hub.").waitFor();
      await page.getByText(/Conflicts settled: 2/).waitFor();
      await snap(page, "desktop-arca-mode-synced", { focus: heading(page), top: true });
      await page.getByRole("button", { name: "Sync now", exact: true }).waitFor();
      assert.deepEqual(errors, [], "the page raised no error");
    } finally {
      running.resolve(CLEAN_CYCLE);
      await context.close();
    }
  });

  test("the logins a cycle left out or ignored are listed under the sentence, with the reason in plain words", { timeout: TIMEOUT }, async () => {
    const { context, page, errors } = await openSync(() => ({ hasKey: true, on: true, pendingSend: false, hubId: HUB.id }), {
      arca_sync_run: () => ({
        snapshotCreated: false,
        pulled: 0,
        merges: 0,
        conflicts: 0,
        filesChanged: 0,
        pushed: 0,
        secretLosersSaved: 1,
        secretIgnored: 2,
        recoveredKept: 3,
        vaultSkipped: [{ path: "notas/link.md", reason: "symlink" }],
        vaultSkippedMore: 3,
        secretSkipped: [
          { path: "notes.txt", reason: "not accepted by this device" },
          { path: "GitHub.json", reason: "differs only by case from another file" },
          { path: "x.json", reason: "something new" },
        ],
      }),
    });
    try {
      await page.getByRole("button", { name: "Sync now", exact: true }).click();
      await page.getByText("Nothing new.").waitFor();
      await page.getByText(/Login files from other devices ignored: 2/).waitFor();
      await page.getByText(/Files left by an interrupted update: 3/).waitFor();
      await page.getByText(/Login conflicts kept as copies: 1/).waitFor();
      await page.getByText("notes.txt: this file is not a login this device syncs").waitFor();
      await page.getByText("GitHub.json: another file differs from it only by letter case").waitFor();
      await page.getByText("x.json: something new").waitFor();
      await page.getByText("4 vault file(s) left out of the backup:").waitFor();
      await page.getByText("... and 3 more file(s)").waitFor();
      await page.getByText("notas/link.md: symlink").waitFor();
      assert.deepEqual(errors, [], "the page raised no error");
    } finally {
      await context.close();
    }
  });

  test("a logins folder that is gone is warned about, in both languages, and nothing else changes", { timeout: TIMEOUT }, async () => {
    for (const [locale, button, warning] of [
      ["en-US", "Sync now", /The MCP logins folder is gone, or logins this computer had already synced are missing from it, so nothing is syncing.*This cycle sent, received and removed nothing on your other devices.*stop syncing MCP logins on this screen, use Sync now, and then sync the logins again.*disconnect that login and try again/],
      ["pt-BR", "Sincronizar agora", /A pasta dos logins MCP sumiu, ou faltam nela logins que este computador já tinha sincronizado, então nada está sincronizando.*Este ciclo não enviou, não recebeu e não removeu nada nos seus outros dispositivos.*pare de sincronizar os logins MCP nesta tela, use Sincronizar agora e depois sincronize os logins de novo.*desconecte esse login e tente de novo/],
    ]) {
      const { context, page, errors } = await openSync(() => ({ hasKey: true, on: true, pendingSend: false, hubId: HUB.id, loginsAccepted: true }), {
        arca_sync_run: () => ({ ...CLEAN_CYCLE, secretFolderMissing: true, cycleSkipped: true }),
      }, { locale });
      try {
        await page.getByRole("button", { name: button, exact: true }).click();
        await page.getByText(warning).waitFor();
        assert.equal(await page.getByText(/nothing was removed|nada foi removido|will be removed on all devices|serão removidos em todos os dispositivos/i).count(), 0, "the old promises are gone from the warning");
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    }
  });

  test("an emptied vault or logins folder is warned about, in both languages", { timeout: TIMEOUT }, async () => {
    for (const [locale, button, over, warning] of [
      ["en-US", "Sync now", { vaultEmptied: true }, /No file of the vault was accepted on this computer \(each one is gone or was left out.*so nothing is syncing\. This cycle sent, received and removed nothing on your other devices/],
      ["en-US", "Sync now", { secretEmptied: true }, /The MCP logins folder has no login left, so nothing is syncing\. This cycle sent, received and removed nothing on your other devices/],
      ["pt-BR", "Sincronizar agora", { vaultEmptied: true }, /Nenhum arquivo do cofre foi aceito neste computador \(cada um sumiu ou ficou de fora.*então nada está sincronizando\. Este ciclo não enviou, não recebeu e não removeu nada nos seus outros dispositivos/],
      ["pt-BR", "Sincronizar agora", { secretEmptied: true }, /A pasta dos logins MCP não tem mais nenhum login, então nada está sincronizando\. Este ciclo não enviou, não recebeu e não removeu nada nos seus outros dispositivos/],
    ]) {
      const { context, page, errors } = await openSync(() => ({ hasKey: true, on: true, pendingSend: false, hubId: HUB.id, loginsAccepted: true }), {
        // The real payload of an emptied class: since the cycle ends after the snapshot, `cycleSkipped` is always on with it.
        arca_sync_run: () => ({ ...CLEAN_CYCLE, ...over, cycleSkipped: true }),
      }, { locale });
      try {
        await page.getByRole("button", { name: button, exact: true }).click();
        await page.getByText(warning).waitFor();
        assert.equal(await page.getByText(/nothing was removed|nada foi removido/i).count(), 0, "the old promise is gone from the warning");
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    }
  });

  test("when the whole vault is left out, the list of left-out files comes before the 'no file was accepted' banner and its button", { timeout: TIMEOUT }, async () => {
    // The banner points to "the list above": the reason (a symlink, say) has to be read first, before the banner and the button.
    const { context, page, errors } = await openSync(() => ({ hasKey: true, on: true, pendingSend: false, hubId: HUB.id, loginsAccepted: true }), {
      arca_sync_run: () => ({ ...CLEAN_CYCLE, vaultEmptied: true, vaultSkipped: [{ path: "notas/link.md", reason: "symlink" }] }),
    });
    try {
      await page.getByRole("button", { name: "Sync now", exact: true }).click();
      const title = await page.getByText("1 vault file(s) left out of the backup:").elementHandle();
      const banner = await page.getByText(/No file of the vault was accepted on this computer/).elementHandle();
      const button = await page.getByRole("button", { name: "Remove the vault files on purpose", exact: true }).elementHandle();
      assert.ok(title && banner && button, "the list, the banner and the button are all on screen");
      const precedes = (a, b) => a.evaluate((x, y) => Boolean(x.compareDocumentPosition(y) & Node.DOCUMENT_POSITION_FOLLOWING), b);
      assert.equal(await precedes(title, banner), true, "the list comes before the banner");
      assert.equal(await precedes(title, button), true, "the list comes before the button");
      assert.deepEqual(errors, [], "the page raised no error");
    } finally {
      await context.close();
    }
  });

  test("when the vault is not emptied, the list of left-out files stays after the counts", { timeout: TIMEOUT }, async () => {
    // Control for the test above: the move only happens with `vaultEmptied`.
    const { context, page, errors } = await openSync(() => ({ hasKey: true, on: true, pendingSend: false, hubId: HUB.id, loginsAccepted: true }), {
      arca_sync_run: () => ({ ...CLEAN_CYCLE, recoveredKept: 3, vaultSkipped: [{ path: "notas/link.md", reason: "symlink" }] }),
    });
    try {
      await page.getByRole("button", { name: "Sync now", exact: true }).click();
      const count = await page.getByText(/Files left by an interrupted update: 3/).elementHandle();
      const title = await page.getByText("1 vault file(s) left out of the backup:").elementHandle();
      assert.ok(count && title, "the count and the list are both on screen");
      assert.equal(await count.evaluate((x, y) => Boolean(x.compareDocumentPosition(y) & Node.DOCUMENT_POSITION_FOLLOWING), title), true, "the count comes before the list");
      assert.deepEqual(errors, [], "the page raised no error");
    } finally {
      await context.close();
    }
  });

  test("emptying a class on purpose takes a second click, names what it removes, and sends only that class", { timeout: TIMEOUT }, async () => {
    for (const [locale, sync, labels] of [
      ["en-US", "Sync now", { vault: "Remove the vault files on purpose", logins: "Remove the logins on purpose", yes: "Yes, remove them", cancel: "Cancel", others: /on the other devices/ }],
      ["pt-BR", "Sincronizar agora", { vault: "Remover os arquivos do cofre de propósito", logins: "Remover os logins de propósito", yes: "Sim, remover", cancel: "Cancelar", others: /nos outros dispositivos/ }],
    ]) {
      let allowed = false;
      const { context, page, calls, errors } = await openSync(() => ({ hasKey: true, on: true, pendingSend: false, hubId: HUB.id, loginsAccepted: true }), {
        arca_sync_run: () => ({ ...CLEAN_CYCLE, vaultEmptied: true, secretEmptied: true }),
        arca_sync_allow_empty: ({ class: which }) => {
          allowed = true;
          return { ...CLEAN_CYCLE, snapshotCreated: true, pushed: 1, vaultEmptied: which !== "vault", secretEmptied: which !== "secret" };
        },
      }, { locale });
      try {
        await page.getByRole("button", { name: sync, exact: true }).click();
        // Before the cycle says anything is emptied there is nothing to confirm; once it does, one button per class.
        await page.getByRole("button", { name: labels.vault, exact: true }).waitFor();
        await page.getByRole("button", { name: labels.logins, exact: true }).waitFor();

        // The first click only asks, and says it reaches the other devices; nothing is sent.
        await page.getByRole("button", { name: labels.vault, exact: true }).click();
        await page.getByText(labels.others).waitFor();
        assert.equal(asked(calls, "arca_sync_allow_empty").length, 0, "one click does not remove anything");
        await page.getByRole("button", { name: labels.cancel, exact: true }).click();
        await page.getByRole("button", { name: labels.vault, exact: true }).waitFor();
        assert.equal(asked(calls, "arca_sync_allow_empty").length, 0, "cancelling sends nothing");

        // Confirming the vault sends only the vault, with the hub that is chosen; the logins are still warned about and still ask.
        await page.getByRole("button", { name: labels.vault, exact: true }).click();
        await page.getByRole("button", { name: labels.yes, exact: true }).click();
        await page.getByRole("button", { name: labels.logins, exact: true }).waitFor();
        assert.equal(allowed, true);
        assert.deepEqual(asked(calls, "arca_sync_allow_empty").map((c) => c.args), [{ hubId: HUB.id, class: "vault" }]);
        assert.equal(await page.getByRole("button", { name: labels.vault, exact: true }).count(), 0, "the vault was confirmed: no warning and no button");
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    }
  });

  test("a confirmed sync that fails shows the reason, not an error of the page",{ timeout: TIMEOUT }, async () => {
    const { context, page, calls, errors } = await openSync(() => ({ hasKey: true, on: true, pendingSend: false, hubId: HUB.id, loginsAccepted: true }), {
      arca_sync_run: () => ({ ...CLEAN_CYCLE, secretEmptied: true }),
      arca_sync_allow_empty: () => Promise.reject("the hub is not reachable"),
    });
    try {
      await page.getByRole("button", { name: "Sync now", exact: true }).click();
      await page.getByRole("button", { name: "Remove the logins on purpose", exact: true }).click();
      await page.getByRole("button", { name: "Yes, remove them", exact: true }).click();
      await page.getByText(/Sync failed: the hub is not reachable/).waitFor();
      assert.equal(asked(calls, "arca_sync_allow_empty").length, 1);
      assert.deepEqual(errors, [], "a refusal is shown, not raised");
    } finally {
      await context.close();
    }
  });

  describe("stopping the sync of the MCP logins", () => {
    const status = (accepted) => ({ hasKey: true, on: true, pendingSend: false, hubId: HUB.id, loginsAccepted: accepted });

    test("the button asks first, says what it does not do, and only the second click stops it; then the screen offers to accept again", { timeout: TIMEOUT }, async () => {
      let accepted = true;
      const { context, page, calls, errors } = await openSync(() => status(accepted), {
        arca_mode_revoke_logins: () => {
          accepted = false;
          return null;
        },
      });
      try {
        await page.getByText("MCP logins are being synced.").waitFor();
        await page.getByRole("button", { name: "Stop syncing MCP logins", exact: true }).click();
        await page.getByText(/Nothing is deleted/).waitFor();
        await page.getByText(/already on the hub and on your other devices stays there/).waitFor();
        assert.equal(asked(calls, "arca_mode_revoke_logins").length, 0, "one click does not stop it");

        await page.getByRole("button", { name: "Cancel", exact: true }).click();
        await page.getByRole("button", { name: "Stop syncing MCP logins", exact: true }).waitFor();
        assert.equal(asked(calls, "arca_mode_revoke_logins").length, 0, "cancelling stops nothing");

        await page.getByRole("button", { name: "Stop syncing MCP logins", exact: true }).click();
        await page.getByRole("button", { name: "Yes, stop syncing", exact: true }).click();
        await page.getByText("MCP logins are not being synced. They stay on this computer until you accept.").waitFor();
        await page.getByRole("button", { name: "Sync MCP logins", exact: true }).waitFor();
        assert.equal(asked(calls, "arca_mode_revoke_logins").length, 1);
        assert.equal(await page.getByRole("button", { name: "Stop syncing MCP logins", exact: true }).count(), 0, "once stopped there is nothing to stop");
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("with the logins not accepted there is no button to stop them (a guard: it also holds before the change)", { timeout: TIMEOUT }, async () => {
      const { context, page } = await openSync(() => status(false));
      try {
        await page.getByRole("button", { name: "Sync MCP logins", exact: true }).waitFor();
        assert.equal(await page.getByRole("button", { name: "Stop syncing MCP logins", exact: true }).count(), 0);
      } finally {
        await context.close();
      }
    });

    test("a refusal shows the reason, the logins stay accepted on the screen, and the page raises no error", { timeout: TIMEOUT }, async () => {
      const { context, page, errors } = await openSync(() => status(true), { arca_mode_revoke_logins: () => Promise.reject("this vault is not in arca mode") });
      try {
        await page.getByRole("button", { name: "Stop syncing MCP logins", exact: true }).click();
        await page.getByRole("button", { name: "Yes, stop syncing", exact: true }).click();
        await page.getByText(/Could not stop syncing the logins: this vault is not in arca mode/).waitFor();
        await page.getByText("MCP logins are being synced.").waitFor();
        assert.deepEqual(errors, [], "a refusal is shown, not raised");
      } finally {
        await context.close();
      }
    });

    test("the same in Portuguese", { timeout: TIMEOUT }, async () => {
      let accepted = true;
      const { context, page, calls, errors } = await openSync(() => status(accepted), { arca_mode_revoke_logins: () => { accepted = false; return null; } }, { locale: "pt-BR" });
      try {
        await page.getByRole("button", { name: "Parar de sincronizar logins MCP", exact: true }).click();
        await page.getByText(/Nada é apagado/).waitFor();
        await page.getByRole("button", { name: "Sim, parar", exact: true }).click();
        await page.getByRole("button", { name: "Sincronizar logins MCP", exact: true }).waitFor();
        assert.equal(asked(calls, "arca_mode_revoke_logins").length, 1);
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });
  });

  describe("the copies of the losers of conflicts", () => {
    const ON = () => ({ hasKey: true, on: true, pendingSend: false, hubId: HUB.id, loginsAccepted: true });
    const copy = (path, over = {}) => ({ id: `secret/${path}.conflito-dev-a-0011223344556677`, class: "secret", path, device: "dev-a", shaPrefix: "0011223344556677", edited: false, sizeBytes: 10, modifiedAtMs: Date.UTC(2026, 10, 12, 12, 0, 0), ...over });
    const row = (page, path) => page.getByRole("listitem").filter({ hasText: path });

    async function emit(page, calls, event) {
      let listener;
      for (let i = 0; i < 100 && !listener; i++) {
        listener = calls.find((c) => c.cmd === "plugin:event|listen" && c.args.event === event);
        if (!listener) await page.waitForTimeout(100);
      }
      assert.ok(listener, `the section listens to ${event}`);
      await page.evaluate(({ handler, event }) => window.__TAURI_INTERNALS__.runCallback(handler, { event, id: 1, payload: null }), { handler: listener.args.handler, event });
    }

    test("the copies are listed when the section opens, with name, device and size and never the text, in both languages", { timeout: TIMEOUT }, async () => {
      for (const [locale, title, hint, tail] of [
        ["en-US", "Conflict copies", /Deleting does not overwrite the disk/, /dev-a.*10 B/],
        ["pt-BR", "Cópias de conflito", /Apagar não sobrescreve o disco/, /dev-a.*10 B/],
      ]) {
        const { context, page, errors } = await openSync(ON, { arca_losers_list: () => [copy("github.json"), copy("slack.json")] }, { locale });
        try {
          await page.getByRole("heading", { name: title }).waitFor();
          await page.getByText(hint).waitFor();
          await row(page, "github.json").getByText(tail).waitFor();
          await row(page, "slack.json").waitFor();
          assert.deepEqual(errors, [], "the page raised no error");
        } finally {
          await context.close();
        }
      }
    });

    test("deleting one copy takes a second click that says it cannot be undone, and sends only that copy", { timeout: TIMEOUT }, async () => {
      let items = [copy("github.json"), copy("slack.json")];
      const { context, page, calls, errors } = await openSync(ON, {
        arca_losers_list: () => items,
        arca_losers_clear: ({ ids }) => {
          items = items.filter((i) => !ids.includes(i.id));
          return { removed: ids.length, skipped: [], keptTmp: 0 };
        },
      });
      try {
        await row(page, "slack.json").getByRole("button", { name: "Delete this copy", exact: true }).click();
        await page.getByText(/will be deleted and cannot be recovered from here/).waitFor();
        assert.equal(asked(calls, "arca_losers_clear").length, 0, "one click does not delete anything");

        await page.getByRole("button", { name: "Cancel", exact: true }).click();
        assert.equal(asked(calls, "arca_losers_clear").length, 0, "cancelling deletes nothing");

        await row(page, "slack.json").getByRole("button", { name: "Delete this copy", exact: true }).click();
        await page.getByRole("button", { name: "Yes, delete", exact: true }).click();
        await page.getByText("Deleted: 1.").waitFor();
        assert.deepEqual(asked(calls, "arca_losers_clear").map((c) => c.args), [{ ids: [copy("slack.json").id] }]);
        await row(page, "slack.json").waitFor({ state: "detached" });
        await row(page, "github.json").waitFor();
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("'delete all' asks first and sends every copy but the edited one", { timeout: TIMEOUT }, async () => {
      let items = [copy("github.json"), copy("notion.json", { edited: true }), copy("slack.json")];
      const { context, page, calls, errors } = await openSync(ON, {
        arca_losers_list: () => items,
        arca_losers_clear: ({ ids }) => {
          items = items.filter((i) => !ids.includes(i.id));
          return { removed: ids.length, skipped: [], keptTmp: 0 };
        },
      });
      try {
        await page.getByRole("button", { name: "Delete all copies", exact: true }).click();
        await page.getByText(/Every copy you did not edit will be deleted/).waitFor();
        assert.equal(asked(calls, "arca_losers_clear").length, 0, "one click does not delete anything");

        await page.getByRole("button", { name: "Yes, delete all", exact: true }).click();
        await page.getByText("Deleted: 2.").waitFor();
        assert.deepEqual(asked(calls, "arca_losers_clear").map((c) => c.args), [{ ids: [copy("github.json").id, copy("slack.json").id] }]);
        await row(page, "notion.json").waitFor();
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("a copy the person edited is marked, has no delete button, and a list of only edited ones offers no 'delete all'", { timeout: TIMEOUT }, async () => {
      const { context, page, errors } = await openSync(ON, { arca_losers_list: () => [copy("github.json", { edited: true })] });
      try {
        await row(page, "github.json").getByText("You edited this copy: it is kept").waitFor();
        assert.equal(await page.getByRole("button", { name: "Delete this copy", exact: true }).count(), 0);
        assert.equal(await page.getByRole("button", { name: "Delete all copies", exact: true }).count(), 0);
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("what stayed after deleting is told with its reason, and a work file that may hold a login is warned about", { timeout: TIMEOUT }, async () => {
      const { context, page, errors } = await openSync(ON, {
        arca_losers_list: () => [copy("github.json"), copy("slack.json")],
        arca_losers_clear: () => ({ removed: 1, skipped: [{ id: copy("slack.json").id, reason: "edited" }], keptTmp: 1, keptUnprotected: 0 }),
      });
      try {
        await page.getByRole("button", { name: "Delete all copies", exact: true }).click();
        await page.getByRole("button", { name: "Yes, delete all", exact: true }).click();
        await page.getByText("Deleted: 1.").waitFor();
        await page.getByText(/slack\.json.*you edited this copy, so it was kept/).waitFor();
        // P207 (1): the whole text, with the time and what happens after it. The first sentence alone is the same as before.
        await page.getByText(/was left in the conflicts folder\. To keep its content, copy it from there within the next 24 hours; after that Warden may delete it\./).waitFor();
        assert.equal(await page.getByText(/delete it yourself/).count(), 0, "the old advice (delete it yourself) is gone");
        assert.equal(await page.getByText(/could not be protected/).count(), 0, "a protected file does not get the text of an unprotected one");
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("a work file the Warden could not protect is told with no time promised, and a protected one beside it keeps its 24 hours", { timeout: TIMEOUT }, async () => {
      const { context, page, errors } = await openSync(ON, {
        arca_losers_list: () => [copy("github.json"), copy("slack.json")],
        arca_losers_clear: () => ({ removed: 0, skipped: [], keptTmp: 2, keptUnprotected: 1 }),
      });
      try {
        await page.getByRole("button", { name: "Delete all copies", exact: true }).click();
        await page.getByRole("button", { name: "Yes, delete all", exact: true }).click();
        await page.getByText(/and could not be protected: Warden may delete it at any moment\. To keep its content, copy it from there now\./).waitFor();
        await page.getByText(/within the next 24 hours; after that Warden may delete it\./).waitFor();
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("when no work file could be protected, the 24 hours are not promised at all", { timeout: TIMEOUT }, async () => {
      const { context, page, errors } = await openSync(ON, {
        arca_losers_list: () => [copy("github.json"), copy("slack.json")],
        arca_losers_clear: () => ({ removed: 0, skipped: [], keptTmp: 1, keptUnprotected: 1 }),
      });
      try {
        await page.getByRole("button", { name: "Delete all copies", exact: true }).click();
        await page.getByRole("button", { name: "Yes, delete all", exact: true }).click();
        await page.getByText(/and could not be protected: Warden may delete it at any moment/).waitFor();
        assert.equal(await page.getByText(/within the next 24 hours/).count(), 0, "no promise of time for a file that was not renewed");
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("a refused deletion shows the reason, in Portuguese too, and is not an error of the page", { timeout: TIMEOUT }, async () => {
      const { context, page, errors } = await openSync(ON, {
        arca_losers_list: () => [copy("github.json")],
        arca_losers_clear: () => Promise.reject("this vault is not in arca mode"),
      }, { locale: "pt-BR" });
      try {
        await row(page, "github.json").getByRole("button", { name: "Apagar esta cópia", exact: true }).click();
        await page.getByRole("button", { name: "Sim, apagar", exact: true }).click();
        await page.getByText(/Não foi possível apagar as cópias: this vault is not in arca mode/).waitFor();
        assert.deepEqual(errors, [], "a refusal is shown, not raised");
      } finally {
        await context.close();
      }
    });

    test("the list follows the loop: a copy saved by an automatic cycle shows up by itself", { timeout: TIMEOUT }, async () => {
      let items = [];
      const { context, page, calls, errors } = await openSync(ON, { arca_losers_list: () => items });
      try {
        await page.getByRole("button", { name: "Sync now", exact: true }).waitFor();
        assert.equal(await page.getByRole("heading", { name: "Conflict copies" }).count(), 0, "nothing to list: no section");

        items = [copy("github.json")];
        await emit(page, calls, "arca-loop-report");
        await row(page, "github.json").waitFor();
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("with the mode off there is no section of copies (a guard: it also holds before the change)", { timeout: TIMEOUT }, async () => {
      const off = await openSync(() => ({ hasKey: true, on: false, pendingSend: false }), { arca_losers_list: () => [copy("github.json")] });
      try {
        await off.page.getByRole("button", { name: "Turn on arca mode", exact: true }).waitFor();
        assert.equal(await off.page.getByRole("heading", { name: "Conflict copies" }).count(), 0);
      } finally {
        await off.context.close();
      }
    });
  });

  describe("the files the arca set aside after an interrupted update (.arca-kept-*)", () => {
    const ON = () => ({ hasKey: true, on: true, pendingSend: false, hubId: HUB.id, loginsAccepted: true });
    // What `arca_kept_list` answers: the class, the folder (relative to the class's folder), the size and the date; never the content.
    const kept = (folder, over = {}) => ({
      id: `vault/${folder ? `${folder}/` : ""}.arca-kept-0011223344556677`,
      class: "vault",
      folder,
      shaPrefix: "0011223344556677",
      edited: false,
      sizeBytes: 10,
      modifiedAtMs: 1_700_000_000_000,
      ...over,
    });
    const row = (page, text) => page.getByRole("listitem").filter({ hasText: text });

    async function emit(page, calls, event) {
      let listener;
      for (let i = 0; i < 100 && !listener; i++) {
        listener = calls.find((c) => c.cmd === "plugin:event|listen" && c.args.event === event);
        if (!listener) await page.waitForTimeout(100);
      }
      assert.ok(listener, `the section listens to ${event}`);
      await page.evaluate(({ handler, event }) => window.__TAURI_INTERNALS__.runCallback(handler, { event, id: 1, payload: null }), { handler: listener.args.handler, event });
    }

    test("the files are listed when the section opens, with folder, class and size and never the content, in both languages", { timeout: TIMEOUT }, async () => {
      for (const [locale, title, hint, vaultRow, rootRow] of [
        ["en-US", "Files set aside", /deleting does not overwrite the disk/, /notes\/old.*vault.*10 B/, /the folder itself.*MCP logins/],
        ["pt-BR", "Arquivos guardados", /apagar não sobrescreve o disco/, /notes\/old.*cofre.*10 B/, /a própria pasta.*logins MCP/],
      ]) {
        const { context, page, errors } = await openSync(ON, { arca_kept_list: () => [kept("notes/old"), kept("", { id: "secret/.arca-kept-8899aabbccddeeff", class: "secret" })] }, { locale });
        try {
          await page.getByRole("heading", { name: title }).waitFor();
          await page.getByText(hint).waitFor();
          await page.getByRole("listitem").filter({ hasText: vaultRow }).waitFor();
          await page.getByRole("listitem").filter({ hasText: rootRow }).waitFor();
          assert.equal(await page.getByText(/arca-kept/).count(), 0, "the file's own name (a hash) is not what the person reads");
          assert.deepEqual(errors, [], "the page raised no error");
        } finally {
          await context.close();
        }
      }
    });

    test("deleting a file takes a second click that says it cannot be undone, and sends only that file; there is no 'delete all'", { timeout: TIMEOUT }, async () => {
      let items = [kept("notes/old"), kept("drafts")];
      const { context, page, calls, errors } = await openSync(ON, {
        arca_kept_list: () => items,
        arca_kept_clear: ({ ids }) => {
          items = items.filter((i) => !ids.includes(i.id));
          return { removed: ids.length, skipped: [], keptTmp: 0 };
        },
      });
      try {
        await row(page, "notes/old").waitFor();
        assert.equal(await page.getByRole("button", { name: /delete all/i }).count(), 0, "one file at a time, by decision");

        await row(page, "drafts").getByRole("button", { name: "Delete this file", exact: true }).click();
        await page.getByText(/will be deleted and cannot be recovered from here/).waitFor();
        assert.equal(asked(calls, "arca_kept_clear").length, 0, "one click does not delete anything");

        await page.getByRole("button", { name: "Cancel", exact: true }).click();
        assert.equal(asked(calls, "arca_kept_clear").length, 0, "cancelling deletes nothing");

        await row(page, "drafts").getByRole("button", { name: "Delete this file", exact: true }).click();
        await page.getByRole("button", { name: "Yes, delete this file", exact: true }).click();
        await page.getByText("Files deleted: 1.").waitFor();
        assert.deepEqual(asked(calls, "arca_kept_clear").map((c) => c.args), [{ ids: [kept("drafts").id] }]);
        await row(page, "drafts").waitFor({ state: "detached" });
        await row(page, "notes/old").waitFor();
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("a file the person changed is marked and has no delete button", { timeout: TIMEOUT }, async () => {
      const { context, page, errors } = await openSync(ON, { arca_kept_list: () => [kept("notes", { edited: true })] });
      try {
        await row(page, "notes").getByText(/You changed this file: it is kept/).waitFor();
        assert.equal(await page.getByRole("button", { name: "Delete this file", exact: true }).count(), 0);
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("what stayed after deleting is told with its reason, and a work file that may hold the content is warned about", { timeout: TIMEOUT }, async () => {
      const { context, page, errors } = await openSync(ON, {
        arca_kept_list: () => [kept("notes")],
        arca_kept_clear: () => ({ removed: 0, skipped: [{ id: kept("notes").id, reason: "edited" }], keptTmp: 1 }),
      });
      try {
        await row(page, "notes").getByRole("button", { name: "Delete this file", exact: true }).click();
        await page.getByRole("button", { name: "Yes, delete this file", exact: true }).click();
        await page.getByText("Files deleted: 0.").waitFor();
        await page.getByText(/notes.*you changed this file, so it was kept/).waitFor();
        await page.getByText(/A temporary file that may still hold its content was left/).waitFor();
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("a refused deletion shows the reason, in Portuguese too, and is not an error of the page", { timeout: TIMEOUT }, async () => {
      const { context, page, errors } = await openSync(ON, {
        arca_kept_list: () => [kept("notes")],
        arca_kept_clear: () => Promise.reject("this vault is not in arca mode"),
      }, { locale: "pt-BR" });
      try {
        await row(page, "notes").getByRole("button", { name: "Apagar este arquivo", exact: true }).click();
        await page.getByRole("button", { name: "Sim, apagar este arquivo", exact: true }).click();
        await page.getByText(/Não foi possível apagar o arquivo: this vault is not in arca mode/).waitFor();
        assert.deepEqual(errors, [], "a refusal is shown, not raised");
      } finally {
        await context.close();
      }
    });

    test("the list follows the loop: a file set aside by an automatic cycle shows up by itself", { timeout: TIMEOUT }, async () => {
      let items = [];
      const { context, page, calls, errors } = await openSync(ON, { arca_kept_list: () => items });
      try {
        await page.getByRole("button", { name: "Sync now", exact: true }).waitFor();
        assert.equal(await page.getByRole("heading", { name: "Files set aside" }).count(), 0, "nothing to list: no section");

        items = [kept("notes")];
        await emit(page, calls, "arca-loop-report");
        await row(page, "notes").waitFor();
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("with the mode off there is no section of files set aside (a guard: it also holds before the change)", { timeout: TIMEOUT }, async () => {
      const off = await openSync(() => ({ hasKey: true, on: false, pendingSend: false }), { arca_kept_list: () => [kept("notes")] });
      try {
        await off.page.getByRole("button", { name: "Turn on arca mode", exact: true }).waitFor();
        assert.equal(await off.page.getByRole("heading", { name: "Files set aside" }).count(), 0);
      } finally {
        await off.context.close();
      }
    });
  });

  describe("what the automatic cycle says without a click", () => {
    const ON = () => ({ hasKey: true, on: true, pendingSend: false, hubId: HUB.id, loginsAccepted: true });
    const loopOf = (over, atMs = Date.now() + 60_000) => ({ atMs, report: CLEAN_CYCLE, error: null, stopped: false, ...over });

    /** Sends the event the backend emits after each round of the automatic loop (it carries nothing: the screen asks again). */
    async function loopEvent(page, calls) {
      let listener;
      for (let i = 0; i < 100 && !listener; i++) {
        listener = calls.find((c) => c.cmd === "plugin:event|listen" && c.args.event === "arca-loop-report");
        if (!listener) await page.waitForTimeout(100);
      }
      assert.ok(listener, "the section listens to arca-loop-report");
      await page.evaluate(({ handler }) => window.__TAURI_INTERNALS__.runCallback(handler, { event: "arca-loop-report", id: 1, payload: null }), { handler: listener.args.handler });
    }

    /** Sends the event the backend emits after each round of the integrity check (it carries nothing: the screen asks again). */
    async function verifyEvent(page, calls) {
      let listener;
      for (let i = 0; i < 100 && !listener; i++) {
        listener = calls.find((c) => c.cmd === "plugin:event|listen" && c.args.event === "arca-verify-report");
        if (!listener) await page.waitForTimeout(100);
      }
      assert.ok(listener, "the section listens to arca-verify-report");
      await page.evaluate(({ handler }) => window.__TAURI_INTERNALS__.runCallback(handler, { event: "arca-verify-report", id: 1, payload: null }), { handler: listener.args.handler });
    }

    test("a warning the automatic cycle left is there when the section opens, in both languages, with no click", { timeout: TIMEOUT }, async () => {
      for (const [locale, warning] of [
        ["en-US", /The MCP logins folder is gone/],
        ["pt-BR", /A pasta dos logins MCP sumiu/],
      ]) {
        const { context, page, errors } = await openSync(ON, { arca_loop_last: () => loopOf({ report: { ...CLEAN_CYCLE, secretFolderMissing: true, cycleSkipped: true } }) }, { locale });
        try {
          await page.getByText(warning).waitFor();
          assert.deepEqual(errors, [], "the page raised no error");
        } finally {
          await context.close();
        }
      }
    });

    test("a warning that arrives while the section is open appears by itself, and a clean cycle after it takes it away", { timeout: TIMEOUT }, async () => {
      let current = null;
      const { context, page, calls, errors } = await openSync(ON, { arca_loop_last: () => current });
      try {
        await page.getByRole("button", { name: "Sync now", exact: true }).waitFor();
        assert.equal(await page.getByText(/No file of the vault was accepted/).count(), 0);

        current = loopOf({ report: { ...CLEAN_CYCLE, vaultEmptied: true } });
        await loopEvent(page, calls);
        await page.getByText(/No file of the vault was accepted on this computer/).waitFor();
        // The same button as after "Sync now": it asks first and sends nothing.
        await page.getByRole("button", { name: "Remove the vault files on purpose", exact: true }).waitFor();

        current = loopOf({}, Date.now() + 120_000);
        await loopEvent(page, calls);
        await page.getByText(/No file of the vault was accepted/).waitFor({ state: "detached" });
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("a vault file the automatic cycle left out is listed by itself, and a clean cycle after it takes the list away", { timeout: TIMEOUT }, async () => {
      // P200: the cycle has no other warning, so the list used to be dropped by `loopView` (`hasNotice` did not look at `vaultSkipped`).
      let current = null;
      const { context, page, calls, errors } = await openSync(ON, { arca_loop_last: () => current });
      try {
        await page.getByRole("button", { name: "Sync now", exact: true }).waitFor();
        assert.equal(await page.getByText("1 vault file(s) left out of the backup:").count(), 0, "the premise: nothing is listed before the cycle");

        current = loopOf({ report: { ...CLEAN_CYCLE, vaultSkipped: [{ path: "notas/link.md", reason: "symlink" }] } });
        await loopEvent(page, calls);
        await page.getByText("1 vault file(s) left out of the backup:").waitFor();
        await page.getByText("notas/link.md: symlink").waitFor();

        current = loopOf({}, Date.now() + 120_000);
        await loopEvent(page, calls);
        await page.getByText("1 vault file(s) left out of the backup:").waitFor({ state: "detached" });
        await page.getByRole("button", { name: "Sync now", exact: true }).waitFor(); // the section is still alive, not unmounted
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("a loop the hub stopped says so, with how to start it again, and a hub that was only down says it failed", { timeout: TIMEOUT }, async () => {
      let current = loopOf({ report: null, error: { kind: "authRejected", message: "401 from the hub" }, stopped: true });
      const { context, page, calls, errors } = await openSync(ON, { arca_loop_last: () => current });
      try {
        await page.getByText(/Automatic sync stopped: the hub does not accept this device\. Sign in to it again and press Sync now\. Detail: 401 from the hub/).waitFor();

        current = loopOf({ report: null, error: { kind: "other", message: "connection refused" } });
        await loopEvent(page, calls);
        await page.getByText("The last automatic sync failed: connection refused").waitFor();
        assert.equal(await page.getByText(/Automatic sync stopped/).count(), 0, "a hub that is down is not a stop");
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("the stop is told in Portuguese too", { timeout: TIMEOUT }, async () => {
      const { context, page, errors } = await openSync(ON, { arca_loop_last: () => loopOf({ report: null, error: { kind: "authRejected", message: "401" }, stopped: true }) }, { locale: "pt-BR" });
      try {
        await page.getByText(/Sync automático parado: o hub não aceita este dispositivo\. Entre de novo no hub e use Sincronizar agora\. Detalhe: 401/).waitFor();
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("a stop the integrity check put on the loop shows the check's refusal, not the old cycle's", { timeout: TIMEOUT }, async () => {
      // P212 (5): after a manual sync lifts an old refusal, the last cycle still keeps that refusal. A later refusal of the integrity
      // check stops the loop again, and the screen must show the rejection that stopped it now (the backend's `LoopStatus` already
      // carries the check's detail; the verify event has to make the section ask the loop again).
      let state = "stopped";
      const oldStop = loopOf({ report: null, error: { kind: "authRejected", message: "401 from the old cycle" }, stopped: true }, Date.now() - 60_000);
      const lifted = loopOf({ report: null, error: null, stopped: false }, Date.now() - 60_000);
      const checkStop = loopOf({ report: null, error: { kind: "authRejected", message: "401 from the check" }, stopped: true }, Date.now() - 60_000);
      const { context, page, calls, errors } = await openSync(ON, {
        arca_loop_last: () => (state === "stopped" ? oldStop : state === "lifted" ? lifted : checkStop),
        arca_sync_run: () => {
          state = "lifted";
          return CLEAN_CYCLE;
        },
        arca_verify_last: () =>
          state === "check" ? { atMs: Date.now() - 1000, clean: false, counts: null, error: { kind: "authRejected", message: "401 from the check" }, stopped: true } : null,
      });
      try {
        await page.getByText(/Automatic sync stopped: the hub does not accept this device\. Sign in to it again and press Sync now\. Detail: 401 from the old cycle/).waitFor();
        await page.getByRole("button", { name: "Sync now", exact: true }).click();
        await page.getByText("Nothing new.").waitFor();
        await page.getByText(/Automatic sync stopped/).waitFor({ state: "detached", timeout: 5000 });

        state = "check";
        await verifyEvent(page, calls);
        await page.getByText(/Automatic sync stopped: the hub does not accept this device\. Sign in to it again and press Sync now\. Detail: 401 from the check/).waitFor({ timeout: 5000 });
        assert.equal(await page.getByText(/401 from the old cycle/).count(), 0, "the old cycle's rejection is not the detail of the new stop");
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("a refused first check shows the stop and no 'not checked yet' line", { timeout: TIMEOUT }, async () => {
      // P212 (10): a round refused before any finished round leaves `atMs: 0`; the stop banner says why, and the integrity line must
      // not claim the copy "has not been checked yet" nor that it is checked every 6 hours while the loop is stopped. The screen
      // starts with a finished round (so the line is there and its disappearance is what marks the state update) and then answers
      // the next round with the refusal before any finished one.
      const stopped = loopOf({ report: null, error: { kind: "authRejected", message: "401 from the check" }, stopped: true }, Date.now() - 60_000);
      const finished = { atMs: Date.now() - 60_000, clean: true, counts: { manifestsOk: 1, rejected: 0, referencedBlobs: 1, missing: 0, damaged: 0, sampled: 1 }, error: null, stopped: false };
      const refused = { atMs: 0, clean: false, counts: null, error: { kind: "authRejected", message: "401 from the check" }, stopped: true };
      let verify = finished;
      const { context, page, calls, errors } = await openSync(ON, {
        arca_loop_last: () => stopped,
        arca_verify_last: () => verify,
      });
      try {
        await page.getByText(/Copy on the hub checked on .*: all good\./).waitFor();
        await page.getByText(/Automatic sync stopped: the hub does not accept this device\. Sign in to it again and press Sync now\. Detail: 401 from the check/).waitFor();
        verify = refused;
        await verifyEvent(page, calls);
        await page.getByText(/Copy on the hub checked on /).waitFor({ state: "detached", timeout: 5000 });
        assert.equal(await page.getByText(/has not been checked yet/).count(), 0, "the stop already says what happened: no 'not checked yet' line");
        await page.getByText(/Automatic sync stopped: the hub does not accept this device\. Sign in to it again and press Sync now\. Detail: 401 from the check/).waitFor();
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("a manual sync that never reached the hub (a class is emptied) says so in red and does not hide the stop of the loop", { timeout: TIMEOUT }, async () => {
      // P210: `Ok` from a skipped cycle proves nothing about the hub. The loop is stopped because the hub refused this device; a manual
      // sync that ends before the hub must not read as a success nor take the "Automatic sync stopped" warning off the screen.
      for (const [locale, button, sentence, stopped] of [
        ["en-US", "Sync now", "This cycle did not run: nothing is syncing (see the warning below).", /Automatic sync stopped/],
        ["pt-BR", "Sincronizar agora", "Este ciclo não rodou: nada está sincronizando (veja o aviso abaixo).", /Sync automático parado/],
      ]) {
        // The loop's last word is OLDER than the click: the stop must show from the loop's state, not from which result is newer.
        const stoppedLoop = loopOf({ report: null, error: { kind: "authRejected", message: "401 from the hub" }, stopped: true }, Date.now() - 60_000);
        const { context, page, errors } = await openSync(ON, {
          arca_loop_last: () => stoppedLoop,
          arca_sync_run: () => ({ ...CLEAN_CYCLE, cycleSkipped: true, vaultEmptied: true }),
        }, { locale });
        try {
          await page.getByText(stopped).waitFor();
          await page.getByRole("button", { name: button, exact: true }).click();
          const banner = page.getByText(sentence, { exact: true });
          await banner.waitFor();
          assert.match(await banner.getAttribute("class"), /settings-error-banner/, "not green: nothing was synced");
          assert.equal(await page.getByText(/Nothing new\.|Nada de novo\./).count(), 0, "it is not a 'nothing new' success");
          await page.getByText(stopped).waitFor(); // the stop is still on the screen
          // The red line points to "the warning below": the emptied warning comes after it, and the stop of the loop after both (order, not adjacency).
          const handles = [await banner.elementHandle(), await page.getByText(/No file of the vault was accepted|Nenhum arquivo do cofre foi aceito/).elementHandle(), await page.getByText(stopped).elementHandle()];
          assert.ok(handles.every(Boolean), "the red line, the emptied warning and the stop are all on screen");
          const precedes = (a, b) => a.evaluate((x, y) => Boolean(x.compareDocumentPosition(y) & Node.DOCUMENT_POSITION_FOLLOWING), b);
          assert.equal(await precedes(handles[0], handles[1]), true, "the emptied warning comes below the red line");
          assert.equal(await precedes(handles[1], handles[2]), true, "the stop of the loop comes after the emptied warning");
          assert.deepEqual(errors, [], "the page raised no error");
        } finally {
          await context.close();
        }
      }
    });

    test("a manual sync that reached the hub takes the stop of the loop off the screen at once, even when asking the loop again fails", { timeout: TIMEOUT }, async () => {
      // P210 review I-a: the backend lifts the stop (`resume_arca`), but the answer to "what did the loop do last?" comes later and is
      // best effort. The screen must not keep telling the person to "press Sync now" after they did, and must not wait for that answer.
      // LIMIT (review I-2): the real `arca_loop_last` cannot fail with an error (it only rejects by a panic or the IPC), so the mock that
      // throws models a state the harness invents: this proves the optimistic update, not a case of the product.
      let synced = false;
      const stoppedLoop = loopOf({ report: null, error: { kind: "authRejected", message: "401 from the hub" }, stopped: true }, Date.now() - 60_000);
      const { context, page, errors } = await openSync(ON, {
        arca_loop_last: () => {
          if (synced) throw new Error("the question failed");
          return stoppedLoop;
        },
        arca_sync_run: () => {
          synced = true;
          return CLEAN_CYCLE;
        },
      });
      try {
        await page.getByText(/Automatic sync stopped/).waitFor();
        await page.getByRole("button", { name: "Sync now", exact: true }).click();
        await page.getByText("Nothing new.").waitFor();
        await page.waitForTimeout(300); // the failed question has come back by now: it must not bring the stop back
        assert.equal(await page.getByText(/Automatic sync stopped/).count(), 0, "the stop is gone");
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    // P212 (9): two questions about the loop can be in flight; a slower answer from before a manual sync must not bring the stop back.
    test("a stale loop answer does not bring the stop back after a manual sync lifted it", { timeout: TIMEOUT }, async () => {
      const stoppedLoop = loopOf({ report: null, error: { kind: "authRejected", message: "401 from the hub" }, stopped: true }, Date.now() - 60_000);
      const runningLoop = loopOf({ report: { ...CLEAN_CYCLE, secretFolderMissing: true, cycleSkipped: true }, error: null, stopped: false });
      let asks = 0;
      let held = null;
      const { context, page, calls, errors } = await openSync(ON, {
        arca_loop_last: () => {
          asks += 1;
          if (asks === 1) return stoppedLoop;
          if (asks === 2) {
            held = deferred();
            return held.promise;
          }
          return runningLoop;
        },
        arca_sync_run: () => CLEAN_CYCLE,
      });
      try {
        await page.getByText(/Automatic sync stopped: the hub does not accept this device/).waitFor();

        // A question about the loop is still waiting...
        await loopEvent(page, calls);
        for (let wait = 0; wait < 50 && held === null; wait++) await page.waitForTimeout(100);
        assert.ok(held, "the premise: an older question about the loop is still in flight");

        // ...when a manual sync that reaches the hub lifts the stop, and the question asked after it answers with its warning.
        await page.getByRole("button", { name: "Sync now", exact: true }).click();
        await page.getByText("Nothing new.").waitFor();
        const warning = page.getByText(/The MCP logins folder is gone/);
        await warning.waitFor();
        await page.getByText(/Automatic sync stopped/).waitFor({ state: "detached", timeout: 5000 });
        assert.equal(asks >= 3, true, "the premise: the newer question about the loop was asked");

        held.resolve(stoppedLoop);
        await page.waitForTimeout(500);
        assert.equal(await page.getByText(/Automatic sync stopped/).count(), 0, "the older answer does not bring the stop back");
        assert.equal(await warning.count(), 1, "the newer answer stays on the screen");
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        held?.resolve(stoppedLoop);
        await context.close();
      }
    });

    test("a manual sync that never reached the hub does not take the stop of the loop off the screen, even when asking the loop again fails", { timeout: TIMEOUT }, async () => {
      // P210 review I-1: the twin of the test above. The optimistic lift of the stop is only for a sync that reached the hub; without
      // that guard a skipped cycle would hide the stop until the answer of the loop comes back (and for good if it never does).
      let synced = false;
      const stoppedLoop = loopOf({ report: null, error: { kind: "authRejected", message: "401 from the hub" }, stopped: true }, Date.now() - 60_000);
      const { context, page, errors } = await openSync(ON, {
        arca_loop_last: () => {
          if (synced) throw new Error("the question failed");
          return stoppedLoop;
        },
        arca_sync_run: () => {
          synced = true;
          return { ...CLEAN_CYCLE, cycleSkipped: true, vaultEmptied: true };
        },
      });
      try {
        await page.getByText(/Automatic sync stopped/).waitFor();
        await page.getByRole("button", { name: "Sync now", exact: true }).click();
        await page.getByText("This cycle did not run: nothing is syncing (see the warning below).", { exact: true }).waitFor();
        await page.waitForTimeout(300); // the failed question has come back by now: the stop must still be there
        assert.equal(await page.getByText(/Automatic sync stopped/).count(), 1, "the stop is still on the screen, once");
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("an old failure of the loop that is not a stop does not come back under a manual sync that never reached the hub", { timeout: TIMEOUT }, async () => {
      // P210 review I-b: the integrity check can stop the loop while the last cycle's error is a plain failure; only the refusal is shown as a stop.
      const stoppedByTheCheck = loopOf({ report: null, error: { kind: "other", message: "connection refused" }, stopped: true }, Date.now() - 60_000);
      const { context, page, errors } = await openSync(ON, {
        arca_loop_last: () => stoppedByTheCheck,
        arca_sync_run: () => ({ ...CLEAN_CYCLE, cycleSkipped: true, vaultEmptied: true }),
      });
      try {
        // Premise: before the click this old failure is the newest word on the screen (the loop's cycle is newer than manualAt = 0).
        await page.getByText("The last automatic sync failed: connection refused").waitFor();
        await page.getByRole("button", { name: "Sync now", exact: true }).click();
        await page.getByText("This cycle did not run: nothing is syncing (see the warning below).", { exact: true }).waitFor();
        await page.waitForTimeout(300);
        assert.equal(await page.getByText(/The last automatic sync failed/).count(), 0, "an old plain failure is not shown as if it were new");
        assert.equal(await page.getByText(/Automatic sync stopped/).count(), 0, "and it is not a refusal either");
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("a manual sync that never reached the hub keeps its warning and its button under the red line, with a clean automatic cycle older than the click", { timeout: TIMEOUT }, async () => {
      // P210 review C1: the red line says "see the warning below"; the click is the newest word, so the clean cycle before it must not hide the warning.
      for (const [locale, button, sentence, warning, remove] of [
        ["en-US", "Sync now", "This cycle did not run: nothing is syncing (see the warning below).", /No file of the vault was accepted on this computer/, "Remove the vault files on purpose"],
        ["pt-BR", "Sincronizar agora", "Este ciclo não rodou: nada está sincronizando (veja o aviso abaixo).", /Nenhum arquivo do cofre foi aceito neste computador/, "Remover os arquivos do cofre de propósito"],
      ]) {
        const cleanLoop = loopOf({}, Date.now() - 60_000); // the loop's last cycle was clean and ran a minute BEFORE the click
        const { context, page, errors } = await openSync(ON, {
          arca_loop_last: () => cleanLoop,
          arca_sync_run: () => ({ ...CLEAN_CYCLE, cycleSkipped: true, vaultEmptied: true }),
        }, { locale });
        try {
          await page.getByRole("button", { name: button, exact: true }).click();
          const banner = await page.getByText(sentence, { exact: true }).elementHandle();
          const notice = await page.getByText(warning).elementHandle();
          const removeButton = await page.getByRole("button", { name: remove, exact: true }).elementHandle();
          assert.ok(banner && notice && removeButton, "the red line, the warning and the button are all on screen");
          const precedes = (a, b) => a.evaluate((x, y) => Boolean(x.compareDocumentPosition(y) & Node.DOCUMENT_POSITION_FOLLOWING), b);
          assert.equal(await precedes(banner, notice), true, "the warning comes below the red line");
          assert.equal(await precedes(banner, removeButton), true, "the button comes below the red line");
          assert.deepEqual(errors, [], "the page raised no error");
        } finally {
          await context.close();
        }
      }
    });

    test("a manual sync made after the automatic cycle is not overwritten by that older cycle", { timeout: TIMEOUT }, async () => {
      // The automatic cycle ran a minute ago and warned; the person synced by hand afterwards and nothing is wrong any more.
      const oldWarning = loopOf({ report: { ...CLEAN_CYCLE, secretFolderMissing: true, cycleSkipped: true } }, Date.now() - 60_000);
      const { context, page, calls, errors } = await openSync(ON, { arca_loop_last: () => oldWarning, arca_sync_run: () => CLEAN_CYCLE });
      try {
        await page.getByText(/The MCP logins folder is gone/).waitFor();
        await page.getByRole("button", { name: "Sync now", exact: true }).click();
        await page.getByText("Nothing new.").waitFor();
        await page.getByText(/The MCP logins folder is gone/).waitFor({ state: "detached" });

        // The loop reports again, still with that same old cycle: it must not bring the warning back over the newer manual result.
        await loopEvent(page, calls);
        await page.waitForTimeout(500);
        assert.equal(await page.getByText(/The MCP logins folder is gone/).count(), 0);
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("a section whose mode is off shows nothing of the automatic cycle (a guard: it also holds before the change)", { timeout: TIMEOUT }, async () => {
      const { context, page } = await openSync(() => ({ hasKey: true, on: false, pendingSend: false }), { arca_loop_last: () => loopOf({ report: { ...CLEAN_CYCLE, vaultEmptied: true } }) });
      try {
        await page.getByRole("button", { name: "Turn on arca mode", exact: true }).waitFor();
        assert.equal(await page.getByText(/No file of the vault was accepted/).count(), 0, "nothing automatic runs before the mode is on");
      } finally {
        await context.close();
      }
    });
  });

  test("a cycle with nothing new says so, and a refused one shows the reason", { timeout: TIMEOUT }, async () => {
    // A function, so a refusal is only made when the backend is asked (a rejected promise made earlier, with nobody waiting, is an error).
    let answer = () => CLEAN_CYCLE;
    const { context, page, errors } = await openSync(() => ({ hasKey: true, on: true, pendingSend: false, hubId: HUB.id }), { arca_sync_run: () => answer() });
    try {
      await page.getByRole("button", { name: "Sync now", exact: true }).click();
      await page.getByText("Nothing new.").waitFor();

      answer = () => Promise.reject("not signed in to 'Home hub' yet: sign in to this hub first");
      await page.getByRole("button", { name: "Sync now", exact: true }).click();
      await page.getByText(/Sync failed: not signed in to 'Home hub' yet/).waitFor();
      assert.deepEqual(errors, [], "a refusal is shown, not raised");
    } finally {
      await context.close();
    }
  });

  test("with no hub saved it says to save one and the button stays off", { timeout: TIMEOUT }, async () => {
    const { context, page, errors } = await openSync(() => ({ hasKey: true, on: true, pendingSend: false }), {}, { hubs: [] });
    try {
      await page.getByText("Save a hub and sign in to it first").last().waitFor();
      assert.equal(await page.getByRole("button", { name: "Sync now" }).isDisabled(), true);
      assert.deepEqual(errors, [], "the page raised no error");
    } finally {
      await context.close();
    }
  });

  test("with the mode on and no hub chosen the selector starts empty, the sync button stays off, and choosing one records it", { timeout: TIMEOUT }, async () => {
    let current = { hasKey: true, on: true, pendingSend: false, hubId: null };
    const { context, page, calls, errors } = await openSync(() => current, {
      arca_mode_set_hub: ({ hubId }) => {
        current = { ...current, hubId };
        return null;
      },
    }, { hubs: [HUB, WORK] });
    try {
      const select = page.getByLabel("Hub for automatic sync");
      assert.equal(await select.inputValue(), "", "no hub is chosen for the person");
      assert.equal(await page.getByText("Choose a hub").count() > 0, true);
      assert.equal(await page.getByRole("button", { name: "Sync now" }).isDisabled(), true);
      assert.equal(await page.getByText(/Automatic sync uses/).count(), 0);
      await snap(page, "desktop-arca-mode-no-hub", { focus: heading(page), top: true });

      await select.selectOption(WORK.id);
      await page.getByText("Automatic sync uses Work hub.").waitFor();
      assert.deepEqual(asked(calls, "arca_mode_set_hub").map((c) => c.args.hubId), [WORK.id]);
      assert.equal(await select.inputValue(), WORK.id);
      assert.equal(await page.getByRole("button", { name: "Sync now" }).isDisabled(), false);
      assert.deepEqual(errors, [], "the page raised no error");
    } finally {
      await context.close();
    }
  });

  test("a hub already recorded is the one the selector opens on", { timeout: TIMEOUT }, async () => {
    const { context, page, calls, errors } = await openSync(() => ({ hasKey: true, on: true, pendingSend: false, hubId: WORK.id }), {}, { hubs: [HUB, WORK] });
    try {
      await page.getByText("Automatic sync uses Work hub.").waitFor();
      assert.equal(await page.getByLabel("Hub for automatic sync").inputValue(), WORK.id, "not the first of the list");
      assert.equal(asked(calls, "arca_mode_set_hub").length, 0, "opening the screen records nothing");
      assert.deepEqual(errors, [], "the page raised no error");
    } finally {
      await context.close();
    }
  });

  test("a recorded hub that was removed is flagged, the selector is empty, and the file is left alone", { timeout: TIMEOUT }, async () => {
    const { context, page, calls, errors } = await openSync(() => ({ hasKey: true, on: true, pendingSend: false, hubId: "hub-gone" }), {}, { hubs: [HUB, WORK] });
    try {
      await page.getByText(/The hub saved for automatic sync was removed/).waitFor();
      assert.equal(await page.getByLabel("Hub for automatic sync").inputValue(), "");
      assert.equal(await page.getByRole("button", { name: "Sync now" }).isDisabled(), true);
      assert.equal(asked(calls, "arca_mode_set_hub").length, 0, "nothing is written until the person chooses");
      assert.deepEqual(errors, [], "the page raised no error");
    } finally {
      await context.close();
    }
  });

  test("when recording the hub is refused the reason is shown and the selector goes back to what is recorded", { timeout: TIMEOUT }, async () => {
    const { context, page, errors } = await openSync(() => ({ hasKey: true, on: true, pendingSend: false, hubId: HUB.id }), {
      arca_mode_set_hub: () => Promise.reject("there is no saved hub 'hub-2' (it may have been removed)"),
    }, { hubs: [HUB, WORK] });
    try {
      await page.getByLabel("Hub for automatic sync").selectOption(WORK.id);
      await page.getByText(/Could not choose the hub: there is no saved hub/).waitFor();
      assert.equal(await page.getByLabel("Hub for automatic sync").inputValue(), HUB.id);
      await page.getByText("Automatic sync uses Home hub.").waitFor();
      assert.deepEqual(errors, [], "a refusal is shown, not raised");
    } finally {
      await context.close();
    }
  });

  test("in Portuguese the section reads in Portuguese", { timeout: TIMEOUT }, async () => {
    const { context, page, errors } = await openSync(() => ({ hasKey: true, on: false, pendingSend: false }), {}, { locale: "pt-BR" });
    try {
      await page.getByRole("button", { name: "Ligar o modo arca", exact: true }).waitFor();
      await snap(page, "desktop-pt-arca-mode", { focus: heading(page, "Modo arca"), top: true });
      assert.deepEqual(errors, [], "the page raised no error");
    } finally {
      await context.close();
    }
  });

  describe("the newer key epochs that stop the vault (arca ADR 0018)", () => {
    const ON = () => ({ hasKey: true, on: true, pendingSend: false, hubId: HUB.id, loginsAccepted: true });
    const epoch = (n, hex) => ({ epoch: n, id: `manifest/${hex.padEnd(64, "0")}` });
    const REAL = epoch(1, "ab12cd34ef56");
    const FORGED = epoch(1, "99aa88bb77cc");

    test("with epochs pending, the screen says why syncing stopped and lists each one, in both languages", { timeout: TIMEOUT }, async () => {
      for (const [locale, title, hint, button] of [
        ["en-US", "Newer key found", /Syncing is stopped until you decide/, "Acknowledge and keep syncing"],
        ["pt-BR", "Chave mais nova encontrada", /A sincronização está parada até você decidir/, "Reconhecer e continuar sincronizando"],
      ]) {
        const { context, page, errors } = await openSync(ON, { arca_epochs_pending: () => [REAL, FORGED] }, { locale });
        try {
          await page.getByRole("heading", { name: title }).waitFor();
          await page.getByText(hint).waitFor();
          await page.getByRole("listitem").filter({ hasText: "ab12cd34ef56" }).filter({ hasText: /1/ }).waitFor();
          await page.getByRole("listitem").filter({ hasText: "99aa88bb77cc" }).waitFor();
          await page.getByRole("button", { name: button, exact: true }).waitFor();
          assert.deepEqual(errors, [], "the page raised no error");
        } finally {
          await context.close();
        }
      }
    });

    test("with nothing pending there is no block, and with the mode off the backend is not even asked", { timeout: TIMEOUT }, async () => {
      const healthy = await openSync(ON, { arca_epochs_pending: () => [] });
      try {
        await healthy.page.getByRole("button", { name: "Sync now", exact: true }).waitFor();
        assert.equal(await healthy.page.getByRole("heading", { name: "Newer key found" }).count(), 0);
        assert.deepEqual(healthy.errors, [], "the page raised no error");
      } finally {
        await healthy.context.close();
      }
      const off = await openSync(() => ({ hasKey: true, on: false, pendingSend: false }), { arca_epochs_pending: () => [REAL] });
      try {
        await off.page.getByRole("button", { name: "Turn on arca mode", exact: true }).waitFor();
        assert.equal(await off.page.getByRole("heading", { name: "Newer key found" }).count(), 0);
        assert.equal(asked(off.calls, "arca_epochs_pending").length, 0, "mode off: nothing to ask");
      } finally {
        await off.context.close();
      }
    });

    test("acknowledging takes a second click and sends exactly the pairs that were shown", { timeout: TIMEOUT }, async () => {
      let items = [REAL, FORGED];
      const { context, page, calls, errors } = await openSync(ON, {
        arca_epochs_pending: () => items,
        arca_epochs_acknowledge: () => {
          items = [];
        },
      });
      try {
        await page.getByRole("button", { name: "Acknowledge and keep syncing", exact: true }).click();
        await page.getByText(/Nothing is deleted/).waitFor();
        assert.equal(asked(calls, "arca_epochs_acknowledge").length, 0, "one click acknowledges nothing");

        await page.getByRole("button", { name: "Cancel", exact: true }).click();
        assert.equal(asked(calls, "arca_epochs_acknowledge").length, 0, "cancelling acknowledges nothing");

        await page.getByRole("button", { name: "Acknowledge and keep syncing", exact: true }).click();
        await page.getByRole("button", { name: "Yes, acknowledge", exact: true }).click();
        await page.getByText("Acknowledged. Syncing can go on.").waitFor();
        assert.deepEqual(asked(calls, "arca_epochs_acknowledge").map((c) => c.args), [{ seen: [REAL, FORGED] }]);
        await page.getByRole("heading", { name: "Newer key found" }).waitFor({ state: "detached" });
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("a refusal from the backend is shown and the epochs stay listed", { timeout: TIMEOUT }, async () => {
      const { context, page, errors } = await openSync(ON, {
        arca_epochs_pending: () => [REAL],
        arca_epochs_acknowledge: () => Promise.reject("this vault is not in arca mode: turn it on first"),
      });
      try {
        await page.getByRole("button", { name: "Acknowledge and keep syncing", exact: true }).click();
        await page.getByRole("button", { name: "Yes, acknowledge", exact: true }).click();
        await page.getByText(/Could not acknowledge: this vault is not in arca mode/).waitFor();
        await page.getByRole("heading", { name: "Newer key found" }).waitFor();
        assert.deepEqual(errors, [], "a refusal is shown, not raised");
      } finally {
        await context.close();
      }
    });
  });

  // P-49: the key rotation for "I lost a device". The key waits in the backend; the screen shows the phrase once and sends back only
  // the words typed, the statement about the token, and (after the rotation) a normal sync with the chosen hub.
  describe("changing the key after a lost device", () => {
    const ON = () => ({ hasKey: true, on: true, pendingSend: false, hubId: HUB.id, loginsAccepted: true });
    const WORDS = Array.from({ length: 24 }, (_, i) => `word${String(i + 1).padStart(2, "0")}`);
    const START = { phrase: WORDS, positions: [2, 9, 17] };

    async function startRotation(page) {
      await page.getByRole("button", { name: "Change the key…", exact: true }).click();
      await page.getByRole("heading", { name: "Write these 24 words down now" }).waitFor();
    }

    async function fillAsked(page) {
      for (const position of START.positions) await page.getByLabel(`Word ${position}`, { exact: true }).fill(WORDS[position - 1]);
    }

    test("a rotation whose sync never reached the hub does not say the key was sent", { timeout: TIMEOUT }, async () => {
      // P210: the new epoch leaves only through a normal cycle; a cycle that ended early (a class is emptied) sent nothing.
      const { context, page, errors } = await openSync(ON, {
        arca_rotation_begin: () => START,
        arca_rotation_confirm: () => null,
        arca_sync_run: () => ({ ...CLEAN_CYCLE, cycleSkipped: true, vaultEmptied: true }),
      });
      try {
        await startRotation(page);
        await fillAsked(page);
        await page.getByRole("checkbox", { name: "I revoked the lost device's token on the hub" }).check();
        await page.getByRole("button", { name: "Change the key", exact: true }).click();
        await page.getByRole("button", { name: "Yes, change the key", exact: true }).click();
        const outcome = page.getByText("The key was changed on this computer, but it was not sent to the hub: a class of files is emptied, or the logins folder is gone or is missing logins this computer had already synced, so nothing is syncing. Use Sync now to see the warning, resolve it there, and sync again to send the key.", { exact: true });
        await outcome.waitFor();
        assert.match(await outcome.getAttribute("class"), /settings-error-banner/, "not green: the key did not leave this computer");
        assert.equal(await page.getByText("The key was changed and sent to the hub.").count(), 0, "it does not claim it was sent");
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("the phrase is shown once, nothing is confirmed before the second click, and the backend gets the typed words and the statement", { timeout: TIMEOUT }, async () => {
      const { context, page, calls, errors } = await openSync(ON, {
        arca_rotation_begin: () => START,
        arca_rotation_confirm: () => null,
        arca_sync_run: () => CLEAN_CYCLE,
      });
      try {
        await startRotation(page);
        assert.equal(await page.getByRole("listitem").filter({ hasText: /^word\d\d$/ }).count(), 24, "all 24 words are shown");
        const confirm = page.getByRole("button", { name: "Change the key", exact: true });
        assert.equal(await confirm.isDisabled(), true, "nothing typed and nothing declared yet");

        await fillAsked(page);
        assert.equal(await confirm.isDisabled(), true, "the words alone are not enough: the token has to be declared revoked");
        await page.getByRole("checkbox", { name: "I revoked the lost device's token on the hub" }).check();
        await confirm.click();
        await page.getByText(/It cannot be undone from here/).waitFor();
        assert.equal(asked(calls, "arca_rotation_confirm").length, 0, "one click confirms nothing");

        await page.getByRole("button", { name: "Yes, change the key", exact: true }).click();
        await page.getByText("The key was changed and sent to the hub.").waitFor();
        assert.deepEqual(asked(calls, "arca_rotation_confirm").map((c) => c.args), [{ typedWords: ["word02", "word09", "word17"], revokedOnHub: true }]);
        assert.deepEqual(asked(calls, "arca_sync_run").map((c) => c.args), [{ hubId: HUB.id }], "the new epoch is sent with the hub that is chosen");
        assert.equal(await page.getByText("word01", { exact: true }).count(), 0, "the phrase is gone from the page once it worked");
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("cancelling drops the phrase from the page and tells the backend to drop the key", { timeout: TIMEOUT }, async () => {
      const { context, page, calls, errors } = await openSync(ON, { arca_rotation_begin: () => START });
      try {
        await startRotation(page);
        await page.getByRole("button", { name: "Cancel", exact: true }).click();
        await page.getByRole("button", { name: "Change the key…", exact: true }).waitFor();
        assert.equal(await page.getByText("word01", { exact: true }).count(), 0, "the phrase is not on the page any more");
        assert.equal(asked(calls, "arca_rotation_confirm").length, 0);
        assert.ok(asked(calls, "arca_rotation_cancel").length >= 1, "the key waiting in the backend is dropped");
        assert.equal(asked(calls, "arca_rotation_leave").length, 0, "the button is the cancel, not the cleanup of leaving the screen");
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    // Leaving the screen is not giving up: a rotation that stopped half way keeps the loop stopped until the person cancels or finishes it,
    // so the cleanup of the unmount must not be the cancel (`arca_rotation_leave` only drops the key that was waiting).
    test("leaving the screen tells the backend to leave, not to cancel", { timeout: TIMEOUT }, async () => {
      const { context, page, calls, errors } = await openSync(ON, { arca_rotation_begin: () => START });
      try {
        await startRotation(page);
        assert.equal(asked(calls, "arca_rotation_leave").length, 0, "nothing is left while the screen is open");
        await page.getByRole("button", { name: "Skills", exact: true }).click();
        for (let wait = 0; wait < 50 && asked(calls, "arca_rotation_leave").length === 0; wait++) await page.waitForTimeout(100);
        assert.ok(asked(calls, "arca_rotation_leave").length >= 1, "the key waiting in the backend is dropped when the screen is left");
        assert.equal(asked(calls, "arca_rotation_cancel").length, 0, "leaving the screen does not cancel: that would end a half-done rotation");
        assert.equal(asked(calls, "arca_rotation_confirm").length, 0);
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("a refusal is shown, the phrase leaves the page and nothing is sent to the hub", { timeout: TIMEOUT }, async () => {
      const { context, page, calls, errors } = await openSync(ON, {
        arca_rotation_begin: () => START,
        arca_rotation_confirm: () => Promise.reject({ partial: false, message: "the words typed are not the ones asked for" }),
      });
      try {
        await startRotation(page);
        await fillAsked(page);
        await page.getByRole("checkbox", { name: "I revoked the lost device's token on the hub" }).check();
        await page.getByRole("button", { name: "Change the key", exact: true }).click();
        await page.getByRole("button", { name: "Yes, change the key", exact: true }).click();
        await page.getByText(/The key was not changed: the words typed are not the ones asked for/).waitFor();
        assert.equal(await page.getByText("word01", { exact: true }).count(), 0, "the backend dropped that key, so the phrase leaves the page");
        assert.equal(asked(calls, "arca_sync_run").length, 0, "a key that was not changed is not sent");
        assert.deepEqual(errors, [], "a refusal is shown, not raised");
      } finally {
        await context.close();
      }
    });

    // P212 (5) S-d: the rotation block tells the section when a confirmation ends or a cancel runs (`onChanged`), and the section must
    // ask the loop and its lists again then, not only the status.
    test("a rotation that fails asks the loop again and shows what it says now", { timeout: TIMEOUT }, async () => {
      let failed = false;
      const clean = { atMs: Date.now() - 60_000, report: CLEAN_CYCLE, error: null, stopped: false };
      const warning = { atMs: Date.now() + 60_000, report: { ...CLEAN_CYCLE, secretFolderMissing: true, cycleSkipped: true }, error: null, stopped: false };
      const { context, page, calls, errors } = await openSync(ON, {
        arca_rotation_begin: () => START,
        arca_rotation_confirm: () => {
          failed = true;
          return Promise.reject({ partial: false, message: "the words typed are not the ones asked for" });
        },
        arca_loop_last: () => (failed ? warning : clean),
      });
      try {
        await startRotation(page);
        await fillAsked(page);
        await page.getByRole("checkbox", { name: "I revoked the lost device's token on the hub" }).check();
        await page.getByRole("button", { name: "Change the key", exact: true }).click();
        await page.getByRole("button", { name: "Yes, change the key", exact: true }).click();
        await page.getByText(/The key was not changed: the words typed are not the ones asked for/).waitFor();
        await page.getByText(/The MCP logins folder is gone/).waitFor({ timeout: 5000 });
        assert.equal(asked(calls, "arca_loop_last").length >= 2, true, "the loop was asked again after the confirmation failed");
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("a rotation that stopped half way opens the resume with the same 24 words and finishes with the same key, not a new one", { timeout: TIMEOUT }, async () => {
      let confirms = 0;
      const { context, page, calls, errors } = await openSync(ON, {
        arca_rotation_begin: () => START,
        arca_rotation_resume: () => null,
        arca_rotation_confirm: () => {
          confirms += 1;
          return confirms === 1 ? Promise.reject({ partial: true, message: "the key was not rotated: disk full" }) : null;
        },
        arca_sync_run: () => CLEAN_CYCLE,
      });
      try {
        await startRotation(page);
        await fillAsked(page);
        await page.getByRole("checkbox", { name: "I revoked the lost device's token on the hub" }).check();
        await page.getByRole("button", { name: "Change the key", exact: true }).click();
        await page.getByRole("button", { name: "Yes, change the key", exact: true }).click();
        await page.getByText(/The change stopped half way: the key was not rotated: disk full\. Do not make a new key/).waitFor();
        assert.equal(await page.getByLabel("The 24 words").inputValue(), WORDS.join(" "), "the same words are in the box");
        assert.equal(await page.getByText("word01", { exact: true }).count(), 0, "the phrase is not listed again, only in the box");

        await page.getByRole("checkbox", { name: "I revoked the lost device's token on the hub" }).check();
        await page.getByRole("button", { name: "Finish the change", exact: true }).click();
        await page.getByRole("button", { name: "Yes, change the key", exact: true }).click();
        await page.getByText("The key was changed and sent to the hub.").waitFor();
        assert.equal(asked(calls, "arca_rotation_begin").length, 1, "no new key was made");
        assert.deepEqual(asked(calls, "arca_rotation_resume").map((c) => c.args), [{ phrase: WORDS.join(" ") }]);
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    // The status is only asked at some moments (mounting, and what the rotation block reports with `onChanged`): the line has to appear
    // after the stop and go away after the Cancel without the screen being opened again. The backend here flips `rotationHalfDone`
    // at the same moments the real one does (the confirmation that stops half way raises it; the cancel ends it).
    test("a rotation left half done says the automatic sync is paused, and the line goes away when the person cancels it", { timeout: TIMEOUT }, async () => {
      let halfDone = false;
      const { context, page, calls, errors } = await openSync(() => ({ ...ON(), rotationHalfDone: halfDone }), {
        arca_rotation_begin: () => START,
        arca_rotation_confirm: () => {
          halfDone = true;
          return Promise.reject({ partial: true, message: "the key was not rotated: disk full" });
        },
        arca_rotation_cancel: () => {
          halfDone = false;
          return null;
        },
      });
      try {
        const line = page.getByText(/Automatic sync is paused/);
        await startRotation(page);
        assert.equal(await line.count(), 0, "the premise: a key that only waits is not a rotation left half done");

        await fillAsked(page);
        await page.getByRole("checkbox", { name: "I revoked the lost device's token on the hub" }).check();
        await page.getByRole("button", { name: "Change the key", exact: true }).click();
        await page.getByRole("button", { name: "Yes, change the key", exact: true }).click();
        await page.getByText(/The change stopped half way: the key was not rotated: disk full/).waitFor();
        await line.waitFor({ timeout: 5000 });
        assert.equal(await line.count(), 1, "one line, shown after the stop without opening the screen again");
        await snap(page, "desktop-arca-rotation-half-done", { focus: heading(page), top: true });

        await page.getByRole("button", { name: "Cancel", exact: true }).click();
        await line.waitFor({ state: "detached", timeout: 5000 });
        assert.ok(asked(calls, "arca_rotation_cancel").length >= 1, "the Cancel button is what ended it");
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    // The other way out: finishing the rotation with the same 24 words. The only thing that asks for the status again here is the
    // `onChanged` of the rotation block (nothing else on the screen reads the status after a confirmation), and `arca_sync_run`, which
    // the block calls after the success, changes nothing in the mock: so the line only goes away if the block reports the success.
    test("a rotation left half done says the automatic sync is paused, and the line goes away when the person finishes it", { timeout: TIMEOUT }, async () => {
      let halfDone = false;
      let confirms = 0;
      const { context, page, calls, errors } = await openSync(() => ({ ...ON(), rotationHalfDone: halfDone }), {
        arca_rotation_begin: () => START,
        arca_rotation_resume: () => null,
        arca_rotation_confirm: () => {
          confirms += 1;
          if (confirms === 1) {
            halfDone = true;
            return Promise.reject({ partial: true, message: "the key was not rotated: disk full" });
          }
          halfDone = false;
          return null;
        },
        arca_sync_run: () => CLEAN_CYCLE,
      });
      try {
        const line = page.getByText(/Automatic sync is paused/);
        await startRotation(page);
        await fillAsked(page);
        await page.getByRole("checkbox", { name: "I revoked the lost device's token on the hub" }).check();
        await page.getByRole("button", { name: "Change the key", exact: true }).click();
        await page.getByRole("button", { name: "Yes, change the key", exact: true }).click();
        await page.getByText(/The change stopped half way: the key was not rotated: disk full/).waitFor();
        await line.waitFor({ timeout: 5000 });

        await page.getByRole("checkbox", { name: "I revoked the lost device's token on the hub" }).check();
        await page.getByRole("button", { name: "Finish the change", exact: true }).click();
        await page.getByRole("button", { name: "Yes, change the key", exact: true }).click();
        await page.getByText("The key was changed and sent to the hub.").waitFor();
        await line.waitFor({ state: "detached", timeout: 5000 });
        assert.equal(asked(calls, "arca_rotation_confirm").length, 2, "the second confirmation is what finished it");
        assert.equal(asked(calls, "arca_rotation_cancel").length, 0, "the Cancel button was not used");
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    // The pause of a rotation left half done is let go only by the Cancel button. Before this, the button existed only inside "Change the
    // key" and "Resume an interrupted change", so a person who only read the line had to open the resume step to find it. The block gets
    // the state from the section (`rotationHalfDoneShown(status)`, the same test as the line), so the button and the line go together.
    test("a rotation left half done offers to cancel it from the first step, and the click cancels and asks for the status again", { timeout: TIMEOUT }, async () => {
      let halfDone = true;
      const { context, page, calls, errors } = await openSync(() => ({ ...ON(), rotationHalfDone: halfDone }), {
        arca_rotation_cancel: () => {
          halfDone = false;
          return null;
        },
      });
      try {
        const line = page.getByText(/Automatic sync is paused/);
        const cancelHalfDone = page.getByRole("button", { name: "Cancel the interrupted change", exact: true });
        await line.waitFor({ timeout: 5000 });
        await cancelHalfDone.waitFor({ timeout: 5000 });
        assert.equal(await page.getByRole("button", { name: "Resume an interrupted change…", exact: true }).count(), 1, "the first step is the one on the screen");
        assert.equal(await page.getByRole("button", { name: "Change the key…", exact: true }).count(), 1, "the first step keeps its two buttons");
        assert.equal(asked(calls, "arca_rotation_cancel").length, 0, "the premise: nothing was cancelled by opening the screen");
        const statusAsks = asked(calls, "arca_mode_status").length;

        await cancelHalfDone.click();
        await line.waitFor({ state: "detached", timeout: 5000 });
        await cancelHalfDone.waitFor({ state: "detached", timeout: 5000 });
        assert.equal(asked(calls, "arca_rotation_cancel").length, 1, "one click, one cancel");
        const order = calls.map((c) => c.cmd);
        assert.ok(order.indexOf("arca_mode_status", order.indexOf("arca_rotation_cancel")) > -1, "the status was asked again after the cancel");
        assert.ok(asked(calls, "arca_mode_status").length > statusAsks, "the cancel reloaded the status");
        assert.equal(asked(calls, "arca_rotation_begin").length, 0, "no key was made");
        assert.equal(asked(calls, "arca_rotation_confirm").length, 0, "nothing was confirmed");
        assert.equal(await page.getByRole("button", { name: "Resume an interrupted change…", exact: true }).count(), 1, "the first step is still there after the cancel");
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    // The case the default fixture covers on its own (no `rotationHalfDone` at all) would pass on a screen that never mounted, so the
    // test first waits for a button that only exists when the first step is drawn.
    test("with no rotation left half done the first step has no cancel button", { timeout: TIMEOUT }, async () => {
      const { context, page, calls, errors } = await openSync(() => ({ ...ON(), rotationHalfDone: false }));
      try {
        await page.getByRole("button", { name: "Resume an interrupted change…", exact: true }).waitFor();
        await page.getByRole("button", { name: "Change the key…", exact: true }).waitFor();
        assert.equal(await page.getByText(/Automatic sync is paused/).count(), 0, "the premise: the status says nothing is half done");
        assert.equal(await page.getByRole("button", { name: "Cancel the interrupted change", exact: true }).count(), 0, "nothing to cancel");
        assert.equal(asked(calls, "arca_rotation_cancel").length, 0);
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("with a rotation left half done the other steps keep their one Cancel and do not get the new button", { timeout: TIMEOUT }, async () => {
      const { context, page, calls, errors } = await openSync(() => ({ ...ON(), rotationHalfDone: true }), { arca_rotation_begin: () => START });
      try {
        const cancel = page.getByRole("button", { name: "Cancel", exact: true });
        const cancelHalfDone = page.getByRole("button", { name: "Cancel the interrupted change", exact: true });
        await cancelHalfDone.waitFor({ timeout: 5000 });

        await page.getByRole("button", { name: "Resume an interrupted change…", exact: true }).click();
        await page.getByLabel("The 24 words").waitFor();
        assert.equal(await cancel.count(), 1, "resume: one Cancel");
        assert.equal(await cancelHalfDone.count(), 0, "resume: no second way to the same cancel");
        await cancel.click();
        await cancelHalfDone.waitFor({ timeout: 5000 });

        await startRotation(page);
        assert.equal(await cancel.count(), 1, "shown: one Cancel");
        assert.equal(await cancelHalfDone.count(), 0, "shown: no second way to the same cancel");
        assert.ok(asked(calls, "arca_rotation_cancel").length >= 1, "the Cancel of the resume step is the existing one");
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    // Characterization: it documents what the screen already does, so it passes on `main`. The status asks for `on: true` before it says
    // the sync is paused (`rotationHalfDoneShown` in `lib/arcaMode.ts`): a computer whose mode is off has no automatic sync to pause and
    // no rotation block (the section draws it only for `view === "on"`). The backend could in principle send both flags; until now only
    // the unit test fixed that. The wait for "Turn on arca mode" is what proves the screen mounted in the off state, so the zeros after
    // it are not the zeros of a screen that never drew.
    test("with the mode off, a rotation flagged half done says nothing about a paused sync and draws no rotation block", { timeout: TIMEOUT }, async () => {
      const { context, page, calls, errors } = await openSync(() => ({ ...ON(), on: false, rotationHalfDone: true }));
      try {
        await page.getByRole("button", { name: "Turn on arca mode", exact: true }).waitFor({ timeout: 5000 });
        assert.ok(asked(calls, "arca_mode_status").length >= 1, "the premise: the status with on false and rotationHalfDone true is what the screen got");
        assert.equal(await page.getByRole("button", { name: "Sync now", exact: true }).count(), 0, "the premise: the screen is in the off state, not the on one");
        assert.equal(await page.getByText(/Automatic sync is paused/).count(), 0, "no line about a paused sync");
        assert.equal(await page.getByRole("button", { name: "Cancel the interrupted change", exact: true }).count(), 0, "no way to cancel a change of a mode that is off");
        assert.equal(await page.getByRole("button", { name: "Change the key…", exact: true }).count(), 0, "no rotation block: its first step is not drawn");
        assert.equal(await page.getByRole("button", { name: "Resume an interrupted change…", exact: true }).count(), 0, "no rotation block: the resume step is not drawn");
        assert.equal(asked(calls, "arca_rotation_cancel").length, 0, "nothing was cancelled");
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    // The "stopped half way" banner tells the person to confirm with the same 24 words that are in the box. After the Cancel the box is
    // gone and the pause is let go, so the banner would be an instruction about something that no longer exists.
    test("the Cancel takes away the 'stopped half way' banner of an earlier confirmation", { timeout: TIMEOUT }, async () => {
      let halfDone = false;
      const { context, page, calls, errors } = await openSync(() => ({ ...ON(), rotationHalfDone: halfDone }), {
        arca_rotation_begin: () => START,
        arca_rotation_confirm: () => {
          halfDone = true;
          return Promise.reject({ partial: true, message: "the key was not rotated: disk full" });
        },
        arca_rotation_cancel: () => {
          halfDone = false;
          return null;
        },
      });
      try {
        const banner = page.getByText(/The change stopped half way: the key was not rotated: disk full/);
        await startRotation(page);
        await fillAsked(page);
        await page.getByRole("checkbox", { name: "I revoked the lost device's token on the hub" }).check();
        await page.getByRole("button", { name: "Change the key", exact: true }).click();
        await page.getByRole("button", { name: "Yes, change the key", exact: true }).click();
        await banner.waitFor();
        assert.equal(await banner.count(), 1, "the premise: the banner is on the screen, with the box of the 24 words");
        await page.getByLabel("The 24 words").waitFor();

        await page.getByRole("button", { name: "Cancel", exact: true }).click();
        await page.getByRole("button", { name: "Resume an interrupted change…", exact: true }).waitFor();
        await page.getByText(/Automatic sync is paused/).waitFor({ state: "detached", timeout: 5000 });
        assert.equal(asked(calls, "arca_rotation_cancel").length, 1, "the Cancel is what ended it");
        assert.equal(await page.getByLabel("The 24 words").count(), 0, "the premise: the box is gone, the first step is back");
        assert.equal(await banner.count(), 0, "the banner about finishing with the box is gone with it");
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("a refusal on resume keeps the words typed so a typo is fixed in place", { timeout: TIMEOUT }, async () => {
      const { context, page, errors } = await openSync(ON, {
        arca_rotation_resume: () => Promise.reject("that is not a valid 24-word phrase"),
      });
      try {
        await page.getByRole("button", { name: "Resume an interrupted change…", exact: true }).click();
        await page.getByLabel("The 24 words").fill(WORDS.join(" "));
        await page.getByRole("checkbox", { name: "I revoked the lost device's token on the hub" }).check();
        await page.getByRole("button", { name: "Finish the change", exact: true }).click();
        await page.getByRole("button", { name: "Yes, change the key", exact: true }).click();
        await page.getByText(/The key was not changed: that is not a valid 24-word phrase/).waitFor();
        assert.equal(await page.getByLabel("The 24 words").inputValue(), WORDS.join(" "), "the typed words are still there");
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("a rotation that worked but could not be sent says so, does not call it done and still asks the sections again", { timeout: TIMEOUT }, async () => {
      let pending = [{ epoch: 1, id: `manifest/${"ab".repeat(32)}` }];
      const sync = deferred();
      const { context, page, calls, errors } = await openSync(ON, {
        arca_rotation_begin: () => START,
        arca_rotation_confirm: () => null,
        arca_sync_run: () => sync.promise,
        arca_epochs_pending: () => pending,
      });
      try {
        await page.getByRole("heading", { name: "Newer key found" }).waitFor();
        await page.getByRole("button", { name: "Replace this device's key with the newer one", exact: true }).waitFor();
        await startRotation(page);
        await fillAsked(page);
        await page.getByRole("checkbox", { name: "I revoked the lost device's token on the hub" }).check();
        await page.getByRole("button", { name: "Change the key", exact: true }).click();
        await page.getByRole("button", { name: "Yes, change the key", exact: true }).click();
        for (let wait = 0; wait < 50 && asked(calls, "arca_sync_run").length === 0; wait++) await page.waitForTimeout(100);
        assert.equal(asked(calls, "arca_sync_run").length, 1, "the rotation's sync started and is still running");
        assert.equal(await page.getByRole("heading", { name: "Newer key found" }).count(), 1, "the old list stays while the sync runs");
        pending = [];
        sync.reject("the hub is down");
        await page.getByText(/changed on this computer, but it was not sent to the hub: the hub is down/).waitFor();
        await page.getByRole("heading", { name: "Newer key found" }).waitFor({ state: "detached", timeout: 5000 });
        assert.equal(
          await page.getByRole("button", { name: "Replace this device's key with the newer one", exact: true }).count(),
          0,
          "a failed sync still tells the sections what the new local epoch changed",
        );
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        sync.resolve(CLEAN_CYCLE);
        await context.close();
      }
    });

    test("resuming asks for the 24 words, sends them to resume and confirms with no words typed back", { timeout: TIMEOUT }, async () => {
      const { context, page, calls, errors } = await openSync(ON, {
        arca_rotation_resume: () => null,
        arca_rotation_confirm: () => null,
        arca_sync_run: () => CLEAN_CYCLE,
      });
      try {
        await page.getByRole("button", { name: "Resume an interrupted change…", exact: true }).click();
        const finish = page.getByRole("button", { name: "Finish the change", exact: true });
        await page.getByLabel("The 24 words").fill(WORDS.slice(0, 23).join(" "));
        await page.getByRole("checkbox", { name: "I revoked the lost device's token on the hub" }).check();
        assert.equal(await finish.isDisabled(), true, "23 words are not a phrase");
        await page.getByLabel("The 24 words").fill(WORDS.join(" "));
        await finish.click();
        await page.getByRole("button", { name: "Yes, change the key", exact: true }).click();
        await page.getByText("The key was changed and sent to the hub.").waitFor();
        assert.deepEqual(asked(calls, "arca_rotation_resume").map((c) => c.args), [{ phrase: WORDS.join(" ") }]);
        assert.deepEqual(asked(calls, "arca_rotation_confirm").map((c) => c.args), [{ typedWords: [], revokedOnHub: true }]);
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("the block is not offered while the mode is off", { timeout: TIMEOUT }, async () => {
      const { context, page } = await openSync(() => ({ hasKey: true, on: false, pendingSend: false }));
      try {
        await page.getByRole("button", { name: "Turn on arca mode", exact: true }).waitFor();
        assert.equal(await page.getByRole("button", { name: "Change the key…" }).count(), 0);
      } finally {
        await context.close();
      }
    });

    // P224 (16): the rotation block runs its own sync after the confirmation, and that sync has to notify the two sections
    // (the mode one asks the loop again; the pairing one follows the pending epochs through `arca-epochs-loaded`).
    test("a rotation's sync makes the old automatic warning give way to the manual result", { timeout: TIMEOUT }, async () => {
      // The backend's `arca_loop_last` keeps returning the same old automatic round after a manual sync; what hides its warning is
      // the manual sync's time (`manualAt`) that the rotation sync reports.
      const oldWarning = { atMs: Date.now() - 60_000, report: { ...CLEAN_CYCLE, secretFolderMissing: true, cycleSkipped: true }, error: null, stopped: false };
      const { context, page, errors } = await openSync(ON, {
        arca_rotation_begin: () => START,
        arca_rotation_confirm: () => null,
        arca_sync_run: () => CLEAN_CYCLE,
        arca_loop_last: () => oldWarning,
      });
      try {
        await page.getByText(/The MCP logins folder is gone/).waitFor();
        await startRotation(page);
        await fillAsked(page);
        await page.getByRole("checkbox", { name: "I revoked the lost device's token on the hub" }).check();
        await page.getByRole("button", { name: "Change the key", exact: true }).click();
        await page.getByRole("button", { name: "Yes, change the key", exact: true }).click();
        await page.getByText("The key was changed and sent to the hub.").waitFor();
        await page.getByText(/The MCP logins folder is gone/).waitFor({ state: "detached", timeout: 5000 });
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("a rotation's sync asks the loop again and lets a stopped-loop banner go", { timeout: TIMEOUT }, async () => {
      // A sync that reached the hub lifts the loop's stop in the backend (`resume_arca`): the screen only knows it by asking again.
      let synced = false;
      const stoppedLoop = { atMs: Date.now() - 60_000, report: null, error: { kind: "authRejected", message: "401 from the hub" }, stopped: true };
      const runningLoop = { atMs: Date.now() - 60_000, report: null, error: null, stopped: false };
      const { context, page, errors } = await openSync(ON, {
        arca_rotation_begin: () => START,
        arca_rotation_confirm: () => null,
        arca_sync_run: () => {
          synced = true;
          return CLEAN_CYCLE;
        },
        arca_loop_last: () => (synced ? runningLoop : stoppedLoop),
      });
      try {
        await page.getByText(/Automatic sync stopped: the hub does not accept this device/).waitFor();
        await startRotation(page);
        await fillAsked(page);
        await page.getByRole("checkbox", { name: "I revoked the lost device's token on the hub" }).check();
        await page.getByRole("button", { name: "Change the key", exact: true }).click();
        await page.getByRole("button", { name: "Yes, change the key", exact: true }).click();
        await page.getByText("The key was changed and sent to the hub.").waitFor();
        await page.getByText(/Automatic sync stopped: the hub does not accept this device/).waitFor({ state: "detached", timeout: 5000 });
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    test("a rotation's sync asks the pending epochs again and both sections drop what is gone", { timeout: TIMEOUT }, async () => {
      let pending = [{ epoch: 1, id: `manifest/${"ab".repeat(32)}` }];
      const sync = deferred();
      const { context, page, calls, errors } = await openSync(ON, {
        arca_rotation_begin: () => START,
        arca_rotation_confirm: () => null,
        arca_sync_run: () => sync.promise.then((report) => {
          pending = [];
          return report;
        }),
        arca_epochs_pending: () => pending,
      });
      try {
        await page.getByRole("heading", { name: "Newer key found" }).waitFor();
        await page.getByRole("button", { name: "Replace this device's key with the newer one", exact: true }).waitFor();
        await startRotation(page);
        await fillAsked(page);
        await page.getByRole("checkbox", { name: "I revoked the lost device's token on the hub" }).check();
        await page.getByRole("button", { name: "Change the key", exact: true }).click();
        await page.getByRole("button", { name: "Yes, change the key", exact: true }).click();
        for (let wait = 0; wait < 50 && asked(calls, "arca_sync_run").length === 0; wait++) await page.waitForTimeout(100);
        assert.equal(asked(calls, "arca_sync_run").length, 1, "the rotation's sync started and is still running");
        // The mock only changes the list when the sync resolves; the old list has to stay until then, and the post-sync re-read takes it away.
        assert.equal(await page.getByRole("heading", { name: "Newer key found" }).count(), 1);
        assert.equal(await page.getByRole("button", { name: "Replace this device's key with the newer one", exact: true }).count(), 1);

        sync.resolve(CLEAN_CYCLE);
        await page.getByText("The key was changed and sent to the hub.").waitFor();
        await page.getByRole("heading", { name: "Newer key found" }).waitFor({ state: "detached", timeout: 5000 });
        assert.equal(
          await page.getByRole("button", { name: "Replace this device's key with the newer one", exact: true }).count(),
          0,
          "the pairing section drops the newer epoch the rotation made obsolete",
        );
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        sync.resolve(CLEAN_CYCLE);
        await context.close();
      }
    });

    test("a rotation with a hub asks the pending epochs at the confirmation, before the sync ends", { timeout: TIMEOUT }, async () => {
      let pending = [{ epoch: 1, id: `manifest/${"ab".repeat(32)}` }];
      const sync = deferred();
      const { context, page, calls, errors } = await openSync(ON, {
        arca_rotation_begin: () => START,
        arca_rotation_confirm: () => {
          pending = [];
          return null;
        },
        arca_sync_run: () => sync.promise,
        arca_epochs_pending: () => pending,
      });
      try {
        await page.getByRole("heading", { name: "Newer key found" }).waitFor();
        await page.getByRole("button", { name: "Replace this device's key with the newer one", exact: true }).waitFor();
        await startRotation(page);
        await fillAsked(page);
        await page.getByRole("checkbox", { name: "I revoked the lost device's token on the hub" }).check();
        await page.getByRole("button", { name: "Change the key", exact: true }).click();
        await page.getByRole("button", { name: "Yes, change the key", exact: true }).click();
        for (let wait = 0; wait < 50 && asked(calls, "arca_sync_run").length === 0; wait++) await page.waitForTimeout(100);
        assert.equal(asked(calls, "arca_sync_run").length, 1, "the rotation's sync started and is still running");
        // The confirmation already wrote the new local epoch; the old list goes away without waiting for the sync to end.
        await page.getByRole("heading", { name: "Newer key found" }).waitFor({ state: "detached", timeout: 5000 });
        assert.equal(await page.getByRole("button", { name: "Replace this device's key with the newer one", exact: true }).count(), 0);
        sync.resolve(CLEAN_CYCLE);
        await page.getByText("The key was changed and sent to the hub.").waitFor();
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        sync.resolve(CLEAN_CYCLE);
        await context.close();
      }
    });

    test("a rotation confirmed with no hub chosen asks the pending epochs again in both sections", { timeout: TIMEOUT }, async () => {
      // The confirmation already wrote the new local epoch; with no hub picked there is no sync to notify the sections, and the old
      // list still goes away.
      let pending = [{ epoch: 1, id: `manifest/${"ab".repeat(32)}` }];
      const { context, page, errors } = await openSync(() => ({ hasKey: true, on: true, pendingSend: false, loginsAccepted: true }), {
        arca_rotation_begin: () => START,
        arca_rotation_confirm: () => {
          pending = [];
          return null;
        },
        arca_epochs_pending: () => pending,
      }, { hubs: [HUB] });
      try {
        await page.getByRole("heading", { name: "Newer key found" }).waitFor();
        await page.getByRole("button", { name: "Replace this device's key with the newer one", exact: true }).waitFor();
        await startRotation(page);
        await fillAsked(page);
        await page.getByRole("checkbox", { name: "I revoked the lost device's token on the hub" }).check();
        await page.getByRole("button", { name: "Change the key", exact: true }).click();
        await page.getByRole("button", { name: "Yes, change the key", exact: true }).click();
        await page.getByText("The key was changed on this computer. Choose a hub and sync to send it.").waitFor();
        await page.getByRole("heading", { name: "Newer key found" }).waitFor({ state: "detached", timeout: 5000 });
        assert.equal(
          await page.getByRole("button", { name: "Replace this device's key with the newer one", exact: true }).count(),
          0,
          "the pairing section drops what the new local epoch made obsolete",
        );
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    // P224 (14): a rotation that finishes on this computer while the replace confirmation is open empties the pending list. The
    // confirmation closes, and the rotation block's own result already says what happened: no "nothing was changed" sentence.
    test("a rotation that finishes under an open replace confirmation closes it without saying nothing was changed", { timeout: TIMEOUT }, async () => {
      let pending = [{ epoch: 1, id: `manifest/${"ab".repeat(32)}` }];
      const { context, page, errors } = await openSync(ON, {
        arca_rotation_begin: () => START,
        arca_rotation_confirm: () => {
          pending = [];
          return null;
        },
        arca_sync_run: () => CLEAN_CYCLE,
        arca_epochs_pending: () => pending,
      });
      try {
        const replace = page.getByRole("button", { name: "Replace this device's key with the newer one", exact: true });
        await replace.waitFor();
        await replace.click();
        const yes = page.getByRole("button", { name: "Yes, replace the key", exact: true });
        await yes.waitFor();

        // The rotation runs while that confirmation is open.
        await startRotation(page);
        await fillAsked(page);
        await page.getByRole("checkbox", { name: "I revoked the lost device's token on the hub" }).check();
        await page.getByRole("button", { name: "Change the key", exact: true }).click();
        await page.getByRole("button", { name: "Yes, change the key", exact: true }).click();
        await page.getByText("The key was changed and sent to the hub.").waitFor();
        await yes.waitFor({ state: "detached", timeout: 5000 });
        assert.equal(await replace.count(), 0, "the rotation replaced the pending epoch");
        assert.equal(await page.getByText(/Nothing was changed/).count(), 0, "the rotation did change the key");
        assert.equal(await page.getByText(/No newer key epoch is pending/).count(), 0, "no click found nothing: the rotation took it away");
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    // The read right after the rotation is best effort: when it fails, the post-sync read still carries the rotation, so the
    // confirmation closes without "Nothing was changed".
    test("a failed read right after the rotation still keeps the confirmation from saying nothing was changed", { timeout: TIMEOUT }, async () => {
      let pending = [{ epoch: 1, id: `manifest/${"ab".repeat(32)}` }];
      let afterRotation = false;
      let failed = false;
      const { context, page, errors } = await openSync(ON, {
        arca_rotation_begin: () => START,
        arca_rotation_confirm: () => {
          pending = [];
          afterRotation = true;
          return null;
        },
        arca_sync_run: () => CLEAN_CYCLE,
        arca_epochs_pending: () => {
          if (afterRotation && !failed) {
            failed = true;
            return Promise.reject("the state file could not be read");
          }
          return pending;
        },
      });
      try {
        const replace = page.getByRole("button", { name: "Replace this device's key with the newer one", exact: true });
        await replace.waitFor();
        await replace.click();
        const yes = page.getByRole("button", { name: "Yes, replace the key", exact: true });
        await yes.waitFor();

        await startRotation(page);
        await fillAsked(page);
        await page.getByRole("checkbox", { name: "I revoked the lost device's token on the hub" }).check();
        await page.getByRole("button", { name: "Change the key", exact: true }).click();
        await page.getByRole("button", { name: "Yes, change the key", exact: true }).click();
        await page.getByText("The key was changed and sent to the hub.").waitFor();
        await yes.waitFor({ state: "detached", timeout: 5000 });
        assert.equal(failed, true, "the premise: the first read after the rotation failed");
        assert.equal(await page.getByText(/Nothing was changed/).count(), 0, "the rotation did change the key");
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        await context.close();
      }
    });

    // The post-sync read can answer before the read the rotation itself started: the rotation is still what emptied the list.
    test("a post-sync read that answers before the rotation's first read also closes without saying nothing was changed", { timeout: TIMEOUT }, async () => {
      let pending = [{ epoch: 1, id: `manifest/${"ab".repeat(32)}` }];
      let afterRotation = false;
      let held = null;
      const { context, page, errors } = await openSync(ON, {
        arca_rotation_begin: () => START,
        arca_rotation_confirm: () => {
          pending = [];
          afterRotation = true;
          return null;
        },
        arca_sync_run: () => CLEAN_CYCLE,
        arca_epochs_pending: () => {
          if (afterRotation && held === null) {
            held = deferred();
            return held.promise;
          }
          return pending;
        },
      });
      try {
        const replace = page.getByRole("button", { name: "Replace this device's key with the newer one", exact: true });
        await replace.waitFor();
        await replace.click();
        const yes = page.getByRole("button", { name: "Yes, replace the key", exact: true });
        await yes.waitFor();

        await startRotation(page);
        await fillAsked(page);
        await page.getByRole("checkbox", { name: "I revoked the lost device's token on the hub" }).check();
        await page.getByRole("button", { name: "Change the key", exact: true }).click();
        await page.getByRole("button", { name: "Yes, change the key", exact: true }).click();
        await page.getByText("The key was changed and sent to the hub.").waitFor();
        await yes.waitFor({ state: "detached", timeout: 5000 });
        assert.ok(held, "the premise: the read the rotation started is still waiting");
        assert.equal(await page.getByText(/Nothing was changed/).count(), 0, "the rotation did change the key");
        held.resolve(pending);
        await page.waitForTimeout(300);
        assert.equal(await page.getByText(/Nothing was changed/).count(), 0, "the late read changes nothing");
        assert.deepEqual(errors, [], "the page raised no error");
      } finally {
        held?.resolve([]);
        await context.close();
      }
    });
  });
});
