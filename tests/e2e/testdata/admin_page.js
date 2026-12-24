// Drives the real /admin page in Chromium with Playwright, the way a user
// does: log in, run an action, upload a backup with pause and resume,
// restore it, and visit every tab. A real browser also checks what jsdom
// could not: the CSP, the fonts and the layout (a screenshot per tab).
//
// Env: PLAYWRIGHT_DIR (dir with node_modules/playwright; browsers in
// $PLAYWRIGHT_DIR/browsers unless PLAYWRIGHT_BROWSERS_PATH is set),
// ADMIN_URL, ADMIN_PW, BACKUPS_PW, WORK (scratch files), SCREENS
// (screenshot directory, default $WORK/screens).
const fs = require("fs");
const path = require("path");
process.env.PLAYWRIGHT_BROWSERS_PATH ||= path.join(process.env.PLAYWRIGHT_DIR, "browsers");
const { chromium } = require(path.join(process.env.PLAYWRIGHT_DIR, "node_modules", "playwright"));

const base = process.env.ADMIN_URL;
const screens = process.env.SCREENS || path.join(process.env.WORK, "screens");

function tarWithWorld(world, size) {
  // Minimal ustar archive: source/Data/worlds/<world>/blob.bin
  const header = (name, len, type) => {
    const h = Buffer.alloc(512);
    h.write(name, 0); h.write("0000644\0", 100); h.write("0000000\0", 108); h.write("0000000\0", 116);
    h.write(len.toString(8).padStart(11, "0") + "\0", 124); h.write("00000000000\0", 136);
    h.write("        ", 148); h.write(type, 156); h.write("ustar\0", 257); h.write("00", 263);
    let sum = 0; for (const b of h) sum += b;
    h.write(sum.toString(8).padStart(6, "0") + "\0 ", 148);
    return h;
  };
  const body = Buffer.alloc(size, 7);
  const pad = Buffer.alloc((512 - (size % 512)) % 512);
  return Buffer.concat([
    header("source/Data/", 0, "5"), header("source/Data/worlds/", 0, "5"),
    header("source/Data/worlds/" + world + "/", 0, "5"),
    header("source/Data/worlds/" + world + "/blob.bin", size, "0"), body, pad, Buffer.alloc(1024),
  ]);
}

