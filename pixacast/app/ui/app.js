// PixaCast UI: one state object, small targeted DOM updates, no framework.
// Backend contract: see README.md "Commands and events".

if (!window.__TAURI__) {
  const m = await import("./mock.js");
  m.installMock();
}
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (id) => document.getElementById(id);
const DISCOVERY_MS = 4000; // projector search cadence while visible and idle
const HOTSPOT_MS = 8000;
const NOTICE_MS = 8000; // plain (non-error) notices fade after this

const S = {
  info: null,
  prefs: { quality: "balanced", fps: 30, hevc: false, audio: true, window: null },
  hotspot: null, // { state, ssid, passphrase, clients, maxClients, message }
  hotspotBusy: false,
  hotspotError: null, // last hotspot_set failure, shown in the hotspot row
  found: null, // Receiver
  misses: 0, // consecutive discovery rounds without a projector
  rounds: 0,
  phase: "idle", // idle | starting | casting | stopping
  cast: null, // CastInfo
  gen: null, // generation of the cast shown (events of other casts are ignored)
  notice: null, // { text, error }
  windows: [],
  windowsLoaded: false,
};

const QUALITY_BY_MBPS = { 8: "Balanced", 12: "High", 16: "Max" };

// Only touch text that changed: status regions are aria-live, rewriting them re-announces.
function setText(el, t) {
  if (el.textContent !== t) el.textContent = t;
}

// The remembered window, if it is still open (unknown until the list has loaded: trust it).
function castWindow() {
  const w = S.prefs.window;
  if (!w) return null;
  return !S.windowsLoaded || S.windows.includes(w) ? w : null;
}

// ------------------------------------------------------------------------------------- render

function projState() {
  if (S.found || S.phase !== "idle") return "ready";
  const hs = S.hotspot;
  if (hs && hs.state !== "on" && S.rounds > 0) return "nohotspot";
  if (S.rounds === 0 || S.misses < 2) return "searching";
  // Something joined the hotspot but nothing answers: most likely the PixaPlay with its cast screen closed.
  if (hs?.state === "on" && (hs.clients | 0) > 0) return "noanswer";
  return "notfound";
}

