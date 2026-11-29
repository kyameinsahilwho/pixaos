// Browser-only fake backend, so the UI can be built and screenshotted without Tauri.
// URL hash hooks (only under this mock): #theme=dark|light & state=ready|searching|notfound|noanswer|
// nohotspot|unavailable|casting|starting|ended|error|busy|hserror & source=window|closed
// Rejections are plain strings, like Tauri's Err(String). window.__PIXACAST_MOCK__.emit(name, payload) fires events.

export function installMock() {
  const h = new URLSearchParams(location.hash.slice(1));
  const theme = h.get("theme");
  if (theme === "dark" || theme === "light") document.documentElement.dataset.theme = theme;
  const state = h.get("state") || "ready";

  const listeners = {};
  const emit = (event, payload) => (listeners[event] || []).forEach((cb) => cb({ event, id: 0, payload }));
  const wait = (ms) => new Promise((r) => setTimeout(r, ms));

  const proj = {
    name: "Zeb-Pixaplay 72 Plus",
    ip: "192.168.137.50",
    port: 47800,
    id: "5f2c9e41a7d03b68c4e1f0a29d7b6c35",
    busy: state === "busy",
    via: "udp",
    hevc: true,
  };
  const hotspot = {
    state: state === "nohotspot" ? "off" : state === "unavailable" ? "unavailable" : "on",
    ssid: "DESKTOP-XXXX 1234",
    passphrase: "••••••••",
    clients: state === "notfound" ? 0 : 1,
    maxClients: 8,
    message: state === "unavailable" ? "Connect the laptop to Wi-Fi first: the hotspot shares that connection." : null,
  };
  const prefs = {
    quality: "balanced",
    fps: 30,
    hevc: false,
    audio: true,
    window: h.get("source") === "window" ? "Big Buck Bunny - VLC media player" : h.get("source") === "closed" ? "Old slides.pptx - PowerPoint" : null,
    lastIp: "192.168.137.50",
    lastName: "Zeb-Pixaplay 72 Plus",
  };
  let casting = null;
  let gen = 0;
  let statsTimer = 0;
  const visible = ["ready", "casting", "starting", "ended", "error", "busy", "hserror"].includes(state);

  function startStats() {
    let t = 0;
    clearInterval(statsTimer);
    const tick = () => {
      t++;
      emit("cast-stats", {
        gen,
        source: "WGC",
        fps: 29.6 + (t % 3) * 0.4,
        mbps: 7.4 + Math.sin(t) * 0.6,
        senderDrops: 0,
        rttMs: 3.8 + (t % 4) * 0.7,
        rxKbps: 7900,
        bufferMs: 204 + (t % 5) * 6,
        audioBufferMs: 221,
        rxDrops: 2,
        late: 2,
        stalls: 0,
        cpuPct: 14,
        drops: 2,
        elapsedS: t,
      });
    };
    tick();
    statsTimer = setInterval(tick, 1000);
  }

  const commands = {
    app_info: () => ({ version: "1.0.0", shortcut: "Ctrl+Alt+P", senderPath: "C:\\Users\\you\\AppData\\Local\\PixaCast\\pixacast.exe", computerName: "DESKTOP-XXXX" }),
    app_ready: () => null,
    perf_mark: () => null,
    perf_enabled: () => false,
    get_prefs: () => ({ ...prefs }),
    set_prefs: ({ prefs: p }) => Object.assign(prefs, p, { lastIp: prefs.lastIp, lastName: prefs.lastName }) && { ...prefs },
    hotspot_status: async () => (await wait(60), { ...hotspot }),
    hotspot_set: async ({ on }) => {
      await wait(900);
      if (state === "hserror") throw "Windows couldn't turn off the hotspot. Try again, or use Settings > Mobile hotspot.";
      hotspot.state = on ? "on" : "off";
      return { ...hotspot };
    },
    discover: async () => {
      await wait(state === "searching" ? 60000 : 180);
      const found = visible && hotspot.state === "on" ? { ...proj } : null;
      return { found, others: [], atMs: Date.now(), tookMs: 180 };
    },
    list_windows: () => ["Big Buck Bunny - VLC media player", "Quarterly review.pptx - PowerPoint", "Inbox - Outlook", "PixaOS notes - Notepad"],
    cast_status: () =>
      state === "casting"
        ? {
            casting: true,
            info: { gen: (gen = 1), ip: proj.ip, name: proj.name, startedAtMs: Date.now() - 754000, mbps: 8, fps: 30, hevc: false, audio: true, window: null },
            stats: null,
          }
        : { casting: false, info: null, stats: null },
    cast_start: async ({ options: o }) => {
      await wait(250);
      if (state === "starting") await wait(1e9);
      if (state === "error") throw "Couldn't reach the projector. Open PixaCast on the PixaPlay, check it is on the laptop hotspot, then cast again.";
      casting = { gen: ++gen, ip: o.ip, name: o.name, startedAtMs: Date.now(), mbps: { balanced: 8, high: 12, max: 16 }[o.quality], fps: o.fps, hevc: o.hevc, audio: o.audio, window: o.window };
      emit("cast-started", { ...casting });
      setTimeout(startStats, 600);
      return casting;
    },
    cast_stop: async () => {
      await wait(500);
      clearInterval(statsTimer);
      casting = null;
      setTimeout(() => emit("cast-ended", { gen, kind: "user", actionable: false, message: "Cast stopped.", detail: "user", code: 0, elapsedS: 12 }), 50);
      return null;
    },
    app_attention: () => null,
  };

  window.__TAURI__ = {
    core: {
      invoke: async (cmd, args = {}) => {
        const f = commands[cmd];
        if (!f) throw `mock: unknown command ${cmd}`;
        return f(args);
      },
    },
    event: {
      listen: async (event, cb) => {
        (listeners[event] ||= []).push(cb);
        return () => (listeners[event] = listeners[event].filter((x) => x !== cb));
      },
    },
  };
  window.__PIXACAST_MOCK__ = { emit, state };

  if (state === "casting") setTimeout(startStats, 300);
  if (state === "ended") {
    setTimeout(
      () => emit("cast-ended", { gen: 1, kind: "projector", actionable: false, message: "Stopped on the projector (BACK pressed).", detail: 'receiver BYE {"reason":"user"}', code: 0, elapsedS: 600 }),
      400,
    );
  }
}

// Mock-only: drive the "error" / "starting" states by pressing Cast once the projector shows up, and the
// "hserror" state by flipping the hotspot switch.
{
  const st = new URLSearchParams(location.hash.slice(1)).get("state");
  if (st === "error" || st === "starting") setTimeout(() => document.getElementById("cast")?.click(), 900);
  if (st === "hserror") setTimeout(() => document.getElementById("hs-toggle")?.click(), 900);
}
