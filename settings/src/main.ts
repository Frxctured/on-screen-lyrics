import { invoke } from "@tauri-apps/api/core";
import { icon } from "./icons";

// The settings object mirrors `lyrics_core::Settings`; the Rust side validates everything, so it is loosely typed here.
/* eslint-disable @typescript-eslint/no-explicit-any */
let S: any; // current settings
let BASE: any; // what the current preset (and the app defaults for non-look settings) would give, used for per-setting reset
let DEFAULTS: any;
let fonts: string[] = [];
let monitors: { name: string; label: string }[] = [];
let mediaApps: { id: string; label: string }[] = [];
let cacheNotice: string | null = null; // the new version, while the "clearing the cache may help" notice shows
let cacheCleared = false;
// Linux differs where the platform does: now playing comes from MPRIS, the glass is the compositor's blur, and
// capture blocking is the compositor's job.
const LINUX = !navigator.userAgent.includes("Windows");

const CURATED = [
  "Segoe UI Variable Display", "Segoe UI", "Bahnschrift", "Arial", "Arial Black", "Verdana", "Trebuchet MS", "Tahoma",
  "Calibri", "Candara", "Georgia", "Cambria", "Consolas", "Impact", "Franklin Gothic Medium",
  // Common on Linux; only installed ones are listed.
  "Inter", "Noto Sans", "Cantarell", "Ubuntu", "Roboto", "Open Sans", "Fira Sans", "DejaVu Sans",
];
const PRESETS: [string, string][] = [
  ["modern", LINUX ? "Balanced: soft shadow and outline." : "Balanced, with a soft glass blur behind the text."],
  ["sleek", "Thin type, subtle shadow, no outline."],
  ["bold", "Large heavy type with a thick outline and two lines on each side."],
  ["minimal", "Small and quiet. No outline and no glass."],
  ["glow", "No outline, a soft shadow and a white glow on the sung words."],
];
const ANCHORS = ["top-left", "top-center", "top-right", "middle-left", "center", "middle-right", "bottom-left", "bottom-center", "bottom-right"];

const get = (o: any, path: string) => path.split(".").reduce((a, k) => a?.[k], o);
function set(o: any, path: string, v: any) {
  const ks = path.split(".");
  const last = ks.pop()!;
  ks.reduce((a, k) => a[k], o)[last] = v;
}

// ---- sending changes to the overlay: previews instantly, saves when a control is released
let timer: number | undefined;
let persistNext = false;
function touch(persist: boolean) {
  persistNext ||= persist;
  if (timer !== undefined) return;
  timer = window.setTimeout(async () => {
    timer = undefined;
    const p = persistNext;
    persistNext = false;
    try {
      await invoke("update_settings", { settings: S, persist: p });
    } catch (e) {
      console.error(e);
    }
  }, 30);
}
async function rebase() {
  BASE = await invoke("apply_preset", { settings: DEFAULTS, name: S.preset });
}

// ---- DOM helpers
function h<K extends keyof HTMLElementTagNameMap>(tag: K, props: Record<string, any> = {}, ...kids: (Node | string)[]) {
  const e = document.createElement(tag);
  const { class: cls, html, ...rest } = props;
  if (cls) e.className = cls;
  if (html !== undefined) e.innerHTML = html;
  Object.assign(e, rest);
  e.append(...kids);
  return e;
}

function row(title: string, help: string | undefined, ...ctl: Node[]) {
  const text = h("div", { class: "text" }, h("div", { class: "title" }, title));
  if (help) text.append(h("div", { class: "help" }, help));
  return h("div", { class: "row" }, text, h("div", { class: "ctl" }, ...ctl));
}

function group(title: string | undefined, ...rows: Node[]) {
  const g = h("div");
  if (title) g.append(h("h3", {}, title));
  g.append(h("div", { class: "rows" }, ...rows));
  return g;
}