function render() {
  const proj = projState();
  document.body.dataset.proj = proj;
  document.body.dataset.phase = S.phase;

  // header state
  const stateText =
    { starting: "Connecting", casting: "Casting", stopping: "Stopping" }[S.phase] ||
    { ready: "Ready", searching: "Searching", notfound: "Not found", noanswer: "Not answering", nohotspot: "Hotspot off" }[proj];
  setText($("state-text"), stateText);

  // projector line
  const hs = S.hotspot;
  let name, sub;
  if (S.phase !== "idle" && S.cast) {
    name = S.cast.name;
    sub = S.phase === "starting" ? `Connecting to ${S.cast.ip}` : S.phase === "stopping" ? "Stopping the cast" : `Showing on ${S.cast.ip}`;
  } else if (proj === "ready") {
    name = S.found.name;
    sub = S.found.busy ? `${S.found.ip}, busy with another cast` : `${S.found.ip}, ready`;
  } else if (proj === "searching") {
    name = "Searching for the projector";
    sub = "Looking on the laptop hotspot and this network.";
  } else if (proj === "nohotspot") {
    name = "Projector not found";
    sub = hs?.state === "unavailable" ? hs.message || "Mobile hotspot isn't available on this connection." : "Turn on the laptop hotspot so the PixaPlay can join it.";
  } else if (proj === "noanswer") {
    name = "Projector not answering";
    sub = "The PixaPlay is on the hotspot. Wake it with the remote and open PixaCast on it.";
  } else {
    name = "Projector not found";
    sub = "Join the laptop hotspot on the PixaPlay."; // the pulsing dot says it keeps searching
  }
  setText($("proj-name"), name);
  setText($("proj-sub"), sub);

  // hotspot row
  const t = $("hs-toggle");
  t.checked = hs?.state === "on" || hs?.state === "changing";
  t.disabled = !hs || hs.state === "unavailable" || S.hotspotBusy || S.phase !== "idle";
  t.closest(".switch").classList.toggle("busy", S.hotspotBusy || hs?.state === "changing");
  let hsSub = "Checking";
  if (hs) {
    if (S.hotspotBusy) hsSub = t.checked ? "Turning on" : "Turning off";
    else if (S.hotspotError) hsSub = S.hotspotError;
    else if (hs.state === "unavailable") hsSub = "Unavailable";
    else if (hs.state === "changing") hsSub = "Switching";
    else if (hs.state === "on" && S.phase !== "idle") hsSub = `${hs.ssid}, in use by the cast`;
    else if (hs.state === "on") hsSub = hs.clients === 1 ? `${hs.ssid}, 1 device joined` : `${hs.ssid}, ${hs.clients} devices joined`;
    else hsSub = "Off";
  }
  const hsEl = $("hs-sub");
  setText(hsEl, hsSub);
  hsEl.title = hsSub;
  hsEl.classList.toggle("error", !!S.hotspotError && !S.hotspotBusy);

  // join help: only when we have looked, found nothing and nothing has joined the hotspot yet
  const showJoin = S.phase === "idle" && proj === "notfound" && hs?.state === "on" && !!hs.ssid;
  $("join").hidden = !showJoin;
  if (showJoin) {
    setText($("join-ssid"), hs.ssid);
    setText($("join-pass"), hs.passphrase || "(see Settings > Mobile hotspot)");
    $("copy-pass").hidden = !hs.passphrase;
  }

  // primary button: aria-disabled (not disabled) while there is no projector, so it stays focusable and
  // points at the reason (aria-describedby = proj-sub)
  const b = $("cast");
  const label = { starting: "Connecting…", casting: "Stop casting", stopping: "Stopping…" }[S.phase] || (castWindow() ? "Cast window" : "Cast screen");
  setText($("cast-label"), label);
  b.disabled = S.phase === "starting" || S.phase === "stopping";
  b.setAttribute("aria-disabled", String(S.phase === "idle" && !S.found));
  b.setAttribute("aria-label", label);

  // notice
  const n = $("notice");
  n.hidden = !S.notice;
  if (S.notice) {
    setText(n, S.notice.text);
    n.classList.toggle("error", !!S.notice.error);
  }

  // options vs live strip
  const live = S.phase === "casting" || S.phase === "stopping";
  $("options").hidden = live;
  $("options").inert = S.phase === "starting"; // changes now wouldn't reach this cast
  $("live").hidden = !live;
  renderOptions();
  if (live && S.cast) {
    const c = S.cast;
    const q = QUALITY_BY_MBPS[c.mbps] ?? "Custom";
    setText($("live-what"), `${q} ${c.mbps} Mbps, ${c.fps} fps, ${c.hevc ? "HEVC" : "H.264"}${c.audio ? ", sound" : ""}${c.window ? `, ${c.window}` : ""}`);
  }
  const sc = S.info?.shortcut;
  $("foot").hidden = !sc;
  if (sc && $("foot-keys")._k !== sc) {
    $("foot-keys")._k = sc;
    $("foot-keys").replaceChildren(...sc.split("+").map((k) => Object.assign(document.createElement("kbd"), { textContent: k })));
  }
}

function renderSeg(seg, isChecked) {
  for (const btn of seg.children) {
    const on = isChecked(btn.dataset.v);
    btn.setAttribute("aria-checked", String(on));
    btn.tabIndex = on ? 0 : -1; // one Tab stop per radio group; arrows move inside it
  }
}

function renderOptions() {
  const p = S.prefs;
  renderSeg($("seg-quality"), (v) => v === p.quality);
  renderSeg($("seg-fps"), (v) => +v === p.fps);
  $("opt-audio").checked = !!p.audio;
  const hevcOk = !S.found || S.found.hevc !== false;
  $("opt-hevc").checked = !!p.hevc && hevcOk;
  $("opt-hevc").disabled = !hevcOk;
  $("hevc-label").title = hevcOk ? "Smaller stream at the same quality. Turn off if the picture stutters." : "This projector can't play HEVC.";
  renderSources();
}