(async () => {
  fs.mkdirSync(screens, { recursive: true });
  const browser = await chromium.launch();
  const context = await browser.newContext({
    // send: "always" puts the credentials on every request instead of
    // answering nginx's 401: routed (intercepted) requests, such as the
    // upload chunks below, do not get the challenge retried.
    httpCredentials: { username: "admin", password: process.env.ADMIN_PW, origin: new URL(base).origin, send: "always" },
    viewport: { width: 1400, height: 950 },
  });
  const page = await context.newPage();
  page.setDefaultTimeout(60000);

  // Problems only a real browser shows.
  const problems = [];
  page.on("pageerror", (e) => problems.push("uncaught: " + e.message));
  page.on("console", (m) => { if (/Content.Security.Policy/i.test(m.text())) problems.push("CSP: " + m.text()); });
  page.on("dialog", (d) => { problems.push("native dialog used: " + d.message()); d.dismiss().catch(() => {}); });

  // waitFor polls fn in the page until it returns something truthy.
  const waitFor = async (fn, what, ms = 300000, arg) => {
    try { return await page.waitForFunction(fn, arg, { timeout: ms, polling: 150 }); }
    catch (e) {
      // Say what the page shows instead, and keep a picture of it.
      const shown = await page.evaluate(() => {
        const tab = document.querySelector("section.tab.on");
        return (tab ? tab.innerText : document.body.innerText).replace(/\s+/g, " ").slice(0, 800);
      }).catch((err) => "? (" + err.message.split("\n")[0] + ")");
      await page.screenshot({ path: path.join(screens, "timeout.png"), fullPage: true }).catch(() => {});
      throw new Error("timeout waiting for " + what + "; the page shows: " + shown);
    }
  };
  const text = (sel) => page.locator(sel).first().textContent();
  const button = (scope, name) => page.locator(scope).getByRole("button", { name, exact: true }).first();
  let shot = 0;
  const snap = (name) => page.screenshot({ path: path.join(screens, `${String(++shot).padStart(2, "0")}-${name}.png`), fullPage: true });
  const tab = async (name) => {
    await page.click(`#tabs button[data-tab=${name}]`);
    await page.waitForTimeout(300);
    await snap(name);
  };
  const modalOpen = (what) => waitFor(() => document.getElementById("modal").className.includes("on"), what);

  await page.goto(base);
  await waitFor(() => /running/.test(document.getElementById("hdr-status").textContent), "dashboard status");
  console.log("header:", await text("#hdr-status"), "|", await text("#hdr-version"));
  await tab("dash");

  // The page's own fonts are loaded from /admin/vendor/.
  const fonts = await page.evaluate(async () => {
    await document.fonts.ready;
    return [...document.fonts].filter((f) => f.status === "loaded").map((f) => f.family.replace(/"/g, ""));
  });
  for (const want of ["Signika", "Amiri", "Cinzel", "Font Awesome Free"]) {
    if (!fonts.includes(want)) throw new Error(want + " not loaded: " + fonts);
  }
  console.log("fonts:", [...new Set(fonts)].join(", "));

  // An action from "All commands" shows up in Jobs with its log.
  await tab("actions");
  await waitFor(() => document.querySelectorAll("#action-groups .card").length >= 4, "action cards");
  console.log("action groups:", (await page.locator("#action-groups h3").allTextContents()).join(", "));
  await button("#tab-actions", "FoundryVTT status").click();
  await waitFor(() => /FoundryVTT status — done/.test(document.getElementById("log-title").textContent), "info job");
  console.log("job log:", (await text("#log")).trim().split("\n").pop());

  // Upload with Pause and resume. The upload is slowed down in Chromium
  // (DevTools network throttling) so Pause lands while the chunk is in
  // flight; resuming asks the server what it kept and continues from there.
  // The file stays below one 64 MiB chunk: with the DevTools Network domain
  // on, Chromium hands every request body to Playwright, and a 64 MiB one
  // exhausts the memory of a small CI host. Uploads of several chunks, with
  // their offsets, are covered through the API in TestEndToEnd/admin-web.
  await tab("backups");
  const name = "browser_upload.tar";
  const file = path.join(process.env.WORK, name);
  fs.writeFileSync(file, tarWithWorld("browser", 6 * 1024 * 1024));
  const cdp = await context.newCDPSession(page);
  const throttle = (bytesPerSecond) => cdp.send("Network.emulateNetworkConditions",
    { offline: false, latency: 0, downloadThroughput: -1, uploadThroughput: bytesPerSecond });
  await cdp.send("Network.enable", { maxPostDataSize: 0 });
  await throttle(256 * 1024); // about 25 s for the file
  const inFlight = page.waitForRequest((r) => r.method() === "PUT" && r.url().includes("/admin/api/uploads/"));
  await page.setInputFiles("#up-file", file);
  await page.click("#up-start");
  await inFlight;
  await page.waitForTimeout(1500);
  await page.click("#up-pause");
  await waitFor(() => /^Paused/.test(document.getElementById("up-status").textContent), "pause", 30000);
  console.log("paused:", await text("#up-status"));
  await throttle(-1);
  await page.setInputFiles("#up-file", file);
  await page.click("#up-start");
  await waitFor(() => /^Uploaded/.test(document.getElementById("up-status").textContent), "upload", 120000);
  console.log("uploaded:", await text("#up-status"));
  fs.unlinkSync(file);

  // Restore it from the backups table: the dialog shows the command and
  // only enables the button once the file name is typed.
  const row = page.locator("#bk-rows tr", { has: page.locator("a", { hasText: name }) });
  await row.waitFor();
  await row.getByRole("button", { name: "Restore", exact: true }).click();
  await waitFor(() => !document.getElementById("rs-panel").hidden && document.getElementById("rs-to").options.length > 0, "restore panel");
  console.log("restore targets:", await page.$eval("#rs-to", (s) => [...s.options].map((o) => o.value).join(",")));
  await page.uncheck("#rs-backup-first");
  await page.click("#rs-go");
  await modalOpen("restore dialog");
  const cmd = await text("#modal .cmd");
  console.log("dialog command:", cmd);
  if (!cmd.startsWith("vttctl -y restore " + name)) throw new Error("unexpected command " + cmd);
  await page.fill("#modal-confirm", "wrong");
  if (!(await page.isDisabled("#modal-ok"))) throw new Error("wrong confirmation accepted");
  await page.fill("#modal-confirm", name);
  if (await page.isDisabled("#modal-ok")) throw new Error("right confirmation refused");
  await page.click("#modal-ok");
  await waitFor((n) => document.getElementById("log-title").textContent.includes("Restore " + n + " — done"), "restore job", 600000, name);
  console.log("restore:", await text("#log-title"));
  // Delete it again so later steps see the original listing.
  await tab("backups");
  await row.getByRole("button", { name: "Delete", exact: true }).click();
  await modalOpen("delete dialog");
  await page.fill("#modal-confirm", name);
  await page.click("#modal-ok");
  await waitFor((n) => document.getElementById("log-title").textContent.includes("Delete backup " + n + " — done"), "delete job", 300000, name);

  // Releases: one row per version, with the default marked.
  await tab("releases");
  await waitFor(() => document.querySelectorAll("#rel-rows tr .badge").length === 1, "releases table");
  console.log("releases:", (await page.$$eval("#rel-rows tr", (rows) => rows.map((tr) => tr.cells[0].textContent))).join(", "));

  // HTTPS: the current mode and the setup form are shown; the Cloudflare
  // and "Disable HTTPS" modes show the HTTP port fields.
  const hidden = (ids) => page.evaluate((list) => list.map((id) => document.getElementById(id).hidden), ids);
  await tab("https");
  await waitFor(() => /external|managed|off/.test(document.getElementById("tr-current").textContent), "https tab");
  console.log("https:", (await text("#tr-current")).replace(/\s+/g, " ").slice(0, 120));
  await page.check("input[name=tr-mode][value=cloudflare]");
  let [plain, cfSteps, external, offHTTPS] = await hidden(["tr-plain", "tr-cf-steps", "tr-external", "tr-offhttps-v"]);
  if (plain || cfSteps || !external) throw new Error("cloudflare mode fields");
  await page.fill("#tr-port", "8443");
  if (!/does not proxy/.test(await text("#tr-port-help"))) throw new Error("non-Cloudflare port not flagged");
  await page.check("input[name=tr-mode][value=off]");
  [plain, cfSteps, external, offHTTPS] = await hidden(["tr-plain", "tr-cf-steps", "tr-external", "tr-offhttps-v"]);
  if (plain || !cfSteps || offHTTPS) throw new Error("off mode fields");

  // Settings show help for every key, and the Cloudflare address list.
  await tab("settings");
  const [helps, fields] = await page.evaluate(() => [document.querySelectorAll("#settings-form .help").length, document.querySelectorAll("#settings-form [name]").length]);
  if (helps < fields) throw new Error("settings without help");
  console.log("settings fields:", fields);
  await waitFor(() => document.getElementById("cf-list").value.includes("173.245.48.0/20"), "cloudflare list");
  console.log("cloudflare:", (await text("#cf-info")).replace(/\s+/g, " ").slice(0, 100));

  // Server: upgrades, service and reboot; rebooting needs the typed word.
  await tab("server");
  for (const label of ["Upgrade vttctl and /admin", "Restart /admin", "Install the service", "Reboot the server"]) {
    if (!(await button("#tab-server", label).isVisible())) throw new Error("server tab lacks " + label);
  }
  await button("#tab-server", "Reboot the server").click();
  await modalOpen("reboot dialog");
  if (!(await page.isDisabled("#modal-ok")) || !/system reboot/.test(await text("#modal .cmd"))) throw new Error("reboot without confirmation");
  await page.click("#modal-cancel");

  // Dev tab and the terminal commands.
  await tab("dev");
  await waitFor(() => /DEV_ENABLED|yes/.test(document.getElementById("dev-info").textContent), "dev tab");
  console.log("dev:", await text("#dev-state"));
  await tab("terminal");
  const terms = await page.locator("#term-acts button").allTextContents();
  if (terms.length < 3) throw new Error("terminal commands: " + terms);
  console.log("terminals:", terms.join(", "));

  // Troubleshoot from the page: the report lists every step.
  await tab("troubleshoot");
  await page.uncheck("#ts-shot-on");
  await page.click("#ts-run");
  await waitFor(() => document.querySelectorAll("#ts-steps li .pill").length >= 5 && !document.getElementById("ts-run").disabled, "troubleshoot report");
  console.log("troubleshoot:", await text("#ts-state"), "|", (await page.locator("#ts-steps strong").allTextContents()).join(", "));

  // /backups password: mismatches are caught before anything runs, then
  // the same password is set again through a confirmed job.
  await tab("backups");
  await page.fill("#bkpw-1", process.env.BACKUPS_PW);
  await page.fill("#bkpw-2", "different-password-123");
  await page.click("#bkpw-form button[type=submit]");
  if (!/do not match/.test(await text("#bkpw-msg"))) throw new Error("mismatch not reported: " + (await text("#bkpw-msg")));
  await page.fill("#bkpw-2", process.env.BACKUPS_PW);
  await page.click("#bkpw-form button[type=submit]");
  await modalOpen("password dialog");
  if ((await text("#modal .cmd")).includes(process.env.BACKUPS_PW)) throw new Error("password shown in the command");
  await page.click("#modal-ok");
  await waitFor(() => /Password changed/.test(document.getElementById("bkpw-msg").textContent), "password job", 120000);
  console.log("backups password:", await text("#bkpw-msg"));

  // Logs: vttctl.log first, then FoundryVTT's container from the Server tab.
  await tab("logs");
  await waitFor(() => document.getElementById("lg-source").value === "vttctl" && /\] \[(INFO|WARN|ERROR)\] \[/.test(document.getElementById("lg-text").textContent), "vttctl.log");
  console.log("log sources:", await page.$eval("#lg-source", (s) => [...s.options].map((o) => o.value).join(", ")));
  await page.selectOption("#lg-level", "ERROR");
  await waitFor(() => !/\] \[INFO\] \[/.test(document.getElementById("lg-text").textContent), "level filter");
  await tab("server");
  await page.click("#srv-logs");
  // Opening a log clears the ERROR filter left from vttctl.log.
  await waitFor(() => document.getElementById("lg-source").value === "container:foundryvtt_prod:app" && document.getElementById("lg-level").value === "" && /Foundry/i.test(document.getElementById("lg-text").textContent), "FoundryVTT container log");
  const href = await page.$eval("#lg-download", (a) => a.href);
  if (!/source=container%3Afoundryvtt_prod%3Aapp&download=1$/.test(href)) throw new Error("download link " + href);
  console.log("app log:", await text("#lg-info"));
  await snap("logs-app");

  if (problems.length) throw new Error(problems.join("\n"));
  console.log("OK");
  await browser.close();
})().catch((e) => { console.error("FAIL:", e.message); process.exit(1); });