/** Slider with an editable number and a reset button that appears once the value differs from the preset baseline. */
function sliderRow(title: string, help: string | undefined, path: string, min: number, max: number, step: number, unit = "", scale = 1) {
  const dp = step >= 1 ? 0 : String(step).split(".")[1].length;
  const range = h("input", { type: "range", min: String(min), max: String(max), step: String(step) });
  const num = h("input", { class: "num", type: "text", inputMode: "decimal" });
  const reset = h("button", { class: "reset", type: "button", title: "Reset to default", html: icon("arrow_reset") });
  reset.setAttribute("aria-label", `Reset ${title.toLowerCase()} to default`);
  range.setAttribute("aria-label", title);
  num.setAttribute("aria-label", `${title} value`);
  const sync = () => {
    const v = get(S, path) * scale;
    range.value = String(v);
    num.value = v.toFixed(dp);
    range.style.setProperty("--pct", `${((v - min) / (max - min)) * 100}%`);
    reset.classList.toggle("show", Math.abs(get(S, path) - get(BASE, path)) > 1e-6);
  };
  range.addEventListener("input", () => { set(S, path, Number(range.value) / scale); sync(); touch(false); });
  range.addEventListener("change", () => touch(true));
  num.addEventListener("change", () => {
    const v = parseFloat(num.value.replace(",", "."));
    if (Number.isFinite(v)) set(S, path, Math.min(max, Math.max(min, v)) / scale);
    sync(); touch(true);
  });
  reset.onclick = () => { set(S, path, get(BASE, path)); sync(); touch(true); };
  sync();
  return row(title, help, range, num, h("span", { class: "unit" }, unit), reset);
}

function switchRow(title: string, help: string | undefined, getV: () => boolean, setV: (v: boolean) => void | Promise<void>, rerender = false) {
  const cb = h("input", { class: "switch", type: "checkbox", checked: getV() });
  cb.setAttribute("role", "switch");
  cb.setAttribute("aria-label", title);
  cb.onchange = async () => { await setV(cb.checked); touch(true); if (rerender) render(); };
  const r = row(title, help, cb);
  r.addEventListener("click", (e) => { if (e.target === r || (e.target as HTMLElement).closest(".text")) cb.click(); });
  return r;
}

function colorRow(title: string, path: string) {
  const input = h("input", { type: "color", value: get(S, path) });
  input.setAttribute("aria-label", title);
  input.addEventListener("input", () => { set(S, path, input.value.toUpperCase()); touch(false); });
  input.addEventListener("change", () => touch(true));
  return row(title, undefined, input);
}

function segRow<T extends string>(title: string, help: string | undefined, opts: [T, string][], getV: () => T, setV: (v: T) => void) {
  const wrap = h("div", { class: "seg" });
  for (const [v, text] of opts) {
    const b = h("button", { type: "button", textContent: text });
    b.classList.toggle("on", getV() === v);
    b.onclick = () => { setV(v); touch(true); render(); };
    wrap.append(b);
  }
  return row(title, help, wrap);
}

// ---- groups of settings
function presetRows() {
  return PRESETS.map(([name, desc]) => {
    const radio = h("span", { class: "radio" });
    const r = row(name[0].toUpperCase() + name.slice(1), desc, radio);
    r.classList.add("choice");
    r.setAttribute("role", "radio");
    r.tabIndex = 0;
    r.setAttribute("aria-checked", String(S.preset === name));
    const pick = async () => { S = await invoke("apply_preset", { settings: S, name }); await rebase(); touch(true); render(); };
    r.onclick = pick;
    r.onkeydown = (e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); pick(); } };
    return r;
  });
}

function anchorPicker() {
  const p = S.position;
  const screen = h("div", { class: "screen", role: "radiogroup" });
  ANCHORS.forEach((a, i) => {
    const b = h("button", { type: "button", title: a.replace("-", " ") });
    b.setAttribute("aria-label", a.replace("-", " "));
    b.classList.add(...[["t", "", "b"][Math.floor(i / 3)], ["l", "", "r"][i % 3]].filter(Boolean));
    b.classList.toggle("on", p.anchor === a);
    b.append(h("i"));
    b.onclick = () => { p.anchor = a; screen.querySelectorAll("button").forEach((c, j) => c.classList.toggle("on", ANCHORS[j] === a)); touch(true); };
    screen.append(b);
  });
  return row("Anchor", "The overlay sits at this point on your screen.", screen);
}