function renderSources() {
  const sel = $("opt-source");
  // Never rebuild the list under an open dropdown: Chromium would close it or jump.
  if (document.activeElement === sel) return;
  const titles = [...S.windows];
  const saved = S.prefs.window;
  const closed = !!saved && S.windowsLoaded && !titles.includes(saved);
  if (saved && !titles.includes(saved)) titles.unshift(saved);
  const key = JSON.stringify([titles, saved, closed]);
  if (sel._k === key) return;
  sel._k = key;
  sel.replaceChildren();
  sel.add(new Option("Entire screen", ""));
  if (titles.length) {
    const g = document.createElement("optgroup");
    g.label = "One window";
    for (const t of titles) {
      const short = t.length > 60 ? t.slice(0, 57) + "…" : t;
      const o = new Option(closed && t === saved ? `${short} (closed)` : short, t);
      o.title = t;
      g.appendChild(o);
    }
    sel.add(g);
  }
  sel.value = saved || "";
}

// ---------------------------------------------------------------------------------- live stats

let clockTimer = 0;
function fmtElapsed(ms) {
  const s = Math.max(0, Math.floor(ms / 1000));
  const h = Math.floor(s / 3600), m = Math.floor((s % 3600) / 60), r = s % 60;
  return h ? `${h}:${String(m).padStart(2, "0")}:${String(r).padStart(2, "0")}` : `${m}:${String(r).padStart(2, "0")}`;
}
function tickClock() {
  if (S.cast?.startedAtMs) setText($("elapsed"), fmtElapsed(Date.now() - S.cast.startedAtMs));
}
function startClock() {
  clearInterval(clockTimer);
  tickClock();
  clockTimer = setInterval(tickClock, 1000);
}
function resetStats() {
  for (const id of ["st-fps", "st-mbps", "st-buf", "st-drops", "st-rtt"]) {
    $(id).textContent = "-";
    $(id).classList.remove("warn");
  }
}
const fin = (v) => typeof v === "number" && Number.isFinite(v);
function showStats(s) {
  if (!s) return;
  $("st-fps").textContent = fin(s.fps) ? Math.round(s.fps) : "-";
  $("st-mbps").textContent = fin(s.mbps) ? s.mbps.toFixed(1) : "-";
  $("st-buf").textContent = fin(s.bufferMs) ? s.bufferMs : "-";
  // A buffer falling toward 0 means the Wi-Fi isn't keeping up (PROTOCOL 8.2).
  $("st-buf").classList.toggle("warn", fin(s.bufferMs) && s.bufferMs < 60);
  $("st-drops").textContent = fin(s.drops) ? s.drops : "-";
  $("st-rtt").textContent = !fin(s.rttMs) ? "-" : s.rttMs < 10 ? s.rttMs.toFixed(1) : Math.round(s.rttMs);
}

// --------------------------------------------------------------------------------- backend calls

async function refreshHotspot() {
  const before = S.hotspot?.state;
  try {
    S.hotspot = await invoke("hotspot_status");
  } catch (e) {
    S.hotspot = { state: "unavailable", message: String(e), ssid: "", passphrase: "", clients: 0 };
  }
  if (S.hotspot.state !== before) S.hotspotError = null;
  render();
}

let discovering = false;
async function discover() {
  if (discovering || S.phase !== "idle") return;
  discovering = true;
  try {
    applyDiscovery(await invoke("discover"));
  } catch {
    /* keep the last result */
  } finally {
    discovering = false;
  }
}

function applyDiscovery(d) {
  if (!d) return;
  const had = !!S.found;
  S.rounds++;
  if (d.found) {
    S.found = d.found;
    S.misses = 0;
  } else {
    S.misses++;
    // Keep a projector we already had through one missed round (Wi-Fi hiccup), drop it after two.
    if (S.misses >= 2) S.found = null;
  }
  // The projector came or went: an old error is about a situation that no longer exists.
  if (had !== !!S.found && S.notice?.error && S.phase === "idle") S.notice = null;
  render();
}

async function loadWindows() {
  try {
    S.windows = await invoke("list_windows");
    S.windowsLoaded = true;
    render();
  } catch {
    /* keep the old list */
  }
}

// Saves run one after another, so two quick clicks can't land in the file in reverse order.
let saving = Promise.resolve();
let saveSeq = 0;
function savePrefs() {
  const prefs = { ...S.prefs };
  const seq = ++saveSeq;
  saving = saving.then(async () => {
    try {
      const p = await invoke("set_prefs", { prefs });
      if (seq === saveSeq) S.prefs = p;
    } catch (e) {
      setNotice(String(e), true);
    }
  });
}

let noticeTimer = 0;
function setNotice(text, error = false) {
  clearTimeout(noticeTimer);
  S.notice = text ? { text, error } : null;
  if (text && !error) noticeTimer = setTimeout(() => S.notice?.text === text && setNotice(null), NOTICE_MS);
  render();
}

