// Photographs each tab of the side panel (one picture per state) over the pretend background, and checks that the screen shows the invented
// data and asks only for what a handler exists for. What is proved: the screen and its requests; NOT the service worker, the WebSocket nor the hub.

import assert from "node:assert/strict";
import { after, before, describe, it } from "node:test";

import { RESPOSTAS_BASE, STATUS_DESCONECTADO } from "./fixtures.mjs";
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

/** Opens the panel, runs `body`, then asserts the page raised nothing and asked for nothing nobody planned for. */
async function tela(handlers, body, options) {
  const sessao = await openPanel(browser, app, { handlers: { ...RESPOSTAS_BASE, ...handlers }, ...options });
  try {
    await body(sessao);
    assert.deepEqual(sessao.errors, [], "the page raised errors");
    assert.deepEqual(sessao.semHandler, [], "a request had no handler");
    assert.deepEqual(sessao.externos, [], "the page reached outside 127.0.0.1");
  } finally {
    await sessao.context.close();
  }
}

describe("panel screens", () => {
  it("disconnected: the connection form", () =>
    tela({ getStatus: STATUS_DESCONECTADO }, async ({ page }) => {
      await page.getByRole("button", { name: "Connect" }).first().waitFor();
      await snap(page, "01-desconectado");
    }));

  it("chat: the conversation and its messages", () =>
    tela({}, async ({ page }) => {
      await page.getByText("Olá! Como posso ajudar?").waitFor();
      // The title is an <option> of the conversation selector: it is in the page, not "visible" text.
      assert.equal(await page.locator("option", { hasText: "Conversa de teste" }).count(), 1);
      await snap(page, "02-chat");
    }));

  it("channels: one entry per agent", () =>
    tela({}, async ({ page }) => {
      await page.getByRole("button", { name: "Channels", exact: true }).click();
      await page.locator(".channel-name", { hasText: "revisor" }).waitFor();
      await snap(page, "03-canais");
    }));

  it("skills: the saved skill and the gallery", () =>
    tela({}, async ({ page }) => {
      await page.getByRole("button", { name: "Skills", exact: true }).click();
      await page.getByText("revisar-pr").first().waitFor();
      await snap(page, "04-skills");
    }));

  it("agents: the organization, with its tasks", () =>
    tela({}, async ({ page }) => {
      await page.getByRole("button", { name: "Agents", exact: true }).click();
      await page.getByText("Revisão de código").first().waitFor();
      await snap(page, "05-agentes");
    }));

  it("devices: the invites that wait", () =>
    tela({}, async ({ page }) => {
      await page.getByRole("button", { name: "Devices", exact: true }).click();
      await page.getByText("notebook-da-ana").first().waitFor();
      await snap(page, "06-dispositivos");
    }));

  it("tabs: the tabs in the group", () =>
    tela({}, async ({ page }) => {
      await page.getByRole("button", { name: "Tabs", exact: true }).click();
      await page.getByText("Documentação de exemplo").first().waitFor();
      await snap(page, "07-abas");
    }));
});