function positionRows(): Node[] {
  const p = S.position;
  const pct = p.unit === "percent";
  const units = segRow<"px" | "percent">("Units", "Applies to the offsets and width.", [["px", "Pixels"], ["percent", "Percent"]], () => p.unit, (v) => {
    const w = window.screen.width * window.devicePixelRatio, hh = window.screen.height * window.devicePixelRatio;
    const toPct = v === "percent";
    p.offset_x = toPct ? (p.offset_x / w) * 100 : (p.offset_x / 100) * w;
    p.offset_y = toPct ? (p.offset_y / hh) * 100 : (p.offset_y / 100) * hh;
    p.width = toPct ? (p.width / w) * 100 : (p.width / 100) * w;
    p.unit = v;
    rebaseUnits();
  });
  return [
    monitorRow(), anchorPicker(), units,
    ...alignRows(),
    sliderRow("Horizontal offset", "Distance from the edge, or from the centre on a centred anchor.", "position.offset_x", pct ? -50 : -1000, pct ? 50 : 1000, pct ? 0.5 : 1, pct ? "%" : "px"),
    sliderRow("Vertical offset", undefined, "position.offset_y", pct ? -50 : -1000, pct ? 50 : 1000, pct ? 0.5 : 1, pct ? "%" : "px"),
    sliderRow("Width", "Long lines shrink to fit.", "position.width", pct ? 10 : 300, pct ? 100 : 3000, pct ? 1 : 10, pct ? "%" : "px"),
  ];
}
const ALIGNS: ["left" | "center" | "right", string][] = [["left", "Left"], ["center", "Centre"], ["right", "Right"]];

/** Main alignment; a duet's second voice uses the other side. The advanced options split it per group of lines. */
function alignRows(): Node[] {
  const same = () => { S.align_before = S.align_current = S.align_after = S.align; };
  const rows: Node[] = [
    segRow("Alignment", "In duets the second voice goes to the other side.", ALIGNS, () => S.align, (v) => { S.align = v; if (!S.show_advanced) same(); }),
    switchRow("Show advanced options", "Align the lines before, the current line and the lines after separately.", () => S.show_advanced, (v) => { S.show_advanced = v; if (!v) same(); }, true),
  ];
  if (S.show_advanced) {
    rows.push(
      segRow("Align lines before", undefined, ALIGNS, () => S.align_before, (v) => { S.align_before = v; }),
      segRow("Align current line", undefined, ALIGNS, () => S.align_current, (v) => { S.align_current = v; }),
      segRow("Align lines after", undefined, ALIGNS, () => S.align_after, (v) => { S.align_after = v; }),
    );
  }
  return rows;
}

/** Second voice colour: empty means the normal colours, so the picker shows the current-line colour until one is set. */
function secondVoiceRow() {
  const st = S.style;
  const input = h("input", { type: "color", value: st.second_voice_color || st.active_color });
  input.setAttribute("aria-label", "Second voice");
  const reset = h("button", { class: "reset", type: "button", title: "Use the normal colours", html: icon("arrow_reset") });
  reset.setAttribute("aria-label", "Reset second voice colour to the normal colours");
  reset.classList.toggle("show", st.second_voice_color !== "");
  input.addEventListener("input", () => { st.second_voice_color = input.value.toUpperCase(); reset.classList.add("show"); touch(false); });
  input.addEventListener("change", () => touch(true));
  reset.onclick = () => { st.second_voice_color = ""; touch(true); render(); };
  return row("Second voice", "Duet lines sung by the second voice.", input, reset);
}

/** Unit changes make the baseline values meaningless; use the current ones so reset buttons stay hidden. */
function rebaseUnits() {
  BASE.position = JSON.parse(JSON.stringify(S.position));
}

