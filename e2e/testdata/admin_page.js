// Drives the real /admin page in jsdom: dashboard, an action, a resumable
// upload with pause/resume, and a restore from the backups table.
// Env: JSDOM_DIR (dir with node_modules/jsdom), ADMIN_URL, ADMIN_PW,
// BACKUPS_PW, WORK.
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
      // The page must not use the browser's blocking dialogs.
      w.prompt = w.confirm = w.alert = (m) => { throw new Error("native dialog used: " + m); };
    },
  });
  const w = dom.window, d = w.document, $ = (id) => d.getElementById(id);
  const type = (input, value) => { input.value = value; input.dispatchEvent(new w.Event("input")); };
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

  // Restore it from the backups table: the dialog shows the command and
  // only enables the button once the file name is typed.
  await until(() => [...d.querySelectorAll("#bk-rows a")].some((a) => a.textContent === name), "backup row");
  const row = () => [...d.querySelectorAll("#bk-rows tr")].find((tr) => tr.querySelector("a") && tr.querySelector("a").textContent === name);
  [...row().querySelectorAll("button")].find((b) => b.textContent === "Restore").click();
  await until(() => !$("rs-panel").hidden && $("rs-to").options.length > 0, "restore panel");
  console.log("restore targets:", [...$("rs-to").options].map((o) => o.value).join(","));
  $("rs-backup-first").checked = false;
  $("rs-go").click();
  await until(() => $("modal").className.includes("on") && $("modal-confirm"), "restore dialog");
  const cmd = d.querySelector("#modal .cmd").textContent;
  console.log("dialog command:", cmd);
  if (!cmd.startsWith("vttctl -y restore " + name)) throw new Error("unexpected command " + cmd);
  type($("modal-confirm"), "wrong");
  if (!$("modal-ok").disabled) throw new Error("wrong confirmation accepted");
  type($("modal-confirm"), name);
  if ($("modal-ok").disabled) throw new Error("right confirmation refused");
  $("modal-ok").click();
  await until(() => /Restore jsdom_upload\.tar — done/.test($("log-title").textContent), "restore job", 600000);
  console.log("restore:", $("log-title").textContent);
  // Delete it again so later steps see the original listing.
  w.vttctlAdmin.showTab("backups");
  [...row().querySelectorAll("button")].find((b) => b.textContent === "Delete").click();
  await until(() => $("modal").className.includes("on") && $("modal-confirm"), "delete dialog");
  type($("modal-confirm"), name);
  $("modal-ok").click();
  await until(() => /Delete backup jsdom_upload\.tar — done/.test($("log-title").textContent), "delete job");

  // Releases: one row per version, with the default marked.
  w.vttctlAdmin.showTab("releases");
  await until(() => d.querySelectorAll("#rel-rows tr .badge").length === 1, "releases table");
  console.log("releases:", [...d.querySelectorAll("#rel-rows tr")].map((tr) => tr.cells[0].textContent).join(", "));

  // HTTPS: the current mode and the setup form are shown.
  w.vttctlAdmin.showTab("https");
  await until(() => /external|managed|off/.test($("tr-current").textContent), "https tab");
  console.log("https:", $("tr-current").textContent.replace(/\s+/g, " ").slice(0, 120));

  // The Cloudflare and "Disable HTTPS" modes show the HTTP port fields.
  d.querySelector("input[name=tr-mode][value=cloudflare]").click();
  d.querySelector("input[name=tr-mode][value=cloudflare]").dispatchEvent(new w.Event("change"));
  if ($("tr-plain").hidden || $("tr-cf-steps").hidden || !$("tr-external").hidden) throw new Error("cloudflare mode fields");
  type($("tr-port"), "8443");
  if (!/does not proxy/.test($("tr-port-help").textContent)) throw new Error("non-Cloudflare port not flagged");
  d.querySelector("input[name=tr-mode][value=off]").click();
  d.querySelector("input[name=tr-mode][value=off]").dispatchEvent(new w.Event("change"));
  if ($("tr-plain").hidden || !$("tr-cf-steps").hidden || $("tr-offhttps-v").hidden) throw new Error("off mode fields");

  // Settings show help for every key, and the Cloudflare address list.
  if (d.querySelectorAll("#settings-form .help").length < d.querySelectorAll("#settings-form [name]").length) throw new Error("settings without help");
  await until(() => $("cf-list").value.includes("173.245.48.0/20"), "cloudflare list");
  console.log("cloudflare:", $("cf-info").textContent.replace(/\s+/g, " ").slice(0, 100));

  // Server: upgrades, service and reboot; rebooting needs the typed word.
  w.vttctlAdmin.showTab("server");
  for (const label of ["Upgrade vttctl and /admin", "Restart /admin", "Install the service", "Reboot the server"]) {
    if (![...d.querySelectorAll("#tab-server button")].some((b) => b.textContent === label)) throw new Error("server tab lacks " + label);
  }
  click("Reboot the server");
  await until(() => $("modal").className.includes("on") && $("modal-confirm"), "reboot dialog");
  if (!$("modal-ok").disabled || !/system reboot/.test(d.querySelector("#modal .cmd").textContent)) throw new Error("reboot without confirmation");
  $("modal-cancel").click();

  // Dev tab and the terminal commands.
  w.vttctlAdmin.showTab("dev");
  await until(() => /DEV_ENABLED|yes/.test($("dev-info").textContent), "dev tab");
  console.log("dev:", $("dev-state").textContent);
  const terms = [...d.querySelectorAll("#term-acts button")].map((b) => b.textContent);
  if (terms.length < 3) throw new Error("terminal commands: " + terms);
  console.log("terminals:", terms.join(", "));

  // Troubleshoot from the page: the report lists every step.
  w.vttctlAdmin.showTab("troubleshoot");
  $("ts-shot-on").checked = false;
  $("ts-run").click();
  await until(() => d.querySelectorAll("#ts-steps li .pill").length >= 5 && !$("ts-run").disabled, "troubleshoot report", 300000);
  console.log("troubleshoot:", $("ts-state").textContent, "|", [...d.querySelectorAll("#ts-steps strong")].map((s) => s.textContent).join(", "));

  // /backups password: mismatches are caught before anything runs, then
  // the same password is set again through a confirmed job.
  w.vttctlAdmin.showTab("backups");
  type($("bkpw-1"), process.env.BACKUPS_PW); type($("bkpw-2"), "different-password");
  $("bkpw-form").dispatchEvent(new w.Event("submit", { cancelable: true }));
  if (!/do not match/.test($("bkpw-msg").textContent)) throw new Error("mismatch not reported: " + $("bkpw-msg").textContent);
  type($("bkpw-2"), process.env.BACKUPS_PW);
  $("bkpw-form").dispatchEvent(new w.Event("submit", { cancelable: true }));
  await until(() => $("modal").className.includes("on"), "password dialog");
  if (d.querySelector("#modal .cmd").textContent.includes(process.env.BACKUPS_PW)) throw new Error("password shown in the command");
  $("modal-ok").click();
  await until(() => /Password changed/.test($("bkpw-msg").textContent), "password job", 120000);
  console.log("backups password:", $("bkpw-msg").textContent);

  // Logs: vttctl.log first, then FoundryVTT's container from the Server tab.
  d.querySelector("#tabs button[data-tab=logs]").click();
  await until(() => $("lg-source").value === "vttctl" && /\] \[(INFO|WARN|ERROR)\] \[/.test($("lg-text").textContent), "vttctl.log");
  console.log("log sources:", [...$("lg-source").options].map((o) => o.value).join(", "));
  $("lg-level").value = "ERROR"; $("lg-level").dispatchEvent(new w.Event("change"));
  await until(() => !/\] \[INFO\] \[/.test($("lg-text").textContent), "level filter");
  w.vttctlAdmin.showTab("server");
  $("srv-logs").click();
  // Opening a log clears the ERROR filter left from vttctl.log.
  await until(() => $("lg-source").value === "container:foundryvtt_prod:app" && $("lg-level").value === "" && /Foundry/i.test($("lg-text").textContent), "FoundryVTT container log");
  if (!/source=container%3Afoundryvtt_prod%3Aapp&download=1$/.test($("lg-download").href)) throw new Error("download link " + $("lg-download").href);
  console.log("app log:", $("lg-info").textContent);
  console.log("OK");
  process.exit(0);
})().catch((e) => { console.error("FAIL:", e.message); process.exit(1); });
