// Drives the real /admin page in jsdom: dashboard, an action, a resumable
// upload with pause/resume, and a restore from the backups table.
// Env: JSDOM_DIR (dir with node_modules/jsdom), ADMIN_URL, ADMIN_PW, WORK.
const { JSDOM } = require(process.env.JSDOM_DIR + "/node_modules/jsdom");
const base = process.env.ADMIN_URL;
const auth = "Basic " + Buffer.from("admin:" + process.env.ADMIN_PW).toString("base64");
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function until(fn, what, ms = 300000) {
  const end = Date.now() + ms;
  while (Date.now() < end) { try { const v = fn(); if (v) return v; } catch (e) { /* not yet */ } await sleep(150); }
  throw new Error("timeout waiting for " + what);
}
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
  const html = await (await fetch(base, { headers: { Authorization: auth } })).text();
  const dom = new JSDOM(html, {
    url: base, runScripts: "dangerously", pretendToBeVisual: true,
    beforeParse(w) {
      w.fetch = (u, o = {}) => fetch(new URL(u, base), { ...o, headers: { ...(o.headers || {}), Authorization: auth } });
      const open = w.XMLHttpRequest.prototype.open, send = w.XMLHttpRequest.prototype.send;
      w.XMLHttpRequest.prototype.open = function (...a) { this.__url = a[1]; open.apply(this, a); this.setRequestHeader("Authorization", auth); };
      // Press Pause while the second chunk is in flight (deterministic,
      // unlike racing a fast local upload).
      w.XMLHttpRequest.prototype.send = function (...a) {
        send.apply(this, a);
        if (w.__pauseOnSecondChunk && /offset=[1-9]/.test(this.__url)) { w.__pauseOnSecondChunk = false; w.document.getElementById("up-pause").click(); }
      };
      w.prompt = () => w.__answer; w.confirm = () => true; w.alert = (m) => { console.log("ALERT:", m); w.__alert = m; };
    },
  });
  const w = dom.window, d = w.document, $ = (id) => d.getElementById(id);
  const click = (label) => [...d.querySelectorAll("button")].find((b) => b.textContent === label).click();

  await until(() => /running/.test($("hdr-status").textContent), "dashboard status");
  console.log("header:", $("hdr-status").textContent, "|", $("hdr-version").textContent);
  await until(() => d.querySelectorAll("#action-groups .card").length >= 4, "action cards");
  console.log("action groups:", [...d.querySelectorAll("#action-groups h3")].map((h) => h.textContent).join(", "));
  console.log("settings fields:", d.querySelectorAll("#settings-form [name]").length);

  // An action from the Actions tab shows up in Jobs with its log.
  click("FoundryVTT status");
  await until(() => /FoundryVTT status — done/.test($("log-title").textContent), "info job");
  console.log("job log:", $("log").textContent.trim().split("\n").pop());

  // Upload two chunks (64 MiB + rest) with a pause in between.
  const name = "jsdom_upload.tar";
  const buf = tarWithWorld("jsdom", 70 * 1024 * 1024);
  const file = new w.File([buf], name);
  const input = $("up-file");
  Object.defineProperty(input, "files", { value: [file], configurable: true });
  input.dispatchEvent(new w.Event("change"));
  w.__pauseOnSecondChunk = true;
  $("up-start").click();
  await until(() => /^Paused/.test($("up-status").textContent), "pause");
  console.log("paused:", $("up-status").textContent);
  input.dispatchEvent(new w.Event("change"));
  await until(() => /partial upload/.test($("up-status").textContent), "resume hint");
  $("up-start").click();
  await until(() => /^Uploaded/.test($("up-status").textContent), "upload");
  console.log("uploaded:", $("up-status").textContent);

  // Restore it from the backups table, typing the file name.
  await until(() => [...d.querySelectorAll("#bk-rows a")].some((a) => a.textContent === name), "backup row");
  const row = [...d.querySelectorAll("#bk-rows tr")].find((tr) => tr.querySelector("a") && tr.querySelector("a").textContent === name);
  [...row.querySelectorAll("button")].find((b) => b.textContent === "Restore").click();
  await until(() => !$("rs-panel").hidden && $("rs-to").options.length > 0, "restore panel");
  console.log("restore targets:", [...$("rs-to").options].map((o) => o.value).join(","));
  $("rs-backup-first").checked = false;
  w.__answer = "wrong";
  $("rs-go").click();
  await until(() => w.__alert, "refused confirmation");
  w.__answer = name;
  $("rs-go").click();
  await until(() => /Restore jsdom_upload\.tar — done/.test($("log-title").textContent), "restore job", 600000);
  console.log("restore:", $("log-title").textContent);
  // Delete it again so later steps see the original listing.
  w.__answer = name;
  [...row.querySelectorAll("button")].find((b) => b.textContent === "Delete").click();
  await until(() => /Delete backup jsdom_upload\.tar — done/.test($("log-title").textContent), "delete job");
  console.log("OK");
  process.exit(0);
})().catch((e) => { console.error("FAIL:", e.message); process.exit(1); });
