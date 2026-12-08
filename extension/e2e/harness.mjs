// What the end-to-end tests of the extension's side panel need: the built extension (`extension/dist`) served over HTTP, a headless browser,
// and a pretend `chrome.runtime`. The real extension is NOT loaded (no service worker, no hub, no WebSocket): the panel's
// `chrome.runtime.sendMessage` is answered by the test with invented data, and `window.__warden_send` lets the test push the events the
// background would send (`chrome.runtime.onMessage`). So what is proved is the screen and what it asks the background, not the
// background (`background/`) nor the hub behind it.
//
// Needs, once: `npm run build` (this folder's `dist`) and `npx playwright-core install chromium`.

import fs from "node:fs";
import http from "node:http";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { chromium } from "playwright-core";

const extensionRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const distDir = path.join(extensionRoot, "dist");
/** `PANEL_PAGE` of `manifest.config.ts`: where crxjs puts the panel's page inside `dist`. */
const PANEL_PAGE = "src/sidepanel/index.html";

const TYPES = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".json": "application/json",
  ".woff2": "font/woff2",
  ".woff": "font/woff",
};

/** Serves `extension/dist` on a free port; `url` is the panel's page. `stop()` closes it. */
export async function serveDist() {
  if (!fs.existsSync(path.join(distDir, PANEL_PAGE))) {
    throw new Error(`There is no build of the panel at ${path.join(distDir, PANEL_PAGE)}. Run \`npm run build\` in extension/ first.`);
  }
  const server = http.createServer((req, res) => {
    const url = new URL(req.url ?? "/", "http://localhost");
    const file = path.join(distDir, path.normalize(decodeURIComponent(url.pathname)));
    const inside = file.startsWith(distDir) && fs.existsSync(file) && fs.statSync(file).isFile();
    if (!inside) {
      res.writeHead(404);
      res.end();
      return;
    }
    res.writeHead(200, { "content-type": TYPES[path.extname(file)] ?? "application/octet-stream" });
    fs.createReadStream(file).pipe(res);
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  return {
    url: `http://127.0.0.1:${server.address().port}/${PANEL_PAGE}`,
    stop: () => new Promise((resolve) => server.close(resolve)),
  };
}

export async function launchBrowser() {
  const executablePath = process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE;
  const attempts = executablePath ? [{ executablePath }] : [{}, { channel: "chrome" }];
  let last;
  for (const options of attempts) {
    try {
      return await chromium.launch(options);
    } catch (err) {
      last = err;
    }
  }
  throw new Error(`There is no browser to drive. Install one with \`npx playwright-core install chromium\`, or point PLAYWRIGHT_CHROMIUM_EXECUTABLE at Chrome or Chromium.\n${last?.message ?? ""}`);
}

/**
 * The pretend `chrome.runtime` inside the page. `sendMessage` hands each request to the test (`__warden_request`) and resolves with the
 * answer. `onMessage` keeps the listeners the panel adds, and `__warden_send(event)` calls them: the way the background pushes an event.
 */
const BACKEND = `(() => {
  const listeners = new Set();
  window.chrome = window.chrome ?? {};
  window.chrome.runtime = {
    sendMessage: (request) => window.__warden_request(request),
    onMessage: {
      addListener: (fn) => listeners.add(fn),
      removeListener: (fn) => listeners.delete(fn),
    },
  };
  window.__warden_send = (event) => { for (const fn of [...listeners]) fn(event); };
  window.__warden_listeners = () => listeners.size;
})();`;

/**
 * Opens the panel with `handlers` answering the background: a request `type` to a value, or to a function of the request (that may return
 * a promise). A `type` with no handler is NOT answered with a guess: it is recorded in `semHandler` and answered `{ ok: false }`, and a test
 * asserts `semHandler` empty, so a request nobody planned for fails the test instead of passing on a made-up reply. `language` and `theme`
 * are saved before the page loads (`warden.lang`, `warden-theme`), so the panel does not follow the machine running the test.
 * Returns the page, every request made (`calls`: the request objects), the types with no handler, the requests to anything outside
 * 127.0.0.1 (`externos`, all aborted) and the errors the page raised that nothing caught (`errors`).
 */
export async function openPanel(browser, app, { handlers = {}, language = "en", theme = "light", locale = "en-US" } = {}) {
  const context = await browser.newContext({ colorScheme: theme === "dark" ? "dark" : "light", locale, viewport: { width: 420, height: 800 } });
  await context.addInitScript(
    ([lang, thm]) => {
      try {
        if (!localStorage.getItem("warden.lang")) localStorage.setItem("warden.lang", lang);
        if (!localStorage.getItem("warden-theme")) localStorage.setItem("warden-theme", thm);
      } catch {}
    },
    [language, theme],
  );
  const externos = [];
  await context.route("**/*", (route) => {
    const { hostname } = new URL(route.request().url());
    if (hostname === "127.0.0.1") return route.continue();
    externos.push(route.request().url());
    return route.abort();
  });
  const page = await context.newPage();
  const calls = [];
  const semHandler = [];
  const errors = [];
  page.on("pageerror", (err) => errors.push(err.message));
  await page.exposeFunction("__warden_request", async (request) => {
    calls.push(request);
    const handler = handlers[request?.type];
    if (handler === undefined) {
      semHandler.push(request?.type);
      return { ok: false, error: `no handler for ${request?.type}` };
    }
    return typeof handler === "function" ? handler(request) : handler;
  });
  await page.addInitScript(BACKEND);
  await page.goto(app.url);
  return {
    context,
    page,
    calls,
    semHandler,
    externos,
    errors,
    /** Pushes an event as the background would (`chrome.runtime.onMessage`). */
    send: (event) => page.evaluate((e) => window.__warden_send(e), event),
    /** How many `onMessage` listeners the panel has added right now. */
    listeners: () => page.evaluate(() => window.__warden_listeners()),
  };
}

const screensDir = () => process.env.WARDEN_E2E_SCREENS ?? path.join(extensionRoot, "e2e-screens");

/**
 * Photographs the page as `<name>.png` for someone to look at afterwards (the CI uploads the folder as an artifact, always). Call it once
 * the screen is ready. It never fails the test: a picture is for the eye, the assertions stay on text. Only invented data may be on screen.
 */
export async function snap(page, name) {
  try {
    fs.mkdirSync(screensDir(), { recursive: true });
    await page.screenshot({ path: path.join(screensDir(), `${name}.png`), fullPage: true });
  } catch (err) {
    console.warn(`snap(${name}) failed: ${err.message}`);
  }
}