// Ask for the user's eye (taskbar flash) when something needs doing and the window isn't in front.
function attention() {
  invoke("app_attention").catch(() => {});
}

async function startCast() {
  if (!S.found || S.phase !== "idle") return;
  S.phase = "starting";
  S.gen = null;
  S.cast = { name: S.found.name, ip: S.found.ip, startedAtMs: null, mbps: 0, fps: S.prefs.fps };
  setNotice(null);
  try {
    const info = await invoke("cast_start", {
      options: {
        ip: S.found.ip,
        name: S.found.name,
        quality: S.prefs.quality,
        fps: S.prefs.fps,
        hevc: !!S.prefs.hevc && S.found.hevc !== false,
        audio: S.prefs.audio,
        window: castWindow(),
      },
    });
    onStarted(info);
  } catch (e) {
    if (S.phase === "starting") {
      S.phase = "idle";
      S.cast = null;
    }
    setNotice(String(e), true);
  }
}

// Tauri doesn't order events against command replies: remember which casts already ended.
const endedGens = new Set();

function onStarted(info) {
  if (!info || endedGens.has(info.gen)) return; // ended before its start reply arrived
  if (S.gen === info.gen && (S.phase === "casting" || S.phase === "stopping")) return; // already shown
  S.cast = info;
  S.gen = info.gen;
  S.phase = "casting";
  S.notice = null;
  resetStats();
  startClock();
  render();
}

async function stopCast() {
  if (S.phase !== "casting") return;
  S.phase = "stopping";
  render();
  try {
    await invoke("cast_stop");
    // cast-ended normally arrives on its own; if the backend has nothing running any more (the event
    // was lost, or it already ended), don't sit in "Stopping…".
    const st = await invoke("cast_status");
    if (S.phase === "stopping" && !(st?.casting && st.info?.gen === S.gen)) {
      onEnded({ gen: S.gen, kind: "user", actionable: false, message: "Cast stopped." });
    }
  } catch (e) {
    if (S.phase === "stopping") S.phase = "casting"; // let Stop be pressed again
    setNotice(String(e), true);
  }
}

function onEnded(e) {
  if (!e) return;
  if (e.gen != null) {
    if (endedGens.has(e.gen)) return;
    endedGens.add(e.gen);
    if (S.gen != null && e.gen !== S.gen) return; // an older cast
  }
  clearInterval(clockTimer);
  S.phase = "idle";
  S.cast = null;
  S.gen = null;
  const error = e.actionable ?? e.kind === "error";
  setNotice(e.message, error);
  if (error) attention();
  setTimeout(discover, 300);
}

// ------------------------------------------------------------------------------------- actions

const actions = {
  async cast() {
    if (S.phase === "casting") await stopCast();
    else await startCast();
  },
  quality(el) {
    S.prefs.quality = el.dataset.v;
    renderOptions();
    savePrefs();
  },
  fps(el) {
    S.prefs.fps = +el.dataset.v;
    renderOptions();
    savePrefs();
  },
  "copy-pass": async (el) => {
    const pass = S.hotspot?.passphrase || "";
    let ok = true;
    try {
      await navigator.clipboard.writeText(pass);
    } catch {
      const r = document.createRange();
      r.selectNodeContents($("join-pass"));
      getSelection().removeAllRanges();
      getSelection().addRange(r);
      ok = document.execCommand("copy");
      if (ok) getSelection().removeAllRanges(); // else leave it selected for Ctrl+C
    }
    const span = el.querySelector("span");
    span.textContent = ok ? "Copied" : "Select and copy";
    setTimeout(() => (span.textContent = "Copy"), 1600);
  },
};

document.addEventListener("click", (e) => {
  const el = e.target.closest("[data-action]");
  if (!el || el.disabled || el.getAttribute("aria-disabled") === "true" || el.tagName === "INPUT") return;
  actions[el.dataset.action]?.(el, e);
});

