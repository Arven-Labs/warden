// MEDIÇÃO, não teste (etapa 0). Abre o painel da extensão com um `chrome.runtime` de mentira, percorre as abas e IMPRIME: se a página carrega
// de `dist/` por HTTP, cada `type` que o painel pede (com contagem), erros da página, pedidos externos e o texto de cada aba. Responde
// `{ ok: true }` a tudo o que não conhece, só para a tela andar; nada aqui afirma comportamento. Só dado inventado.
//
// Uso: `npm run build` e `WARDEN_E2E_SCREENS=<pasta> node e2e/medicao.mjs`.

import { launchBrowser, openPanel, serveDist, snap } from "./harness.mjs";

const STATUS = {
  status: { kind: "connected", serverName: "hub-de-teste" },
  approvals: [],
  liveTurns: {},
  history: [
    { role: "user", content: "Olá, Warden", id: "m1" },
    { role: "assistant", content: "Olá! Como posso ajudar?", id: "m2" },
  ],
  savedSettings: { host: "192.168.0.10", port: 7878, deviceName: "navegador", authKey: "", secure: false },
  conversations: [{ id: "c1", title: "Conversa de teste", updatedAt: 1_780_000_000_000 }],
  activeConversationId: "c1",
  pendingIds: [],
  agentIds: ["geral"],
  agentId: "geral",
  workdir: null,
  threadParent: null,
  channels: {},
  unreadChannels: [],
};

const app = await serveDist();
const browser = await launchBrowser();
try {
  // Qualquer `type` desconhecido recebe `{ ok: true }`; `getStatus` recebe o estado conectado acima.
  const handlers = new Proxy({ getStatus: STATUS }, { get: (alvo, tipo) => alvo[tipo] ?? { ok: true } });
  const sessao = await openPanel(browser, app, { handlers });
  const { page } = sessao;
  await page.waitForTimeout(1500);
  console.log(`título: ${await page.title()}`);
  console.log(`texto inicial: ${(await page.locator("body").innerText()).replace(/\s+/g, " ").slice(0, 300)}`);
  console.log(`listeners de onMessage: ${await sessao.listeners()}`);
  await snap(page, "medicao-0-inicial");

  const botoes = await page.getByRole("button").allInnerTexts();
  console.log(`botões visíveis: ${JSON.stringify(botoes.map((b) => b.trim()).filter(Boolean))}`);
  for (const [i, nome] of botoes.map((b) => b.trim()).filter(Boolean).entries()) {
    // Só as abas do rodapé/cabeçalho: clica no 1º botão com esse nome, sem enviar nada.
    const antes = sessao.calls.length;
    try {
      await page.getByRole("button", { name: nome, exact: true }).first().click({ timeout: 1500 });
    } catch {
      continue;
    }
    await page.waitForTimeout(400);
    const pedidos = sessao.calls.slice(antes).map((c) => c.type);
    console.log(`  [${i}] clicou "${nome}" -> pedidos: ${JSON.stringify(pedidos)} | texto: ${(await page.locator("body").innerText()).replace(/\s+/g, " ").slice(0, 120)}`);
  }
  await snap(page, "medicao-1-depois");

  const contagem = new Map();
  for (const c of sessao.calls) contagem.set(c.type, (contagem.get(c.type) ?? 0) + 1);
  console.log(`pedidos por type:\n${[...contagem].map(([t, n]) => `  ${n}x ${t}`).join("\n")}`);
  console.log(`sem handler: ${JSON.stringify(sessao.semHandler)}`);
  console.log(`pedidos externos (abortados): ${JSON.stringify(sessao.externos)}`);
  console.log(`erros da página: ${sessao.errors.length}${sessao.errors.map((e) => `\n  - ${e}`).join("")}`);
  await sessao.context.close();
} finally {
  await browser.close();
  await app.stop();
}