function monitorRow() {
  const sel = h("select");
  sel.setAttribute("aria-label", "Monitor");
  sel.append(h("option", { value: "", textContent: "Primary monitor", selected: S.monitor === "" }));
  if (S.monitor !== "" && !monitors.some((m) => m.name === S.monitor)) sel.append(h("option", { value: S.monitor, textContent: `${S.monitor} (not connected)`, selected: true }));
  monitors.forEach((m) => sel.append(h("option", { value: m.name, textContent: m.label, selected: m.name === S.monitor })));
  sel.onchange = () => { S.monitor = sel.value; touch(true); };
  return row("Monitor", "Where the lyrics are shown. Falls back to the primary monitor if this one is unplugged.", sel);
}

function playerRows(): Node[] {
  const rows: Node[] = [
    segRow<"auto" | "current" | "prefer" | "only">(
      "Follow",
      LINUX
        ? "Auto keeps the player that last started playing while it plays, and switches to one that plays when it pauses. Last played always uses the player that last started playing. Prefer and Only use the app below."
        : "Auto keeps the player Windows picked while it plays, and switches to one that plays when it pauses. Windows always uses the player Windows picked. Prefer and Only use the app below.",
      [["auto", "Auto"], ["current", LINUX ? "Last played" : "Windows"], ["prefer", "Prefer"], ["only", "Only"]], () => S.follow, (v) => { S.follow = v; },
    ),
  ];
  if (S.follow === "prefer" || S.follow === "only") {
    const sel = h("select");
    sel.setAttribute("aria-label", "Player");
    if (S.follow_app === "") sel.append(h("option", { value: "", textContent: "Choose a player", selected: true }));
    else if (!mediaApps.some((a) => a.id === S.follow_app)) sel.append(h("option", { value: S.follow_app, textContent: `${S.follow_app} (not running)`, selected: true }));
    mediaApps.forEach((a) => sel.append(h("option", { value: a.id, textContent: a.label, selected: a.id === S.follow_app })));
    sel.onchange = () => { S.follow_app = sel.value; touch(true); };
    rows.push(row("Player", "Players that are playing or paused right now. Start the player to see it here.", sel));
  }
  return rows;
}

function fontRow() {
  const f = S.font;
  const sel = h("select");
  sel.setAttribute("aria-label", "Font");
  const installed = new Set(fonts);
  const add = (label: string, names: string[]) => {
    const g = h("optgroup", { label });
    names.forEach((n) => { const o = h("option", { value: n, textContent: n, selected: n === f.family }); o.style.fontFamily = `"${n}"`; g.append(o); });
    sel.append(g);
  };
  const rec = CURATED.filter((n) => installed.has(n));
  if (!installed.has(f.family)) sel.append(h("option", { value: f.family, textContent: `${f.family} (not installed)`, selected: true }));
  add("Recommended", rec);
  add("All installed fonts", fonts.filter((n) => !rec.includes(n)));
  sel.onchange = () => { f.family = sel.value; touch(true); };
  return row("Font", undefined, sel);
}

