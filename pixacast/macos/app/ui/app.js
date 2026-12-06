// PixaCast for macOS UI: one state object, small targeted DOM updates, no framework.

if (!window.__TAURI__) {
  const m = await import("./mock.js");
  m.installMock();
}
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (id) => document.getElementById(id);
const DISCOVERY_MS = 4000;
const HOTSPOT_MS = 8000;
const NOTICE_MS = 8000;

const S = {
  info: null,
  prefs: { quality: "balanced", fps: 30, hevc: false, audio: true, window: null },
  hotspot: null,
  hotspotBusy: false,
  hotspotError: null,
  found: null,
  misses: 0,
  rounds: 0,
  phase: "idle",
  cast: null,
  gen: null,
  notice: null,
  windows: [],
  windowsLoaded: false,
};

const QUALITY_BY_MBPS = { 8: "Balanced", 12: "High", 16: "Max" };

function setText(el, t) {
  if (el.textContent !== t) el.textContent = t;
}

function castWindow() {
  const w = S.prefs.window;
  if (!w) return null;
  return !S.windowsLoaded || S.windows.includes(w) ? w : null;
}

function projState() {
  if (S.found || S.phase !== "idle") return "ready";
  const hs = S.hotspot;
  if (S.rounds === 0 || S.misses < 2) return "searching";
  if (hs?.state === "on" && (hs.clients | 0) > 0) return "noanswer";
  if (hs && hs.state !== "on") return "nohotspot";
  return "notfound";
}

function render() {
  const proj = projState();
  document.body.dataset.proj = proj;
  document.body.dataset.phase = S.phase;

  const stateText =
    { starting: "Connecting", casting: "Casting", stopping: "Stopping" }[S.phase] ||
    { ready: "Ready", searching: "Searching", notfound: "Not found", noanswer: "Not answering", nohotspot: "Not found" }[proj];
  setText($("state-text"), stateText);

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
    sub = "Looking on Mac Internet Sharing and this Wi-Fi network.";
  } else if (proj === "nohotspot") {
    name = "Projector not found";
    sub = hs?.message || "Connect your Mac and PixaPlay to the same Wi-Fi, or enable Internet Sharing in System Settings.";
  } else if (proj === "noanswer") {
    name = "Projector not answering";
    sub = "A device joined Internet Sharing. Wake the PixaPlay with the remote and open PixaCast on it.";
  } else {
    name = "Projector not found";
    sub = "Join the same Wi-Fi network or Mac Internet Sharing on the PixaPlay.";
  }
  setText($("proj-name"), name);
  setText($("proj-sub"), sub);

  const t = $("hs-toggle");
  t.checked = hs?.state === "on" || hs?.state === "changing";
  t.disabled = !hs || hs.state === "unavailable" || S.hotspotBusy || S.phase !== "idle";
  t.closest(".switch").classList.toggle("busy", S.hotspotBusy || hs?.state === "changing");
  let hsSub = "Checking";
  if (hs) {
    if (S.hotspotBusy) hsSub = "Opening System Settings…";
    else if (S.hotspotError) hsSub = S.hotspotError;
    else if (hs.state === "unavailable") hsSub = "Unavailable";
    else if (hs.state === "on" && S.phase !== "idle") hsSub = `${hs.ssid}, in use by the cast`;
    else if (hs.state === "on") hsSub = hs.clients === 1 ? `${hs.ssid}, 1 device joined` : `${hs.ssid}, ${hs.clients} devices joined`;
    else if (hs.ssid) hsSub = `Off (Wi-Fi: ${hs.ssid})`;
    else hsSub = "Off";
  }
  const hsEl = $("hs-sub");
  setText(hsEl, hsSub);
  hsEl.title = hsSub;
  hsEl.classList.toggle("error", !!S.hotspotError && !S.hotspotBusy);

  const showJoin = S.phase === "idle" && proj === "notfound" && hs?.state === "on" && !!hs.ssid;
  $("join").hidden = !showJoin;
  if (showJoin) {
    setText($("join-ssid"), hs.ssid);
    setText($("join-pass"), hs.passphrase || "(see System Settings > Sharing)");
    $("copy-pass").hidden = !hs.passphrase;
  }

  const b = $("cast");
  const label = { starting: "Connecting…", casting: "Stop casting", stopping: "Stopping…" }[S.phase] || (castWindow() ? "Cast window" : "Cast screen");
  setText($("cast-label"), label);
  b.disabled = S.phase === "starting" || S.phase === "stopping";
  b.setAttribute("aria-disabled", String(S.phase === "idle" && !S.found));
  b.setAttribute("aria-label", label);

  const n = $("notice");
  n.hidden = !S.notice;
  if (S.notice) {
    setText(n, S.notice.text);
    n.classList.toggle("error", !!S.notice.error);
  }

  const live = S.phase === "casting" || S.phase === "stopping";
  $("options").hidden = live;
  $("options").inert = S.phase === "starting";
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
    btn.tabIndex = on ? 0 : -1;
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
  $("st-buf").classList.toggle("warn", fin(s.bufferMs) && s.bufferMs < 60);
  $("st-drops").textContent = fin(s.drops) ? s.drops : "-";
  $("st-rtt").textContent = !fin(s.rttMs) ? "-" : s.rttMs < 10 ? s.rttMs.toFixed(1) : Math.round(s.rttMs);
}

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
    if (S.misses >= 2) S.found = null;
  }
  if (had !== !!S.found && S.notice?.error && S.phase === "idle") S.notice = null;
  render();
}