document.addEventListener("change", async (e) => {
  const el = e.target;
  if (el.id === "opt-audio") {
    S.prefs.audio = el.checked;
    savePrefs();
  } else if (el.id === "opt-hevc") {
    S.prefs.hevc = el.checked;
    savePrefs();
  } else if (el.id === "opt-source") {
    S.prefs.window = el.value || null;
    render();
    savePrefs();
  } else if (el.id === "hs-toggle") {
    const on = el.checked;
    S.hotspotBusy = true;
    S.hotspotError = null;
    render();
    try {
      S.hotspot = await invoke("hotspot_set", { on });
      if (S.notice?.error) S.notice = null;
      if (on) setTimeout(discover, 1500);
    } catch (err) {
      el.checked = !on;
      S.hotspotError = String(err); // shown in the hotspot row, next to the switch
    } finally {
      S.hotspotBusy = false;
      render();
    }
  }
});

// Refresh the window list before the picker can open (not on open: that would rebuild an open dropdown).
document.querySelector(".source").addEventListener("mouseenter", loadWindows);
window.addEventListener("focus", loadWindows);
// Animations that only decorate pause while the window isn't focused (see styles.css "body.away").
const setAway = () => document.body.classList.toggle("away", !document.hasFocus());
window.addEventListener("focus", setAway);
window.addEventListener("blur", setAway);

// Arrow keys inside the segmented controls.
for (const seg of document.querySelectorAll(".seg")) {
  seg.addEventListener("keydown", (e) => {
    if (!["ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown"].includes(e.key)) return;
    const btns = [...seg.children];
    const i = btns.indexOf(document.activeElement);
    const fwd = e.key === "ArrowRight" || e.key === "ArrowDown";
    const next = btns[(i + (fwd ? 1 : btns.length - 1)) % btns.length];
    next.focus();
    next.click();
    e.preventDefault();
  });
}

// This is an app, not a page: no reload, print, find, save, view-source or zoom keys (the shipped build
// also turns them off in WebView2), and no browser context menu except on text worth copying.
document.addEventListener("keydown", (e) => {
  const k = e.key.toLowerCase();
  if (k === "f5" || (e.ctrlKey && k === "r")) {
    e.preventDefault();
    if (!e.repeat) {
      refreshHotspot();
      discover();
    }
  } else if (e.ctrlKey && ["p", "f", "s", "u", "g", "j", "+", "-", "=", "0"].includes(k)) {
    e.preventDefault();
  }
});
document.addEventListener("contextmenu", (e) => {
  if (!e.target.closest("code, b, .notice")) e.preventDefault();
});
document.addEventListener("wheel", (e) => e.ctrlKey && e.preventDefault(), { passive: false });

// --------------------------------------------------------------------------------------- polling

let pollTimer = 0;
let hsTimer = 0;
function schedule() {
  clearInterval(pollTimer);
  clearInterval(hsTimer);
  if (document.hidden) return; // nothing runs while minimised or hidden
  pollTimer = setInterval(() => S.phase === "idle" && discover(), DISCOVERY_MS);
  hsTimer = setInterval(() => S.phase === "idle" && !S.hotspotBusy && refreshHotspot(), HOTSPOT_MS);
}
document.addEventListener("visibilitychange", () => {
  schedule();
  if (!document.hidden) {
    loadWindows();
    if (S.phase === "idle") {
      discover();
      refreshHotspot();
    }
  }
});

// ---------------------------------------------------------------------------------------- start

await listen("cast-stats", (ev) => {
  if (S.phase === "casting" && ev.payload?.gen === S.gen) showStats(ev.payload);
});
await listen("cast-started", (ev) => {
  if (S.phase === "idle" || S.phase === "starting") onStarted(ev.payload);
});
await listen("cast-ended", (ev) => onEnded(ev.payload));
// Shortcut failures (the backend has already brought the window forward).
await listen("cast-error", (ev) => setNotice(String(ev.payload), true));
// The shortcut's own projector search.
await listen("discovery", (ev) => {
  if (!discovering && S.phase === "idle") applyDiscovery(ev.payload);
});

const [info, prefs, status] = await Promise.all([
  invoke("app_info").catch(() => null),
  invoke("get_prefs").catch(() => null),
  invoke("cast_status").catch(() => null),
]);
S.info = info;
if (prefs) S.prefs = prefs;
if (status?.casting && status.info) {
  onStarted(status.info);
  showStats(status.stats);
}
setAway();
render();
requestAnimationFrame(() => requestAnimationFrame(() => invoke("app_ready").catch(() => {})));
refreshHotspot();
discover();
loadWindows();
schedule();