// ---- pages
type Page = { id: string; title: string; icon: string; lead?: string; build: () => Node[] };
const PAGES: Page[] = [
  { id: "style", title: "Style", icon: "paint_brush", lead: "Start from a preset, then change anything you like.", build: () => [group("Preset", ...presetRows())] },
  { id: "position", title: "Position", icon: "arrow_move", build: () => [group(undefined, ...positionRows())] },
  {
    id: "text", title: "Text", icon: "text_font",
    build: () => [
      group("Font", fontRow(),
        sliderRow("Current line size", undefined, "font.active_size", 12, 80, 1, "px"),
        sliderRow("Other lines size", undefined, "font.inactive_size", 10, 60, 1, "px"),
        sliderRow("Current line weight", undefined, "font.active_weight", 100, 900, 100),
        sliderRow("Other lines weight", undefined, "font.inactive_weight", 100, 900, 100)),
      group("Lines", sliderRow("Lines before", "Shown above the current line.", "lines_before", 0, 4, 1), sliderRow("Lines after", "Shown below the current line.", "lines_after", 0, 4, 1)),
      group("Color", colorRow("Current line", "style.active_color"), colorRow("Other lines", "style.inactive_color"), secondVoiceRow()),
      group("Lyrics",
        segRow<"word" | "line">("Highlight", "Word by word needs lyrics with word timings; others light up a whole line.", [["word", "Word by word"], ["line", "Whole line"]], () => S.highlight, (v) => { S.highlight = v; }),
        sliderRow("Wipe softness", "Width of the soft edge as words light up. 0 is a hard edge.", "style.wipe_softness", 0, 40, 1, "px"),
        switchRow("Show background vocals", "Small lines under the line they are sung with.", () => S.show_background, (v) => { S.show_background = v; })),
    ],
  },
  {
    id: "effects", title: "Effects", icon: "sparkle",
    build: () => [
      group("Opacity", sliderRow("Current line", undefined, "style.active_opacity", 0, 100, 5, "%", 100), sliderRow("Other lines", undefined, "style.inactive_opacity", 0, 100, 5, "%", 100)),
      group("Outline", colorRow("Color", "style.outline_color"), sliderRow("Current line", undefined, "style.outline_active", 0, 8, 0.5, "px"), sliderRow("Other lines", undefined, "style.outline_inactive", 0, 8, 0.5, "px")),
      group("Shadow", colorRow("Color", "style.shadow_color"), sliderRow("Strength", undefined, "style.shadow_opacity", 0, 100, 5, "%", 100),
        sliderRow("Blur", undefined, "style.shadow_blur", 0, 20, 0.5, "px"), sliderRow("Offset", undefined, "style.shadow_offset_y", -10, 10, 0.5, "px")),
      group("Blur", sliderRow("Other lines", "Softens the lines that are not current.", "blur.line", 0, 8, 0.2, "px")),
      group("Glow", colorRow("Color", "style.glow_color"), sliderRow("Strength", "0 turns the glow off.", "style.glow_opacity", 0, 100, 5, "%", 100),
        sliderRow("Size", undefined, "style.glow_size", 0, 40, 1, "px")),
      group("Glass blur", ...glassRows()),
    ],
  },
  {
    id: "general", title: "General", icon: "settings",
    build: () => [
      group("Timing", sliderRow("Sync offset", "Positive values show each line earlier. Use it if lyrics feel late.", "sync_offset_ms", -3000, 3000, 10, "ms")),
      group("Player", ...playerRows()),
      group("Lyrics", segRow<"unison" | "spicy">("Preferred source", "Asked first for word-by-word lyrics. The other is used when it has none, then LRCLIB. Songs already played keep their lyrics until the cache is cleared.", [["unison", "Unison"], ["spicy", "Spicy Lyrics"]], () => S.lyrics_source, (v) => { S.lyrics_source = v; })),
      group("Content", segRow<"off" | "first" | "first-last">("Profanity filter", "Masks swear words from a built-in list.", [["off", "Off"], ["first", "f***"], ["first-last", "f**k"]], () => S.profanity, (v) => { S.profanity = v; })),
      group("Startup and privacy", ...startupRows()),
      group("Updates", switchRow("Check for updates", "Asks GitHub once a day whether a new version is out.", () => S.check_updates, (v) => { S.check_updates = v; })),
      group("Lyrics cache", row("Clear lyrics cache", "Deletes saved lyrics so every song is looked up again. Try it when lyrics look wrong or after an update.", clearCacheButton())),
      group("Reset", row("Reset all settings", "Restores the defaults and keeps your setup as completed.", resetButton())),
    ],
  },
];