async function loadWindows() {
  try {
    S.windows = await invoke("list_windows");
    S.windowsLoaded = true;
    render();
  } catch {
  }
}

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

const endedGens = new Set();

function onStarted(info) {
  if (!info || endedGens.has(info.gen)) return;
  if (S.gen === info.gen && (S.phase === "casting" || S.phase === "stopping")) return;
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
    const st = await invoke("cast_status");
    if (S.phase === "stopping" && !(st?.casting && st.info?.gen === S.gen)) {
      onEnded({ gen: S.gen, kind: "user", actionable: false, message: "Cast stopped." });
    }
  } catch (e) {
    if (S.phase === "stopping") S.phase = "casting";
    setNotice(String(e), true);
  }
}

function onEnded(e) {
  if (!e) return;
  if (e.gen != null) {
    if (endedGens.has(e.gen)) return;
    endedGens.add(e.gen);
    if (S.gen != null && e.gen !== S.gen) return;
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
      if (ok) getSelection().removeAllRanges();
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
      S.hotspotError = String(err);
    } finally {
      S.hotspotBusy = false;
      render();
    }
  }
});

document.querySelector(".source").addEventListener("mouseenter", loadWindows);
window.addEventListener("focus", loadWindows);
const setAway = () => document.body.classList.toggle("away", !document.hasFocus());
window.addEventListener("focus", setAway);
window.addEventListener("blur", setAway);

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

document.addEventListener("keydown", (e) => {
  const k = e.key.toLowerCase();
  const mod = e.metaKey || e.ctrlKey;
  if (k === "f5" || (mod && k === "r")) {
    e.preventDefault();
    if (!e.repeat) {
      refreshHotspot();
      discover();
    }
  } else if (mod && ["p", "f", "s", "u", "g", "j", "+", "-", "=", "0"].includes(k)) {
    e.preventDefault();
  }
});
document.addEventListener("contextmenu", (e) => {
  if (!e.target.closest("code, b, .notice")) e.preventDefault();
});
document.addEventListener("wheel", (e) => (e.ctrlKey || e.metaKey) && e.preventDefault(), { passive: false });

let pollTimer = 0;
let hsTimer = 0;
function schedule() {
  clearInterval(pollTimer);
  clearInterval(hsTimer);
  if (document.hidden) return;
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

await listen("cast-stats", (ev) => {
  if (S.phase === "casting" && ev.payload?.gen === S.gen) showStats(ev.payload);
});
await listen("cast-started", (ev) => {
  if (S.phase === "idle" || S.phase === "starting") onStarted(ev.payload);
});
await listen("cast-ended", (ev) => onEnded(ev.payload));
await listen("cast-error", (ev) => setNotice(String(ev.payload), true));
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
