// Journeys of the side panel: click and type, then check WHAT THE PANEL ASKED the background (the request `type` and its fields) and what
// it showed. The background here is a pretend one that answers with invented data and accepts any key: it proves the screen and what it
// sends, NOT that the hub would accept a pairing key, an approval or a message, nor the service worker or the WebSocket behind them.

import assert from "node:assert/strict";
import { after, before, describe, it } from "node:test";

import { APROVACAO, RESPOSTAS_BASE, STATUS_DESCONECTADO } from "./fixtures.mjs";
import { launchBrowser, openPanel, serveDist, snap } from "./harness.mjs";

let app;
let browser;
before(async () => {
  app = await serveDist();
  browser = await launchBrowser();
});
after(async () => {
  await browser?.close();
  await app?.stop();
});

async function jornada(handlers, body, options) {
  const sessao = await openPanel(browser, app, { handlers: { ...RESPOSTAS_BASE, ...handlers }, ...options });
  try {
    await body(sessao);
    assert.deepEqual(sessao.errors, [], "the page raised errors");
    assert.deepEqual(sessao.semHandler, [], "a request had no handler");
  } finally {
    await sessao.context.close();
  }
}

const pedidos = (sessao, type) => sessao.calls.filter((c) => c.type === type);

/** Waits until the background has been asked `n` times for `type` (a click returns before the request reaches the test), then returns them. */
async function aguardar(sessao, type, n = 1) {
  const limite = Date.now() + 10_000;
  while (pedidos(sessao, type).length < n) {
    if (Date.now() > limite) assert.fail(`the panel never asked ${n}x ${type}; it asked ${JSON.stringify(sessao.calls.map((c) => c.type))}`);
    await new Promise((resolve) => setTimeout(resolve, 25));
  }
  return pedidos(sessao, type);
}

describe("panel journeys", () => {
  it("J1: a refused connection shows the hub's error and sends the typed fields", () =>
    jornada({ getStatus: STATUS_DESCONECTADO, connect: { ok: false, error: "Hub recusou a chave" } }, async (sessao) => {
      const { page } = sessao;
      await page.getByLabel("Host").fill("10.0.0.5");
      await page.getByLabel("Port").fill("9001");
      await page.getByLabel("Device name").fill("meu-navegador");
      await page.getByLabel("Auth key or invite code").fill("chave-inventada");
      await page.getByRole("button", { name: "Connect", exact: true }).click();
      await page.getByText("Hub recusou a chave").waitFor();
      assert.deepEqual(await aguardar(sessao, "connect"), [
        { type: "connect", host: "10.0.0.5", port: 9001, deviceName: "meu-navegador", authKey: "chave-inventada", secure: false },
      ]);
      await snap(page, "j1-conexao-recusada");
    }));

  it("J2: sending a message asks sendChat, and a reply the background pushes appears", () =>
    jornada({ sendChat: { ok: true } }, async (sessao) => {
      const { page } = sessao;
      await page.getByText("Olá! Como posso ajudar?").waitFor();
      await page.getByPlaceholder("Message").fill("Quanto é 2 + 2?");
      await page.getByRole("button", { name: "Send", exact: true }).click();
      assert.deepEqual(await aguardar(sessao, "sendChat"), [{ type: "sendChat", message: "Quanto é 2 + 2?" }]);
      assert.equal(await page.getByText("Resposta empurrada pelo background").count(), 0, "before the push there is no such reply");
      await sessao.send({ type: "chatMessage", entry: { role: "assistant", content: "Resposta empurrada pelo background" } });
      await page.getByText("Resposta empurrada pelo background").waitFor();
    }));

  it("J3: an approval the background pushes is approved or refused with its own id", () =>
    jornada({ resolveApproval: { ok: true } }, async (sessao) => {
      const { page } = sessao;
      await page.getByText("Olá! Como posso ajudar?").waitFor();
      assert.equal(await page.getByRole("alertdialog").count(), 0, "no approval before the push");
      await sessao.send({ type: "approvalsChanged", approvals: [APROVACAO] });
      await page.getByRole("alertdialog").waitFor();
      await snap(page, "j3-aprovacao");
      await page.getByRole("button", { name: "Approve", exact: true }).click();
      assert.deepEqual(await aguardar(sessao, "resolveApproval"), [{ type: "resolveApproval", approvalId: 7, approved: true }]);
      await sessao.send({ type: "approvalsChanged", approvals: [{ ...APROVACAO, approvalId: 8 }] });
      await page.getByRole("button", { name: "Refuse", exact: true }).click();
      assert.deepEqual(
        (await aguardar(sessao, "resolveApproval", 2)).map(({ approvalId, approved }) => ({ approvalId, approved })),
        [
          { approvalId: 7, approved: true },
          { approvalId: 8, approved: false },
        ],
      );
    }));

  it("J4: pausing a task asks the pairing key every time, sends it only in that request and says when it is wrong", () => {
    let tentativa = 0;
    return jornada(
      {
        controlAgentTask: () => {
          tentativa += 1;
          return tentativa === 1 ? { ok: false, tasks: [], authRejected: true } : { ok: true, tasks: [{ ...RESPOSTAS_BASE.listAgentTasks.tasks[0], state: "paused" }] };
        },
      },
      async (sessao) => {
        const { page } = sessao;
        await page.getByRole("button", { name: "Agents", exact: true }).click();
        // The sub-tab bar only: each agent card of the organization also has a "Tasks" link.
        await page.locator("nav.tab-bar--sub").getByRole("button", { name: "Tasks", exact: true }).click();
        await page.getByText("Revisar o PR 12 do projeto de teste").waitFor();
        await page.getByRole("button", { name: "Pause", exact: true }).click();
        await page.getByLabel("Hub pairing key").fill("chave-errada");
        await page.getByRole("button", { name: "Confirm", exact: true }).click();
        await page.getByText("Wrong pairing key.").waitFor();
        await page.getByLabel("Hub pairing key").fill("chave-do-hub");
        await page.getByRole("button", { name: "Confirm", exact: true }).click();
        await page.getByLabel("Hub pairing key").waitFor({ state: "detached" });
        assert.deepEqual(await aguardar(sessao, "controlAgentTask", 2), [
          { type: "controlAgentTask", pairingKey: "chave-errada", taskId: "t1", action: "pause" },
          { type: "controlAgentTask", pairingKey: "chave-do-hub", taskId: "t1", action: "pause" },
        ]);
        // Asked on every change: a new action finds the field empty, the key was not kept.
        await page.getByRole("button", { name: "Resume", exact: true }).click();
        assert.equal(await page.getByLabel("Hub pairing key").inputValue(), "");
        await snap(page, "j4-chave-de-pareamento");
      },
    );
  });

  it("J5: picking Português changes the panel and is kept for the next visit", () =>
    jornada({}, async (sessao) => {
      const { page } = sessao;
      await page.getByRole("button", { name: "Channels", exact: true }).waitFor();
      await page.locator("select.language-switch").selectOption("pt-BR");
      await page.getByRole("button", { name: "Canais", exact: true }).waitFor();
      assert.equal(await page.evaluate(() => localStorage.getItem("warden.lang")), "pt-BR");
      await snap(page, "j5-portugues");
    }));
});