function glassRows(): Node[] {
  const b = S.blur;
  if (LINUX) {
    // The compositor draws the blur, so only on/off and the area are ours; strength is set in the compositor.
    const dep = (r: HTMLElement) => { if (!b.glass_enabled) r.classList.add("off"); return r; };
    return [
      switchRow("Blur the screen behind the lyrics", "Your compositor's blur (niri, KDE, Hyprland) behind the lyrics. Its strength comes from the compositor's settings.", () => b.glass_enabled, (v) => { b.glass_enabled = v; }, true),
      dep(sliderRow("Padding", "Extra space around the text that the blur covers.", "blur.glass_padding", 0, 120, 2, "px")),
    ];
  }
  const blocked = S.allow_capture;
  const on = b.glass_enabled && !blocked;
  const dep = (r: HTMLElement) => { if (!on) r.classList.add("off"); return r; };
  return [
    switchRow("Blur the screen behind the lyrics", blocked ? 'Off while "Allow being captured" is on.' : "Frosted glass that fades out toward the edges.", () => b.glass_enabled && !blocked, (v) => { b.glass_enabled = v; }, true),
    dep(sliderRow("Behind the text", undefined, "blur.glass_inside", 0, 80, 1, "px")),
    dep(sliderRow("At the edges", "0 hides the edges. The same value as behind the text shows them.", "blur.glass_outside", 0, 80, 1, "px")),
    dep(sliderRow("Fade distance", undefined, "blur.glass_feather", 10, 100, 5, "%", 100)),
    dep(sliderRow("Padding", "Extra space around the text that the blur covers.", "blur.glass_padding", 0, 120, 2, "px")),
    dep(sliderRow("Update rate", "How often the blur follows what moves behind it. Lower uses less CPU.", "glass_fps", 5, 30, 1, "fps")),
  ];
}

function startupRows(): Node[] {
  return [
    switchRow(LINUX ? "Start when you log in" : "Start with Windows", "Runs quietly in the tray when you sign in.", () => S.autostart, async (v) => {
      S.autostart = v;
      try { await invoke("set_autostart", { enabled: v }); } catch (e) { console.error(e); }
    }),
    // On Linux the compositor decides what screenshots and screen sharing see (niri: a block-out-from rule).
    ...(LINUX ? [] : [switchRow(
      "Allow being captured",
      "Off: the overlay is invisible in screenshots, recordings and screen sharing. On: it shows up in them, and glass blur is turned off because it would blur itself.",
      () => S.allow_capture, (v) => { S.allow_capture = v; }, true,
    )]),
    switchRow("Hide over fullscreen apps", "Games and fullscreen videos. Turn off to keep lyrics on top of everything.", () => S.hide_in_fullscreen, (v) => { S.hide_in_fullscreen = v; }),
  ];
}

async function clearCache() {
  try {
    await invoke("clear_cache");
    cacheCleared = true;
    cacheNotice = null;
  } catch (e) {
    console.error(e);
    alert(`Could not clear the cache: ${e}`);
  }
  render();
}

function clearCacheButton() {
  const b = h("button", { class: "btn", type: "button", textContent: cacheCleared ? "Cleared" : "Clear cache", disabled: cacheCleared });
  b.onclick = clearCache;
  return b;
}

function cacheNoticeBox() {
  const clear = h("button", { class: "btn primary", type: "button", textContent: "Clear cache" });
  clear.onclick = clearCache;
  const dismiss = h("button", { class: "btn", type: "button", textContent: "Not now" });
  dismiss.onclick = async () => {
    cacheNotice = null;
    render();
    try { await invoke("dismiss_cache_notice"); } catch (e) { console.error(e); }
  };
  const text = h("div", {}, `Updated to version ${cacheNotice}. Clearing the lyrics cache might improve your lyrics: songs you played before keep the lyrics saved by the older version.`);
  return h("div", { class: "info notice", html: icon("arrow_reset") }, text, h("div", { class: "actions" }, dismiss, clear));
}

function resetButton() {
  const b = h("button", { class: "btn", type: "button", textContent: "Reset" });
  b.onclick = async () => {
    if (!confirm("Reset all settings to their defaults?")) return;
    S = { ...DEFAULTS, setup_done: true, autostart: S.autostart };
    await rebase();
    touch(true);
    render();
  };
  return b;
}

// ---- wizard
const WIZARD: { title: string; lead: string; build: () => Node[] }[] = [
  {
    title: "Play a song",
    lead: LINUX ? "Lyrics appear for whatever your players report as playing (MPRIS)." : "Lyrics appear for whatever Windows reports as playing.",
    build: () => [
      h("div", { class: "info", html: `${icon("play")}<div>Start music in Spotify (desktop or web), YouTube Music, or most other players. Synced lyrics come from Spicy Lyrics, Unison and LRCLIB; no account is needed.</div>` }),
      h("div", { class: "info", html: `${icon("checkmark_circle")}<div>The overlay is already on your screen with sample lyrics. It is the live preview for everything you change here.</div>` }),
    ],
  },
  {
    title: "Pick a look",
    lead: "Choose a preset, then place it. You can fine-tune everything later.",
    build: () => [group("Preset", ...presetRows()), group("Position", anchorPicker())],
  },
  { title: "Startup and privacy", lead: "You can change these any time from the tray icon.", build: () => [group(undefined, ...startupRows())] },
];

let wizard = false;
let step = 0;
let tab = 0;

async function finish() {
  S.setup_done = true;
  await invoke("update_settings", { settings: S, persist: true });
  await invoke("close_app");
}

function render() {
  const app = document.getElementById("app")!;
  const scrollTop = app.querySelector(".scroll")?.scrollTop ?? 0;
  app.replaceChildren();
  const scroll = h("div", { class: "scroll" });
  const page = h("div", { class: "page" }, scroll);

  if (wizard) {
    const w = WIZARD[step];
    scroll.append(h("h1", {}, w.title), h("p", { class: "lead" }, w.lead), ...w.build());
    const last = step === WIZARD.length - 1;
    const skip = h("button", { class: "btn", type: "button", textContent: "Skip setup" });
    skip.onclick = finish;
    const back = h("button", { class: "btn", type: "button", textContent: "Back", disabled: step === 0 });
    back.onclick = () => { step--; render(); };
    const next = h("button", { class: "btn primary", type: "button", textContent: last ? "Finish" : "Next" });
    next.onclick = () => (last ? finish() : (step++, render()));
    page.append(h("footer", {}, skip, h("span", { class: "sp" }), back, next));
    app.append(page);
  } else {
    const nav = h("nav", {}, h("div", { class: "brand" }, "On Screen Lyrics"));
    PAGES.forEach((p, i) => {
      const b = h("button", { type: "button", html: `${icon(p.icon)}<span>${p.title}</span>` });
      b.classList.toggle("on", i === tab);
      b.onclick = () => { tab = i; render(); };
      nav.append(b);
    });
    nav.append(h("div", { class: "note" }, "Your overlay is the live preview. It stays on screen while this window is open."));
    const p = PAGES[tab];
    if (cacheNotice) scroll.append(cacheNoticeBox());
    scroll.append(h("h1", {}, p.title));
    if (p.lead) scroll.append(h("p", { class: "lead" }, p.lead));
    scroll.append(...p.build());
    app.append(nav, page);
  }
  scroll.scrollTop = scrollTop;
}

async function start() {
  DEFAULTS = await invoke("default_settings");
  S = await invoke("get_settings");
  await rebase();
  wizard = !S.setup_done;
  render();
  // Wait one frame so the first paint is done before the window appears. WebKitGTK (Linux) runs no animation
  // frames while the window is hidden, so a timer shows it there; showing twice is harmless.
  requestAnimationFrame(() => invoke("show_window"));
  if (LINUX) setTimeout(() => invoke("show_window"), 100);
  touch(false); // show the overlay preview right away
  try { cacheNotice = await invoke("cache_notice"); if (cacheNotice) render(); } catch (e) { console.error(e); }
  try { monitors = await invoke("list_monitors"); render(); } catch (e) { console.error(e); }
  try { mediaApps = await invoke("list_media_apps"); render(); } catch (e) { console.error(e); }
  // Font scan is slow; fill the dropdown once it arrives.
  try { fonts = await invoke("list_fonts"); render(); } catch (e) { console.error(e); }
}

// Still show the (hidden) window if startup fails, so the app never runs invisibly.
window.addEventListener("DOMContentLoaded", () => start().catch((e) => { console.error(e); invoke("show_window"); }));
