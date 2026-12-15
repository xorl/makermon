<script lang="ts">
  import '../app.css';
  import { invoke, Channel } from '@tauri-apps/api/core';
  import { listen } from '@tauri-apps/api/event';
  import { onMount } from 'svelte';

  type Kind = 'bambu' | 'moonraker' | 'grbl' | 'sender';
  /** CNC sender apps MakerMon can watch a machine through (senders.rs). */
  type App = 'gsender' | 'cncjs' | 'ugs' | 'openbuilds' | 'bcnc';
  /** The extra camera every machine can have. */
  type Cam = { kind: 'onvif' | 'rtsp' | 'http'; url: string; user: string; photos: boolean };
  type Device = {
    kind: Kind; id: string; name: string; host?: string; serial?: string; url?: string;
    port?: number; udp?: boolean; camera_url?: string | null; fluidnc?: boolean; cam?: Cam | null;
    app?: App; user?: string | null; machine?: string | null;
  };
  type Status = {
    id: string; name: string; online: boolean; state: string; file?: string; progress?: number;
    remaining_min?: number; layer?: string; nozzle?: number; bed?: number; error?: string;
    pos?: string; feed?: number; spindle?: number; stalled?: { line: number; sent: number; total: number } | null;
    paused?: { at?: { line: number; sent: number; total: number } | null; reason?: string | null } | null;
  };
  type Found = { kind: Kind; name: string; host: string; serial?: string; url?: string; model?: string };
  type Form = { kind: Kind | App | 'fluidnc' | 'genmitsu' | ''; name: string; host: string; serial: string; url: string; user: string; machine: string; secret: string; port: number; udp: boolean; camera_url: string };

  const THEMES = [
    ['vesper', 'Vesper'], ['matrix', 'Matrix'], ['amber', 'Amber CRT'], ['dracula', 'Dracula'], ['nord', 'Nord'],
    ['gruvbox', 'Gruvbox'], ['catppuccin', 'Catppuccin Mocha'], ['tokyonight', 'Tokyo Night'], ['solarized', 'Solarized Dark'],
  ];
  const THUMB_EVERY = 20_000; // ms between dashboard thumbnail grabs

  let tab = $state<'dash' | 'projects' | 'history' | 'config'>('dash');
  let theme = $state(document.documentElement.dataset.theme || 'vesper');
  let scanlines = $state(localStorage.getItem('scanlines') === '1'); // CRT lines over camera images; off = clean picture
  let devices = $state<Device[]>([]);
  let status = $state<Record<string, Status>>({});
  let thumbs = $state<Record<string, string>>({}); // id -> blob URL of last snapshot
  let cams = $state<Record<string, string>>({}); // id -> blob URL of live frame
  // WebRTC feeds (camera-streamer, e.g. Snapmaker U1): H.264 at full rate instead of MJPEG. Not $state: plain handles.
  const rtc: Record<string, RTCPeerConnection> = {};
  let rtcStream = $state<Record<string, MediaStream>>({});
  let camNote = $state<Record<string, string>>({}); // id -> "reconnecting…" while the backend retries
  let camFail = $state<Record<string, { error: string; until: number }>>({}); // id -> gave up; manual retry after `until`
  let now = $state(Date.now());
  let form = $state<Form>(blankForm());
  let found = $state<Found[] | null>(null);
  let scanning = $state(false);
  // Extra camera editor on the device page.
  let camEdit = $state<string | null>(null); // device id being edited
  let camForm = $state<Cam & { password: string }>({ kind: 'onvif', url: '', user: '', photos: false, password: '' });
  let foundCams = $state<{ name: string; url: string }[] | null>(null);
  let findingCams = $state(false);
  let ffmpegOk = $state(true);
  let confirming = $state<string | null>(null);
  // Notification services (notifiers.rs): the backend describes each kind's fields; forms are built from them.
  type NField = { key: string; label: string; input: 'text' | 'secret' | 'url' | 'select'; required: boolean; placeholder: string; default: string; options: [string, string][] };
  type NKind = { id: string; label: string; fields: NField[]; photo: boolean; help: string };
  type Notifier = { id: string; kind: string; name: string; enabled: boolean; events: Events; config: Record<string, string> };
  let nKinds = $state<NKind[]>([]);
  let nErrors = $state<Record<string, string>>({});
  let nForm = $state<{ id: string; kind: string; name: string; values: Record<string, string> } | null>(null); // id '' = adding
  let nAdd = $state('');
  // Mirrors Settings in lib.rs; always saved whole.
  type Events = { finished: boolean; progress: boolean; failed: boolean; cancelled: boolean; paused: boolean; alarm: boolean; stuck: boolean; bed_cool: boolean; maintenance: boolean; plug: boolean };
  type Settings = { notify: boolean; notifiers: Notifier[]; tray: boolean; hide_dock: boolean; close_to_tray: boolean; autostart: boolean; start_minimized: boolean; check_updates: boolean; bed_cool: number; stall_min: number; sender_stall_s: number; milestones: number[] };
  let cfg = $state<Settings>({ notify: true, notifiers: [], tray: true, hide_dock: false, close_to_tray: true, autostart: false, start_minimized: false, check_updates: true, bed_cool: 35, stall_min: 30, sender_stall_s: 60, milestones: [100] });
  const isMac = navigator.userAgent.includes('Mac');
  // 'custom' with only 100 ticked is the same data as 'finish': the radio is UI state, set once from settings.
  let alertMode = $state<'off' | 'finish' | 'custom'>('finish');
  let extraMark = $state<number | null>(null);
  const marks = $derived([...new Set([25, 50, 75, 100, ...cfg.milestones])].sort((a, b) => a - b));
  let msg = $state('');
  let rain: HTMLCanvasElement;
  // drilldown
  let selected = $state<string | null>(null);
  let step = $state(10);
  let feed = $state(3000);
  let nozzleT = $state<number | null>(null);
  let bedT = $state<number | null>(null);
  let speedPct = $state(100);
  let gline = $state('');
  let log = $state<{ text: string; ok: boolean }[]>([]);
  const sel = $derived(devices.find((d) => d.id === selected));
  // Workshop extras per device (shop.rs): run hours + maintenance, macros, smart-plug rules.
  type Plug = { event: 'start' | 'end' | 'alarm'; kind: 'shelly' | 'shelly1' | 'tasmota' | 'kasa' | 'wiz' | 'url'; host: string; on: boolean; delay: number };
  type Shop = { hours: number; tasks: { name: string; every: number; last: number }[]; macros: { name: string; gcode: string }[]; plugs: Plug[] };
  let shops = $state<Record<string, Shop>>({});
  let newTask = $state({ name: '', every: 50 });
  let newMacro = $state({ name: '', gcode: '' });
  let newPlug = $state<Plug>({ event: 'start', kind: 'shelly', host: '', on: true, delay: 0 });
  const EVENTS = { start: 'job starts', end: 'job ends (any reason)', alarm: 'job fails / alarm' } as const;
  const PLUGS = { shelly: 'Shelly (Gen2/3/4, Plus, Pro)', shelly1: 'Shelly Gen1', tasmota: 'Tasmota', kasa: 'Kasa (HS103, EP10, KP115…)', wiz: 'WiZ / Philips WiZ', url: 'custom URL (GET)' } as const;
  let gridLive = $state(false);
  // Job history (history.jsonl): one record per finished job.
  type Job = { device: string; name: string; file: string; start: number; end: number; run_s: number; result: string; partial: boolean; project?: string };
  // Projects (projects.rs): file lists that finished jobs count toward, matched by file name.
  type Part = { file: string; qty: number; per: number; done: number };
  type Project = { id: string; name: string; created: number; active: boolean; parts: Part[]; sheet?: string | null };
  type SheetState = { name?: string | null; error?: string | null; sent?: number | null };
  type Projects = { projects: Project[]; sheets: Record<string, SheetState>; pending: Record<string, number> };
  let pv = $state<Projects>({ projects: [], sheets: {}, pending: {} });
  let pEdit = $state<{ id: string | null; name: string; list: string; active: boolean } | null>(null);
  let sheetFor = $state<string | null>(null); // project whose sheet setup is open
  let sheetUrl = $state('');
  let linking = $state(false);
  let scriptText = $state<string | null>(null); // shown to copy by hand when the clipboard is unavailable
  let jobs = $state<Job[]>([]);
  let hDev = $state('all');
  let hDays = $state(30);
  let hTip = $state<{ i: number } | null>(null);
  let update = $state<{ version: string; current: string } | null>(null);
  let updateHidden = $state(false);
  const PRESETS: [string, number, number][] = [['PLA', 210, 60], ['PETG', 240, 80], ['ABS', 255, 100], ['off', 0, 0]];

  const fail = (e: unknown) => (msg = String(e));
  const running = $derived(Object.values(status).filter((s) => s.online && s.state === 'printing').length);
  const alerts = $derived(Object.values(status).filter((s) => ['failed', 'alarm', 'paused'].includes(s.state) || (!s.online && s.state)).length);

  $effect(() => {
    document.documentElement.dataset.theme = theme;
    localStorage.setItem('theme', theme);
  });
  $effect(() => localStorage.setItem('scanlines', scanlines ? '1' : '0'));

  onMount(() => {
    invoke<Device[]>('list_devices').then((d) => (devices = d));
    invoke<Status[]>('statuses').then((s) => s.forEach((x) => (status[x.id] = x)));
    loadShops();
    invoke<typeof update>('update_info').then((u) => (update = u));
    invoke<NKind[]>('notifier_kinds').then((k) => (nKinds = k));
    invoke<Record<string, string>>('notify_errors').then((e) => (nErrors = e));
    invoke<Projects>('projects').then((v) => (pv = v)).catch(fail);
    invoke<boolean>('ffmpeg_available').then((v) => (ffmpegOk = v));
    invoke<Settings>('get_settings').then((s) => {
      cfg = s;
      alertMode = !s.notify ? 'off' : s.milestones.join() === '100' ? 'finish' : 'custom';
    });
    const unlisten = [
      listen<string>('open_device', (e) => {
        const d = devices.find((x) => x.id === e.payload);
        if (d) { tab = 'dash'; open(d); }
      }),
      listen<{ version: string; current: string }>('update', (e) => (update = e.payload)),
      listen<Job>('job', (e) => (jobs = [...jobs, e.payload])),
      listen<Projects>('projects', (e) => (pv = e.payload)),
      listen<Record<string, string>>('notify_errors', (e) => (nErrors = e.payload)),
      listen<Status>('status', (e) => (status[e.payload.id] = e.payload)),
      listen<{ id: string; error: string; attempt: number; of: number; wait: number }>('camera_retry', (e) => {
        const { id, error, attempt, of, wait } = e.payload;
        camNote[id] = `${error}: reconnecting in ${wait}s (${attempt}/${of})`;
      }),
      listen<{ id: string; error: string; cooldown: number }>('camera_error', (e) => {
        const { id, error, cooldown } = e.payload;
        msg = `camera: ${error}`;
        camFail[id] = { error, until: Date.now() + cooldown * 1000 };
        stopCam(id);
      }),
    ];
    const first = setTimeout(refreshThumbs, 3000);
    const every = setInterval(refreshThumbs, THUMB_EVERY);
    const stopRain = startRain();
    const tick = setInterval(() => { if (Object.keys(camFail).length) now = Date.now(); }, 1000); // retry countdown
    return () => {
      unlisten.forEach((p) => p.then((f) => f()));
      clearTimeout(first); clearInterval(every); clearInterval(tick); stopRain();
    };
  });

  // ---------- cameras ----------

  /** The machine's own camera (printers; a direct CNC only with a camera URL; through a sender, only the extra one). */
  const builtin = (d: Device) => d.kind === 'bambu' || d.kind === 'moonraker' || !!d.camera_url;
  const hasCamera = (d: Device) => builtin(d) || !!d.cam;
  /** Stream id of the extra camera when it's shown beside the machine's own. */
  const extraId = (d: Device) => `${d.id}#2`;
  const blobUrl = (buf: ArrayBuffer) => URL.createObjectURL(new Blob([buf], { type: 'image/jpeg' }));
  function swap(map: Record<string, string>, id: string, url: string) {
    if (map[id]) URL.revokeObjectURL(map[id]);
    map[id] = url;
  }

  async function refreshThumbs() {
    loadShops(); // keeps run hours / "maintenance due" current on the dashboard
    // One at a time, skipping offline machines and ones already showing live video (the P1S allows one camera client).
    for (const d of devices) {
      if (!hasCamera(d) || !status[d.id]?.online || d.id in cams || (camFail[d.id]?.until ?? 0) > Date.now()) continue;
      try { swap(thumbs, d.id, blobUrl(await invoke<ArrayBuffer>('snapshot', { id: d.id }))); } catch { /* keep last thumb / fallback icon */ }
    }
  }

  /** WebRTC first for Klipper webcams that offer it; falls back to the MJPEG/snapshot path on any failure. */
  async function startRtc(id: string) {
    if ((camFail[id]?.until ?? 0) > Date.now()) return;
    cams[id] = ''; // marks the feed live for the UI
    const signal = (body: object) => invoke<any>('webrtc_signal', { id, body });
    const fallback = () => { closeRtc(id); if (id in cams) { delete cams[id]; startCam(id); } };
    try {
      const offer = await signal({ type: 'request', keepAlive: true });
      if (!(id in cams)) return; // closed while connecting
      const pc = new RTCPeerConnection({ iceServers: [] });
      rtc[id] = pc;
      pc.addTransceiver('video', { direction: 'recvonly' });
      pc.ontrack = (e) => { if (e.streams[0]) rtcStream[id] = e.streams[0]; };
      pc.ondatachannel = (e) => { if (e.channel.label === 'keepalive') e.channel.onmessage = () => e.channel.send('pong'); };
      pc.onicecandidate = (e) => { if (e.candidate) signal({ type: 'remote_candidate', id: offer.id, candidates: [e.candidate] }).catch(() => {}); };
      pc.onconnectionstatechange = () => { if (['failed', 'disconnected'].includes(pc.connectionState) && rtc[id] === pc) fallback(); };
      await pc.setRemoteDescription(offer);
      await pc.setLocalDescription(await pc.createAnswer());
      await signal({ type: 'answer', id: offer.id, sdp: pc.localDescription!.sdp });
    } catch (e) {
      if (!String(e).includes("isn't WebRTC")) console.warn('webrtc', e);
      fallback();
    }
  }
  function closeRtc(id: string) {
    rtc[id]?.close();
    delete rtc[id];
    delete rtcStream[id];
  }
  /** Svelte action: attach a MediaStream to a <video>. */
  function stream(v: HTMLVideoElement, ms: MediaStream) {
    v.srcObject = ms;
    return { update: (m: MediaStream) => (v.srcObject = m) };
  }
  /** Last WebRTC frame becomes the thumbnail, like the MJPEG path. */
  function grabVideo(id: string) {
    const v = document.querySelector<HTMLVideoElement>(`video[data-cam="${id}"]`);
    if (!v?.videoWidth) return;
    const c = document.createElement('canvas');
    [c.width, c.height] = [v.videoWidth, v.videoHeight];
    c.getContext('2d')!.drawImage(v, 0, 0);
    c.toBlob((b) => b && swap(thumbs, id, URL.createObjectURL(b)), 'image/jpeg', 0.8);
  }

  /** Dashboard "live grid": every camera streams at once. The P1S allows one viewer, so Bambu Studio/Handy will lose it. */
  function toggleGrid() {
    gridLive = !gridLive;
    for (const d of devices) {
      if (!gridLive) stopCam(d.id);
      else if (hasCamera(d) && status[d.id]?.online && !(d.id in cams)) (d.kind === 'moonraker' && builtin(d) ? startRtc : startCam)(d.id);
    }
  }

  function startCam(id: string) {
    const ch = new Channel<ArrayBuffer>();
    ch.onmessage = (buf) => {
      if (!(id in cams)) return;
      swap(cams, id, blobUrl(buf));
      if (camNote[id]) delete camNote[id];
    };
    if ((camFail[id]?.until ?? 0) > Date.now()) return; // still cooling down: the retry button shows the countdown
    cams[id] = '';
    delete camFail[id];
    invoke('camera_start', { id, frames: ch }).catch((e) => { delete cams[id]; fail(e); });
  }

  function stopCam(id: string) {
    if (!(id in cams)) return;
    if (rtc[id]) { grabVideo(id); closeRtc(id); }
    invoke('camera_stop', { id });
    if (cams[id]) { swap(thumbs, id, cams[id]); } // last live frame becomes the thumbnail
    delete cams[id];
    delete camNote[id];
  }

  // ---------- drilldown / control ----------

  function open(d: Device) {
    selected = d.id; log = []; confirming = null;
    feed = cnc(d) ? 1000 : 3000;
    loadShops();
    if (hasCamera(d) && !(d.id in cams)) (d.kind === 'moonraker' && builtin(d) ? startRtc : startCam)(d.id);
    if (builtin(d) && d.cam && !(extraId(d) in cams)) startCam(extraId(d));
    camEdit = null;
  }
  function close() {
    if (selected && !gridLive) stopCam(selected);
    if (selected) stopCam(`${selected}#2`);
    selected = null;
  }

  // ---------- extra camera ----------

  function editCam(d: Device) {
    camEdit = d.id;
    camForm = d.cam ? { ...d.cam, password: '' } : { kind: 'onvif', url: '', user: '', photos: false, password: '' };
    foundCams = null;
  }
  async function saveCam(d: Device, cam: Cam | null, password: string | null = null) {
    try {
      const next = await invoke<Device>('set_camera', { id: d.id, cam, password });
      devices = devices.map((x) => (x.id === d.id ? next : x));
      for (const id of [extraId(d), ...(builtin(d) ? [] : [d.id])]) {
        stopCam(id);
        delete camFail[id];
        if (thumbs[id]) URL.revokeObjectURL(thumbs[id]);
        delete thumbs[id];
      }
      camEdit = null;
      msg = cam ? 'camera saved' : 'camera removed';
      if (selected === d.id && next.cam) startCam(builtin(next) ? extraId(next) : next.id);
    } catch (e) { fail(e); }
  }
  async function findCams() {
    findingCams = true; foundCams = null;
    try { foundCams = await invoke('find_cameras'); } catch (e) { fail(e); }
    findingCams = false;
  }
  // Any tab leaves the device page like [ < back ] does (and stops its camera), including DASHBOARD itself.
  function goTab(t: typeof tab) {
    close();
    tab = t;
  }
  async function ctl(action: { action: string; [k: string]: unknown }, text: string) {
    try {
      await invoke('control', { id: selected, action });
      log = [{ text: `> ${text}`, ok: true }, ...log].slice(0, 40);
      return true;
    } catch (e) {
      log = [{ text: `! ${text}: ${e}`, ok: false }, ...log].slice(0, 40);
      return false;
    }
  }
  /** One line at a time through the normal safety checks; stops at the first refused line. */
  async function runMacro(m: { name: string; gcode: string }) {
    for (const line of m.gcode.split('\n').map((l) => l.trim()).filter(Boolean)) {
      if (!(await ctl({ action: 'gcode', line }, `${m.name}: ${line}`))) break;
    }
  }

  // ---------- workshop extras ----------

  async function checkNow() {
    try {
      const v = await invoke<string | null>('check_now');
      msg = v ? `MakerMon ${v} is available` : 'MakerMon is up to date';
      if (v) updateHidden = false;
    } catch (e) { fail(e); }
  }

  // ---------- job history ----------

  const loadHistory = () => invoke<Job[]>('history').then((j) => (jobs = j)).catch(fail);
  const RESULT: Record<string, string> = { done: 'finished', failed: 'failed', cancelled: 'cancelled', alarm: 'alarm', idle: 'stopped', interrupted: 'interrupted' };
  const dayKey = (d: Date) => `${d.getFullYear()}-${d.getMonth()}-${d.getDate()}`;
  const hCut = $derived(Date.now() / 1000 - hDays * 86400);
  const hJobs = $derived(jobs.filter((j) => (hDev === 'all' || j.device === hDev) && j.end >= hCut));
  // Every device that has history, named as it is now (or was, if removed).
  const hDevices = $derived([...new Map(jobs.map((j) => [j.device, devices.find((d) => d.id === j.device)?.name ?? j.name])).entries()]);
  const summary = (js: Job[]) => {
    const h = js.reduce((a, j) => a + j.run_s, 0) / 3600;
    const ok = js.filter((j) => j.result === 'done').length;
    return { n: js.length, h, rate: js.length ? Math.round((ok / js.length) * 100) : null, avg: js.length ? h / js.length : 0 };
  };
  const hStats = $derived(summary(hJobs));
  // ponytail: a job's hours land on the day it ended; split across midnight if day-level accuracy ever matters.
  const hDaysData = $derived.by(() => {
    const today = new Date(); today.setHours(0, 0, 0, 0);
    const out = Array.from({ length: hDays }, (_, i) => {
      const date = new Date(today); date.setDate(date.getDate() - (hDays - 1 - i));
      return { date, h: 0, n: 0 };
    });
    const idx = new Map(out.map((d, i) => [dayKey(d.date), i]));
    for (const j of hJobs) {
      const i = idx.get(dayKey(new Date(j.end * 1000)));
      if (i != null) { out[i].h += j.run_s / 3600; out[i].n++; }
    }
    return out;
  });
  // Chart geometry (viewBox units; the SVG scales to the panel width).
  const CW = 720, CH = 200, PL = 40, PB = 22, PT = 10;
  const hStep = $derived([0.5, 1, 2, 4, 6, 12, 24].find((s) => s * 4 >= Math.max(...hDaysData.map((d) => d.h), 0.5)) ?? 24);
  const hMax = $derived(Math.max(hStep, Math.ceil(Math.max(...hDaysData.map((d) => d.h)) / hStep) * hStep));
  const bw = $derived((CW - PL) / hDays);
  const yOf = (h: number) => PT + (CH - PT - PB) * (1 - h / hMax);
  /** Bar with 4px rounded top, square on the baseline. */
  function barPath(x: number, w: number, h: number) {
    const y = yOf(h), base = CH - PB, r = Math.min(4, w / 2, base - y);
    return `M${x},${base}V${y + r}Q${x},${y} ${x + r},${y}H${x + w - r}Q${x + w},${y} ${x + w},${y + r}V${base}Z`;
  }
  const shortDate = (d: Date) => d.toLocaleDateString(undefined, { month: 'short', day: 'numeric' });
  const dur = (s: number) => (s < 3600 ? `${Math.round(s / 60)}m` : `${Math.floor(s / 3600)}h ${String(Math.round((s % 3600) / 60)).padStart(2, '0')}m`);
  async function exportHistory() {
    try { msg = `saved ${await invoke<string>('export_history')}`; } catch (e) { fail(e); }
  }
  async function clearHistory() {
    try { await invoke('clear_history'); jobs = []; msg = 'job history cleared'; } catch (e) { fail(e); }
  }

  // ---------- projects ----------

  const listText = (p: Project) => p.parts.map((x) => [x.file, x.qty, x.per, x.done].join(', ')).join('\n');
  const pTotals = (p: Project) => {
    const qty = p.parts.reduce((a, x) => a + x.qty, 0);
    const done = p.parts.reduce((a, x) => a + Math.min(x.done, x.qty), 0);
    return { qty, done, left: p.parts.filter((x) => x.done < x.qty).length, pct: qty ? (done / qty) * 100 : 0 };
  };
  const pComplete = (p: Project) => p.parts.length > 0 && p.parts.every((x) => x.done >= x.qty);
  // Taking jobs first, then oldest first: the order jobs fill them in.
  const pSorted = $derived([...pv.projects].sort((a, b) => Number(b.active) - Number(a.active) || a.created - b.created));
  const projectName = (id?: string) => pv.projects.find((p) => p.id === id)?.name;
  function editProject(p?: Project) {
    pEdit = p ? { id: p.id, name: p.name, list: listText(p), active: p.active } : { id: null, name: '', list: '', active: true };
    sheetFor = null;
  }
  async function saveProject() {
    if (!pEdit) return;
    try { pv = await invoke<Projects>('save_project', { ...pEdit }); pEdit = null; } catch (e) { fail(e); }
  }
  async function removeProject(id: string) {
    try { pv = await invoke<Projects>('remove_project', { id }); pEdit = null; } catch (e) { fail(e); }
  }
  function openSheet(id: string) {
    sheetFor = sheetFor === id ? null : id;
    sheetUrl = ''; scriptText = null; pEdit = null;
  }
  async function copyScript(id: string) {
    try {
      const text = await invoke<string>('sheet_script', { id });
      try { await navigator.clipboard.writeText(text); scriptText = null; msg = 'setup script copied'; } catch { scriptText = text; }
    } catch (e) { fail(e); }
  }
  async function linkSheet(id: string, url: string | null) {
    linking = true;
    try {
      pv = await invoke<Projects>('link_sheet', { id, url });
      sheetUrl = ''; scriptText = null;
      if (url) sheetFor = null;
    } catch (e) { fail(e); }
    linking = false;
  }
  const clock = (t: number) => new Date(t * 1000).toLocaleString(undefined, { month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' });

  const loadShops = () => invoke<Record<string, Shop>>('get_shop').then((s) => (shops = s)).catch(fail);
  const shopOf = (id: string): Shop => shops[id] ?? { hours: 0, tasks: [], macros: [], plugs: [] };
  const dueTasks = (id: string) => shopOf(id).tasks.filter((t) => shopOf(id).hours - t.last >= t.every);
  async function saveShop(id: string, patch: Partial<Shop>, setHours = false) {
    const next = { ...shopOf(id), ...patch };
    try {
      await invoke('set_shop', { id, shop: next, setHours });
      shops[id] = next;
      return true;
    } catch (e) { fail(e); return false; }
  }
  const hrs = (h: number) => `${(Math.round(h * 10) / 10).toFixed(1)} h`;
  const plugText = (p: Plug) => `when ${EVENTS[p.event]} → ${p.kind === 'url' ? p.host : `${PLUGS[p.kind]} ${p.host} ${p.on ? 'ON' : 'OFF'}`}${p.delay ? ` after ${p.delay}s` : ''}`;
  // A plug test's result, shown under the plug it tested (the message bar is off screen down here).
  let plugTest = $state<{ key: string; ok?: boolean; text: string } | null>(null);
  async function testPlug(p: Plug, key: string) {
    plugTest = { key, text: 'testing…' };
    try {
      const answer = await invoke<string>('test_plug', { plug: p });
      plugTest = { key, ok: true, text: `${p.kind === 'url' ? 'sent' : `switched ${p.on ? 'on' : 'off'}`} · ${answer}` };
    } catch (e) { plugTest = { key, ok: false, text: String(e) }; }
  }
  const jog = (axis: string, sign: number) => ctl({ action: 'jog', axis, dist: sign * step, feed }, `jog ${axis}${sign > 0 ? '+' : '-'}${step} F${feed}`);
  const temp = (bed: boolean, target: number) => ctl({ action: 'temp', bed, target }, `${bed ? 'bed' : 'nozzle'} → ${target}°`);
  const override = (spindle: boolean, delta: number) => ctl({ action: 'override', spindle, delta }, `${spindle ? 'spindle' : 'feed'} override ${delta ? (delta > 0 ? '+' : '') + delta + '%' : 'reset'}`);
  function confirmThen(key: string, fn: () => void) {
    if (confirming !== key) return (confirming = key);
    confirming = null;
    fn();
  }
  function sendLine(e: Event) {
    e.preventDefault();
    const line = gline.trim();
    if (line) { ctl({ action: 'gcode', line }, line); gline = ''; }
  }

  // ---------- devices ----------

  // Default port per CNC preset. Genmitsu's ESP32 Wi-Fi controller takes GRBL over TCP on 10086, not telnet's 23.
  const cncPort: Partial<Record<Form['kind'], number>> = { fluidnc: 23, grbl: 23, genmitsu: 10086 };
  const isCnc = (k: Form['kind']) => k in cncPort;
  // Each sender's remote / pendant server: default port, and how to switch it on.
  const SENDERS: Record<App, { label: string; tag: string; port: number; how: string }> = {
    gsender: { label: 'gSender', tag: 'GSENDER', port: 8000, how: 'In gSender turn on Remote Mode (Settings) and use the address it shows.' },
    cncjs: { label: 'CNCjs', tag: 'CNCJS', port: 8000, how: 'Start CNCjs with --allow-remote-access, or run MakerMon on the same PC (127.0.0.1:8000).' },
    ugs: { label: 'Universal Gcode Sender', tag: 'UGS', port: 8080, how: 'Start the web pendant in UGS. Port 8080 unless you changed it.' },
    openbuilds: { label: 'OpenBuilds CONTROL', tag: 'OPENBUILDS', port: 3000, how: 'Always on, port 3000. Allow it through the PC\'s firewall.' },
    bcnc: { label: 'bCNC', tag: 'BCNC', port: 8080, how: 'Start the bCNC pendant and turn off pendant local-only. bCNC reports no progress, so jobs show running without a percentage.' },
  };
  const isSender = (k: string): k is App => k in SENDERS;
  /** A CNC, direct or through its sender. */
  const cnc = (d: Device) => d.kind === 'grbl' || d.kind === 'sender';
  const senderName = (d: Device) => (d.app ? SENDERS[d.app].label : 'the sender');
  /** "192.168.1.20" → "http://192.168.1.20:8000": a bare address gets http:// and the sender's default port. */
  function senderUrl(u: string, port: number) {
    let x = u.trim().replace(/\/+$/, '');
    if (!x) return x;
    if (!/^[a-z]+:\/\//i.test(x)) x = `http://${x}`;
    if (!/^[a-z]+:\/\/[^/]*:\d+/i.test(x)) {
      try { const url = new URL(x); url.port = String(port); x = url.origin; } catch { /* the backend says what's wrong */ }
    }
    return x;
  }
  /** Change the type; a CNC port still on another preset's default follows the new one, a typed-in port stays. */
  function setKind(k: Form['kind']) {
    if (cncPort[k] && Object.values(cncPort).includes(form.port)) form.port = cncPort[k];
    form.kind = k;
  }

  // No type preselected when adding by hand: a preset Bambu type had people adding a CNC asked for a LAN access code.
  function blankForm(f?: Found): Form {
    return { kind: f?.kind ?? '', name: f?.name ?? '', host: f?.host ?? '', serial: f?.serial ?? '', url: f?.url ?? '', user: '', machine: '', secret: '', port: 23, udp: false, camera_url: '' };
  }

  // Add-device popup: opened from discover (prefilled) or "add by hand". 'known' = already in the list.
  // 'edit' = changing a machine already added (config page); it keeps its id, history and workshop settings.
  let adding = $state<'new' | 'known' | 'edit' | null>(null);
  let editId = '';
  const keyOf = (x: { serial?: string | null; url?: string | null; host?: string; port?: number }) =>
    x.serial ?? x.url ?? (x.port ? `${x.host}:${x.port}` : undefined);
  const isKnown = (f: Found) => devices.some((d) => keyOf(d) === keyOf(f));
  function openAdd(f?: Found) { form = blankForm(f); adding = f && isKnown(f) ? 'known' : 'new'; }
  function openEdit(d: Device) {
    const kind: Form['kind'] = d.kind === 'sender' ? d.app ?? 'gsender'
      : d.kind !== 'grbl' ? d.kind : d.fluidnc ? 'fluidnc' : d.port === cncPort.genmitsu && !d.udp ? 'genmitsu' : 'grbl';
    form = { kind, name: d.name, host: d.host ?? '', serial: d.serial ?? '', url: d.url ?? '', user: d.user ?? '', machine: d.machine ?? '', secret: '', port: d.port ?? 23, udp: !!d.udp, camera_url: d.camera_url ?? '' };
    editId = d.id;
    adding = 'edit';
  }
  /** Editing can move a CNC between FluidNC / Genmitsu / GRBL, or between senders (the same machine kind underneath),
   *  not change the machine's kind. */
  const group = (k: Form['kind']) => (isSender(k) ? 'sender' : isCnc(k) ? 'grbl' : k);
  const locked = (k: Form['kind']) => adding === 'edit' && group(k) !== group(form.kind);
  function modal(d: HTMLDialogElement) { d.showModal(); } // native modal: Esc closes, focus is trapped

  async function save() {
    const f = form;
    if (!f.kind) return;
    const device =
      f.kind === 'bambu' ? { kind: 'bambu', id: '', name: f.name || 'P1S', host: f.host.trim(), serial: f.serial.trim() }
      : isSender(f.kind)
        ? { kind: 'sender', id: '', name: f.name || 'CNC', app: f.kind, url: senderUrl(f.url, SENDERS[f.kind].port), user: f.kind === 'cncjs' ? f.user.trim() || null : null,
            machine: f.kind === 'gsender' ? f.machine.trim() || null : null }
      : isCnc(f.kind)
        ? { kind: 'grbl', id: '', name: f.name || (f.kind === 'fluidnc' ? 'FluidNC' : f.kind === 'genmitsu' ? 'Genmitsu' : 'CNC'), host: f.host.trim(), port: Number(f.port),
            udp: f.kind === 'grbl' && f.udp, camera_url: f.camera_url.trim() || null, fluidnc: f.kind === 'fluidnc' }
      : { kind: 'moonraker', id: '', name: f.name || 'Klipper', url: f.url.trim() };
    try {
      if (adding === 'edit') {
        const d = await invoke<Device>('update_device', { device: { ...device, id: editId }, secret: f.secret || null });
        devices = devices.map((x) => (x.id === d.id ? d : x));
        msg = `saved ${d.name}: ${where(d)}`;
      } else {
        devices.push(await invoke<Device>('add_device', { device, secret: f.secret || null }));
        msg = `added ${device.name}`;
      }
      form = blankForm();
      adding = null;
    } catch (e) { fail(e); }
  }

  // Reconnect now instead of waiting for the next automatic retry.
  let retrying = $state<Record<string, boolean>>({});
  async function retry(d: Device) {
    retrying[d.id] = true;
    try { await invoke('retry_device', { id: d.id }); } catch (e) { fail(e); }
    setTimeout(() => delete retrying[d.id], 3000); // long enough for a sender or printer to answer
  }

  async function remove(d: Device) {
    if (confirming !== d.id) return (confirming = d.id);
    confirming = null;
    if (selected === d.id) close();
    stopCam(d.id);
    stopCam(extraId(d));
    try {
      await invoke('remove_device', { id: d.id });
      devices = devices.filter((x) => x.id !== d.id);
      delete status[d.id];
      if (thumbs[d.id]) URL.revokeObjectURL(thumbs[d.id]);
      delete thumbs[d.id];
    } catch (e) { fail(e); }
  }

  async function scan() {
    scanning = true; found = null; msg = '';
    try {
      found = await invoke<Found[]>('discover');
    } catch (e) { fail(e); }
    scanning = false;
  }

  // ---------- notification services ----------

  const kindOfN = (id: string) => nKinds.find((k) => k.id === id);
  function openNotifier(kind: string, n?: Notifier) {
    nForm = { id: n?.id ?? '', kind, name: n?.name ?? '', values: { ...(n?.config ?? {}) } };
  }
  /** Add or update. `values` = the form's fields (omit to keep the config); secret boxes left empty keep what's stored. */
  async function saveNotifier(n: Notifier, values?: Record<string, string>) {
    const config: Record<string, string> = {}, secrets: Record<string, string> = {};
    for (const f of values ? kindOfN(n.kind)?.fields ?? [] : []) {
      const v = (values![f.key] ?? '').trim();
      if (f.input === 'secret') secrets[f.key] = v; else if (v) config[f.key] = v;
    }
    try {
      cfg.notifiers = await invoke<Notifier[]>('save_notifier', { notifier: { ...n, config: values ? config : n.config }, secrets });
      return true;
    } catch (e) { fail(e); return false; }
  }
  async function submitNotifier() {
    if (!nForm) return;
    const f = nForm;
    const base: Notifier = cfg.notifiers.find((x) => x.id === f.id) ?? { id: '', kind: f.kind, name: '', enabled: true, events: { finished: true, progress: true, failed: true, cancelled: true, paused: true, alarm: true, stuck: true, bed_cool: true, maintenance: true, plug: true }, config: {} };
    if (await saveNotifier({ ...base, name: f.name.trim() }, f.values)) {
      msg = `${f.name.trim() || kindOfN(f.kind)?.label} saved; secrets are in the system keychain`;
      nForm = null; nAdd = '';
    }
  }
  async function removeNotifier(id: string) {
    try { cfg.notifiers = await invoke<Notifier[]>('remove_notifier', { id }); nForm = null; } catch (e) { fail(e); }
  }
  async function testNotifier(n: Notifier) {
    try { await invoke('test_notifier', { id: n.id }); msg = `test sent to ${n.name}`; } catch (e) { fail(e); }
  }

  async function saveSettings(patch: Partial<Settings>) {
    const next = { ...cfg, ...patch };
    next.milestones = [...new Set(next.milestones)].sort((a, b) => a - b);
    try {
      await invoke('set_settings', { settings: next });
      cfg = next;
    } catch (e) { fail(e); }
  }
  const setMilestones = (milestones: number[]) => saveSettings({ milestones });
  // Per-service switches: [key, label, posts a photo, why it can't fire right now].
  const eventList = $derived<[keyof Events, string, boolean, string | null][]>([
    ['finished', 'job finished', true, cfg.milestones.includes(100) ? null : 'finish alert is off in notifications'],
    ['progress', 'progress marks', false, cfg.milestones.some((m) => m < 100) ? null : 'no marks set in notifications'],
    ['failed', 'job failed', true, null],
    ['cancelled', 'job cancelled', true, null],
    ['paused', 'job paused', true, null],
    ['alarm', 'CNC alarm', true, null],
    ['stuck', 'job stuck', true, cfg.stall_min || cfg.sender_stall_s ? null : 'off in walk-away alerts'],
    ['bed_cool', 'bed cooled', false, cfg.bed_cool ? null : 'off in walk-away alerts'],
    ['maintenance', 'maintenance due', false, null],
    ['plug', 'smart plug failed', false, null],
  ]);
  function setMode(m: typeof alertMode) {
    alertMode = m;
    if (m === 'off') saveSettings({ notify: false });
    else if (m === 'finish') saveSettings({ notify: true, milestones: [100] });
    else saveSettings({ notify: true, milestones: cfg.milestones.join() === '100' ? [25, 50, 75, 100] : cfg.milestones });
  }
  const toggleMark = (m: number) => setMilestones(cfg.milestones.includes(m) ? cfg.milestones.filter((x) => x !== m) : [...cfg.milestones, m]);

  // ---------- formatting ----------

  const deg = (v?: number) => (v == null ? '---' : Math.round(v) + '°');
  const eta = (m: number) => `${Math.floor(m / 60)}h ${String(Math.round(m % 60)).padStart(2, '0')}m`;
  const where = (d: Device) => (d.kind === 'moonraker' || d.kind === 'sender' ? d.url : d.kind === 'grbl' ? `${d.host}:${d.port}${d.udp ? '/udp' : ''}` : d.host);
  const kindLabel = { bambu: 'BAMBU', moonraker: 'KLIPPER', grbl: 'GRBL', sender: 'SENDER' } as const;
  const kindOf = (d: { kind: Kind; fluidnc?: boolean; app?: App }) =>
    d.kind === 'grbl' && d.fluidnc ? 'FLUIDNC' : d.kind === 'sender' && d.app ? SENDERS[d.app].tag : kindLabel[d.kind];
  const stateOf = (s?: Status) => (!s ? 'connecting' : !s.online ? (s.state ? 'offline' : 'connecting') : s.state || 'connecting');
  // A CNC job reuses the printer states; just say "running" instead of "printing".
  const label = (d: Device, st: string) => (cnc(d) && st === 'printing' ? 'running' : st);

  // ---------- digital rain (themes with --rain: 1, off for reduced motion) ----------

  function startRain() {
    const ctx = rain.getContext('2d')!;
    const glyphs = 'ｱｲｳｴｵｶｷｸｹｺｻｼｽｾｿﾀﾁﾂﾃﾄ0123456789<>/{}[]$#*+=G01XYZ';
    const size = 16;
    let drops: number[] = [];
    const resize = () => {
      rain.width = innerWidth; rain.height = innerHeight;
      drops = Array.from({ length: Math.ceil(innerWidth / size) }, () => Math.random() * -50);
    };
    resize();
    addEventListener('resize', resize);
    const timer = setInterval(() => {
      const css = getComputedStyle(document.documentElement);
      const on = css.getPropertyValue('--rain').trim() === '1' && !matchMedia('(prefers-reduced-motion: reduce)').matches;
      if (!on || document.hidden) { ctx.clearRect(0, 0, rain.width, rain.height); return; }
      ctx.fillStyle = css.getPropertyValue('--bg').trim() + '22'; // fade trail
      ctx.fillRect(0, 0, rain.width, rain.height);
      ctx.fillStyle = css.getPropertyValue('--accent').trim();
      ctx.font = `${size}px monospace`;
      drops.forEach((y, i) => {
        ctx.fillText(glyphs[(Math.random() * glyphs.length) | 0], i * size, y * size);
        drops[i] = y * size > rain.height && Math.random() > 0.975 ? 0 : y + 1;
      });
    }, 60);
    return () => { clearInterval(timer); removeEventListener('resize', resize); };
  }
</script>

<canvas bind:this={rain} class="rain" aria-hidden="true"></canvas>

<div class="shell" class:scanlines>
  <header>
    <div class="brand"><span class="prompt">&gt;_</span> MAKERMON<span class="cursor">█</span></div>
    <div class="tabs" role="tablist" aria-label="Sections">
      <button role="tab" aria-selected={tab === 'dash'} onclick={() => goTab('dash')}>[ DASHBOARD ]</button>
      <button role="tab" aria-selected={tab === 'projects'} onclick={() => goTab('projects')}>[ PROJECTS ]</button>
      <button role="tab" aria-selected={tab === 'history'} onclick={() => { goTab('history'); loadHistory(); }}>[ HISTORY ]</button>
      <button role="tab" aria-selected={tab === 'config'} onclick={() => goTab('config')}>[ CONFIG ]</button>
    </div>
    <div class="sys dim">
      NODES <b>{devices.length}</b> · RUN <b class="printing">{running}</b> · ALERT <b class={alerts ? 'failed' : ''}>{alerts}</b>
    </div>
  </header>

  {#if update && !updateHidden}
    <p class="msg"><span>&gt; MakerMon {update.version} is available <span class="dim">(you have {update.current})</span></span>
      <span><button class="link" onclick={() => invoke('open_release').catch(fail)}>[ download ]</button> <button class="link" onclick={() => (updateHidden = true)} aria-label="Dismiss">[x]</button></span></p>
  {/if}
  {#if msg}
    <p class="msg" role="alert"><span>&gt; {msg}</span><button class="link" onclick={() => (msg = '')} aria-label="Dismiss">[x]</button></p>
  {/if}

  {#snippet screen(d: Device, s: Status | undefined, st: string)}
    {@const img = cams[d.id] || thumbs[d.id]}
    {#if rtcStream[d.id]}
      <video data-cam={d.id} use:stream={rtcStream[d.id]} autoplay muted playsinline aria-label="{d.name} camera"></video>
    {:else if img}
      <img src={img} alt="{d.name} camera" />
    {:else}
      <div class="placeholder" style="--icon: url({cnc(d) ? '/grbl.svg' : '/printer.svg'})"></div>
    {/if}
    <span class="badge state {st}">{label(d, st)}</span>
    {#if d.id in cams}<span class="badge live">● LIVE</span>{/if}
    {#if st === 'printing' || st === 'paused'}<span class="bar" style="width: {s?.progress ?? 0}%"></span>{/if}
  {/snippet}

  {#snippet stats(d: Device, s: Status | undefined, st: string)}
    {@const active = st === 'printing' || st === 'paused'}
    <dl>
      {#if s?.file}<dt>FILE</dt><dd class="file">{s.file}</dd>{/if}
      {#if active}
        <dt>PROG</dt><dd>{Math.round(s?.progress ?? 0)}%{#if s?.layer}<span class="dim"> · L{s.layer}</span>{/if}</dd>
        {#if s?.remaining_min != null}<dt>ETA</dt><dd>{eta(s.remaining_min)}</dd>{/if}
      {/if}
      {#if cnc(d)}
        <dt>POS</dt><dd>{s?.pos ?? '---'}</dd>
        <dt>F/S</dt><dd>{s?.feed != null ? Math.round(s.feed) : '---'} / {s?.spindle != null ? Math.round(s.spindle) : '---'}</dd>
      {:else}
        <dt>TEMP</dt><dd>N {deg(s?.nozzle)} <span class="dim">·</span> B {deg(s?.bed)}</dd>
      {/if}
      <dt>ADDR</dt><dd class="dim">{where(d)}</dd>
    </dl>
    {#if s?.error}<div class="err">! {s.error} <button class="link" disabled={retrying[d.id]} onclick={(e) => { e.stopPropagation(); retry(d); }}>{retrying[d.id] ? '[ retrying… ]' : '[ retry ]'}</button></div>{/if}
    {#if s?.paused && (s.paused.at || s.paused.reason)}<div class="warn">⏸ paused{#if s.paused.at} at line {s.paused.at.line} of {s.paused.at.total}{/if}{#if s.paused.reason}: {s.paused.reason}{/if}</div>{/if}
    {#if s?.stalled}<div class="warn">⚠ stopped at line {s.stalled.line} of {s.stalled.total}: shown as running, but no G-code lines have moved for {cfg.sender_stall_s} s. Check the controller's connection</div>{/if}
    {#if dueTasks(d.id).length}<div class="warn">⚙ maintenance due: {dueTasks(d.id).map((t) => t.name).join(', ')}</div>{/if}
  {/snippet}

  {#if tab === 'dash' && sel}
    {@const d = sel}
    {@const s = status[d.id]}
    {@const st = stateOf(s)}
    {@const busy = st === 'printing' || st === 'paused'}
    {@const online = !!s?.online}
    {@const shop = shopOf(d.id)}
    <div class="drill" role="tabpanel">
      <div class="drill-head">
        <button onclick={close}>[ &lt; back ]</button>
        <h2>{d.name}</h2>
        <span class="dim">{kindOf(d)} · {where(d)}</span>
      </div>

      <div class="drill-grid">
        <div class="controls">
        <div class="panel viewer">
          <div class="thumb">{@render screen(d, s, st)}</div>
          {#if hasCamera(d)}
            {@const failed = camFail[d.id]}
            {@const wait = failed ? Math.ceil((failed.until - now) / 1000) : 0}
            {#if camNote[d.id]}<p class="warn">camera: {camNote[d.id]}</p>{/if}
            {#if failed}
              <p class="err">camera gave up: {failed.error}</p>
              <div><button disabled={wait > 0} onclick={() => startCam(d.id)}>{wait > 0 ? `[ retry in ${wait}s ]` : '[ retry camera ]'}</button></div>
            {:else}
              <div><button onclick={() => (d.id in cams ? stopCam(d.id) : (d.kind === 'moonraker' && builtin(d) ? startRtc : startCam)(d.id))}>{d.id in cams ? '[ stop feed ]' : '[ live feed ]'}</button></div>
            {/if}
          {/if}
          {@render stats(d, s, st)}
        </div>

        <section class="panel">
          <h2>// extra camera</h2>
          {#if d.cam && builtin(d)}
            {@const x = extraId(d)}
            {@const ximg = cams[x] || thumbs[x]}
            {@const xfail = camFail[x]}
            {@const xwait = xfail ? Math.ceil((xfail.until - now) / 1000) : 0}
            <div class="thumb">
              {#if ximg}<img src={ximg} alt="{d.name} extra camera" />{:else}<div class="placeholder" style="--icon: url(/printer.svg)"></div>{/if}
              {#if x in cams}<span class="badge live">● LIVE</span>{/if}
            </div>
            {#if camNote[x]}<p class="warn">camera: {camNote[x]}</p>{/if}
            {#if xfail}
              <p class="err">camera gave up: {xfail.error}</p>
              <div><button disabled={xwait > 0} onclick={() => startCam(x)}>{xwait > 0 ? `[ retry in ${xwait}s ]` : '[ retry camera ]'}</button></div>
            {:else}
              <div><button onclick={() => (x in cams ? stopCam(x) : startCam(x))}>{x in cams ? '[ stop feed ]' : '[ live feed ]'}</button></div>
            {/if}
          {/if}
          {#if camEdit === d.id}
            <form class="checks" onsubmit={(e) => { e.preventDefault(); const { password, ...cam } = camForm; saveCam(d, { ...cam, photos: builtin(d) && cam.photos }, password || null); }}>
              <label>type
                <select bind:value={camForm.kind}>
                  <option value="onvif">ONVIF camera</option>
                  <option value="rtsp">RTSP stream</option>
                  <option value="http">HTTP snapshot / MJPEG</option>
                </select>
              </label>
              <label>{camForm.kind === 'onvif' ? 'address' : 'url'}
                <input bind:value={camForm.url} required placeholder={camForm.kind === 'onvif' ? '192.168.1.80 (or http://192.168.1.80:2020)' : camForm.kind === 'rtsp' ? 'rtsp://192.168.1.80:554/stream2 (password below)' : 'http://192.168.1.80/snapshot.jpg'} />
              </label>
              {#if camForm.kind === 'onvif'}
                <div class="btns">
                  <button type="button" onclick={findCams} disabled={findingCams}>{findingCams ? '[ looking… ]' : '[ find onvif cameras ]'}</button>
                  {#if foundCams && !foundCams.length}<span class="dim">none answered (ONVIF may be off in the camera's settings)</span>{/if}
                </div>
                {#each foundCams ?? [] as c (c.url)}
                  <button type="button" class="row" onclick={() => (camForm.url = c.url)}>{c.name} <span class="dim">{c.url}</span></button>
                {/each}
              {/if}
              <label>username <input bind:value={camForm.user} autocomplete="off" placeholder="admin" /></label>
              <label>password <input type="password" bind:value={camForm.password} autocomplete="off" placeholder={d.cam ? '(unchanged)' : ''} /></label>
              {#if builtin(d)}<label><input type="checkbox" bind:checked={camForm.photos} /> use for thumbnails and alert photos</label>{/if}
              <p class="dim">
                {camForm.kind === 'rtsp' ? 'tip: use the camera\'s substream (lower resolution) for a lighter live view.' : camForm.kind === 'onvif' ? 'MakerMon asks the camera for its stream and snapshot addresses. The password is kept in the system keychain.' : 'any URL that returns a JPEG, or an MJPEG stream.'}
              </p>
              <div class="row"><button type="button" onclick={() => (camEdit = null)}>[ cancel ]</button><button type="submit">[ save ]</button></div>
            </form>
          {:else if d.cam}
            <p><span class="tag">{d.cam.kind.toUpperCase()}</span> {d.cam.url}{#if d.cam.user} <span class="dim">as {d.cam.user}</span>{/if}</p>
            {#if !builtin(d)}<p class="dim">shown above as this machine's camera, and used for thumbnails and alert photos.</p>
            {:else}<label><input type="checkbox" checked={d.cam.photos} onchange={() => saveCam(d, { ...d.cam!, photos: !d.cam!.photos })} /> use for thumbnails and alert photos</label>{/if}
            {#if d.cam.kind !== 'http' && !ffmpegOk}<p class="warn">this build has no ffmpeg, so RTSP video won't play{d.cam.kind === 'onvif' ? ' (ONVIF snapshots still work)' : ''}.</p>{/if}
            <div class="row">
              <button onclick={() => editCam(d)}>[ edit ]</button>
              <button class="danger" onblur={() => (confirming = null)} onclick={() => confirmThen('rmcam', () => saveCam(d, null))}>{confirming === 'rmcam' ? '[ confirm remove ]' : '[ remove ]'}</button>
            </div>
          {:else}
            <p class="dim">add an RTSP, ONVIF or HTTP camera, e.g. one on the bed or the bit.</p>
            <div><button onclick={() => editCam(d)}>[ + add camera ]</button></div>
          {/if}
        </section>

        <section class="panel">
          <h2>// upkeep</h2>
          <form class="btns" onsubmit={(e) => { e.preventDefault(); const v = Number(new FormData(e.currentTarget).get('h')); if (v >= 0) saveShop(d.id, { hours: v }, true); }}>
            <span>run time <b>{hrs(shop.hours)}</b></span>
            <input name="h" type="number" min="0" step="0.1" placeholder="set h" aria-label="Set run hours" />
            <button>[ set ]</button>
          </form>
          <p class="dim">counted while a job runs (not paused). Set it once if the machine already has hours on it.</p>
          {#each shop.tasks as t, i}
            {@const left = t.every - (shop.hours - t.last)}
            <div class="row">
              <span class={left <= 0 ? 'warn' : ''}>{t.name} <span class="dim">every {t.every} h ·</span> {left <= 0 ? 'DUE' : `${hrs(left)} left`}</span>
              <span>
                <button onclick={() => saveShop(d.id, { tasks: shop.tasks.map((x, j) => (j === i ? { ...x, last: shop.hours } : x)) })}>[ done ]</button>
                <button class="danger" onclick={() => saveShop(d.id, { tasks: shop.tasks.filter((_, j) => j !== i) })}>[ rm ]</button>
              </span>
            </div>
          {/each}
          <form class="btns" onsubmit={async (e) => { e.preventDefault(); if (await saveShop(d.id, { tasks: [...shop.tasks, { name: newTask.name.trim(), every: Number(newTask.every), last: shop.hours }] })) newTask.name = ''; }}>
            <input bind:value={newTask.name} placeholder={cnc(d) ? 'check router brushes' : 'lube rails / swap nozzle'} aria-label="Maintenance task" required style="flex: 1; width: auto" />
            <span class="dim">every</span><input type="number" min="0.1" step="0.1" bind:value={newTask.every} aria-label="Interval in hours" required /><span class="dim">h</span>
            <button>[ + add ]</button>
          </form>
        </section>

        <section class="panel">
          <h2>// smart plugs</h2>
          <p class="dim">switch a Shelly / Tasmota / Kasa / WiZ plug when a job starts, ends or alarms: dust collector, air assist, enclosure fan, or cut power on an alarm. Plugs must be reachable on the LAN.</p>
          {#each shop.plugs as p, i}
            <div class="row">
              <span>{plugText(p)}</span>
              <span>
                <button onclick={() => testPlug(p, `${d.id}:${i}`)}>[ test ]</button>
                <button class="danger" onclick={() => saveShop(d.id, { plugs: shop.plugs.filter((_, j) => j !== i) })}>[ rm ]</button>
              </span>
            </div>
            {@render plugResult(`${d.id}:${i}`)}
          {/each}
          <form class="plugform" onsubmit={async (e) => { e.preventDefault(); if (await saveShop(d.id, { plugs: [...shop.plugs, { ...newPlug, delay: Number(newPlug.delay) || 0 }] })) newPlug.host = ''; }}>
            <label>when <select bind:value={newPlug.event}>{#each Object.entries(EVENTS) as [v, l]}<option value={v}>{l}</option>{/each}</select></label>
            <label>plug <select bind:value={newPlug.kind}>{#each Object.entries(PLUGS) as [v, l]}<option value={v}>{l}</option>{/each}</select></label>
            <label>{newPlug.kind === 'url' ? 'url' : 'ip'} <input bind:value={newPlug.host} placeholder={newPlug.kind === 'url' ? 'http://homeassistant.local:8123/api/webhook/dust-on' : '192.168.1.40'} required /></label>
            {#if newPlug.kind !== 'url'}
              <label>turn <select bind:value={newPlug.on}><option value={true}>on</option><option value={false}>off</option></select></label>
            {/if}
            <label>after <input type="number" min="0" max="3600" bind:value={newPlug.delay} /> <span class="dim">s</span></label>
            <div class="btns"><button type="button" onclick={() => testPlug(newPlug, `${d.id}:new`)}>[ test ]</button><button>[ + add rule ]</button></div>
          </form>
          {@render plugResult(`${d.id}:new`)}
        </section>
        </div>

        {#if d.kind === 'sender'}
        <div class="controls">
          <section class="panel">
            <h2>// job</h2>
            <p>Watch only: run, pause and stop this machine from {senderName(d)}.</p>
            <p class="dim">MakerMon listens to {senderName(d)} and never sends the machine anything, so {senderName(d)} keeps the controller's one connection.</p>
          </section>
        </div>
        {:else}
        <fieldset class="controls" disabled={!online}>
          <section class="panel">
            <div class="title"><h2>// job</h2>{#if !online}<span class="warn">offline: controls disabled</span>{/if}</div>
            <div class="btns">
              <button onclick={() => ctl({ action: 'pause' }, d.kind === 'grbl' ? 'feed hold' : 'pause')} disabled={st !== 'printing'}>[ {d.kind === 'grbl' ? 'feed hold' : 'pause'} ]</button>
              <button onclick={() => ctl({ action: 'resume' }, 'resume')} disabled={st !== 'paused'}>[ resume ]</button>
              <button class="danger" disabled={!busy} onblur={() => (confirming = null)} onclick={() => confirmThen('stop', () => ctl({ action: 'stop' }, d.kind === 'grbl' ? 'soft reset (stop)' : 'stop'))}>
                {confirming === 'stop' ? '[ confirm stop ]' : '[ stop ]'}
              </button>
              {#if d.kind === 'moonraker'}
                <button class="estop" onclick={() => ctl({ action: 'e_stop' }, 'EMERGENCY STOP')}>[ E-STOP ]</button>
              {/if}
            </div>
          </section>

          <section class="panel">
            <div class="title"><h2>// motion</h2>{#if busy}<span class="warn">locked: job running</span>{/if}</div>
            <div class="motion">
              <div class="pad" role="group" aria-label="Jog X/Y">
                <span></span><button disabled={busy} onclick={() => jog('Y', 1)}>Y+</button><span></span>
                <button disabled={busy} onclick={() => jog('X', -1)}>X-</button>
                <button disabled={busy} onclick={() => ctl({ action: 'home' }, d.kind === 'grbl' ? '$H home' : 'G28 home')} aria-label="Home all axes" title="Home all axes">⌂</button>
                <button disabled={busy} onclick={() => jog('X', 1)}>X+</button>
                <span></span><button disabled={busy} onclick={() => jog('Y', -1)}>Y-</button><span></span>
              </div>
              <div class="zcol" role="group" aria-label="Jog Z">
                <button disabled={busy} onclick={() => jog('Z', 1)}>Z+</button>
                <button disabled={busy} onclick={() => jog('Z', -1)}>Z-</button>
              </div>
              <div class="opts">
                <label>step mm
                  <select bind:value={step}>{#each [0.1, 1, 10, 50] as v}<option value={v}>{v}</option>{/each}</select>
                </label>
                <label>feed mm/min <input type="number" min="1" max="20000" bind:value={feed} /></label>
                {#if d.kind === 'grbl'}
                  <button disabled={busy} onclick={() => ctl({ action: 'unlock' }, '$X unlock')}>[ unlock $X ]</button>
                {/if}
              </div>
            </div>
          </section>

          {#if d.kind !== 'grbl'}
            <section class="panel">
              <h2>// thermal</h2>
              <form class="trow" onsubmit={(e) => { e.preventDefault(); if (nozzleT != null) temp(false, nozzleT); }}>
                <span>nozzle <b>{deg(s?.nozzle)}</b></span>
                <input type="number" min="0" max="320" bind:value={nozzleT} placeholder="target °C" aria-label="Nozzle target" />
                <button disabled={nozzleT == null}>[ set ]</button>
              </form>
              <form class="trow" onsubmit={(e) => { e.preventDefault(); if (bedT != null) temp(true, bedT); }}>
                <span>bed <b>{deg(s?.bed)}</b></span>
                <input type="number" min="0" max="120" bind:value={bedT} placeholder="target °C" aria-label="Bed target" />
                <button disabled={bedT == null}>[ set ]</button>
              </form>
              <div class="btns">
                {#each PRESETS as [name, n, b]}
                  <button onclick={() => { temp(false, n); temp(true, b); }}>[ {name} {n ? `${n}/${b}` : ''} ]</button>
                {/each}
              </div>
            </section>
          {/if}

          <section class="panel">
            <h2>// machine</h2>
            {#if d.kind === 'bambu'}
              <div class="btns">
                <span class="dim">light</span>
                <button onclick={() => ctl({ action: 'light', on: true }, 'chamber light on')}>[ on ]</button>
                <button onclick={() => ctl({ action: 'light', on: false }, 'chamber light off')}>[ off ]</button>
              </div>
              <div class="btns">
                <span class="dim">speed</span>
                {#each ['silent', 'standard', 'sport', 'ludicrous'] as n, i}
                  <button disabled={!busy} onclick={() => ctl({ action: 'speed', level: i + 1 }, `speed ${n}`)}>[ {n} ]</button>
                {/each}
              </div>
              <p class="dim">No response to commands? Recent firmware only takes LAN control with LAN Only + Developer Mode on.</p>
            {:else if d.kind === 'moonraker'}
              <form class="btns" onsubmit={(e) => { e.preventDefault(); ctl({ action: 'speed_pct', pct: speedPct }, `speed ${speedPct}%`); }}>
                <span class="dim">speed %</span>
                <input type="number" min="10" max="300" bind:value={speedPct} aria-label="Speed factor percent" />
                <button>[ set ]</button>
              </form>
              <div class="btns">
                <button class="danger" onblur={() => (confirming = null)} onclick={() => confirmThen('restart', () => ctl({ action: 'reset' }, 'firmware restart'))}>
                  {confirming === 'restart' ? '[ confirm restart ]' : '[ firmware restart ]'}
                </button>
              </div>
            {:else}
              {#each [false, true] as spindle}
                <div class="btns">
                  <span class="dim">{spindle ? 'spindle' : 'feed'} ovr</span>
                  <button onclick={() => override(spindle, -10)}>[ -10% ]</button>
                  <button onclick={() => override(spindle, 0)}>[ 100% ]</button>
                  <button onclick={() => override(spindle, 10)}>[ +10% ]</button>
                </div>
              {/each}
              <div class="btns">
                <button class="danger" onblur={() => (confirming = null)} onclick={() => confirmThen('reset', () => ctl({ action: 'reset' }, 'soft reset ^X'))}>
                  {confirming === 'reset' ? '[ confirm reset ]' : '[ soft reset ^X ]'}
                </button>
              </div>
            {/if}
          </section>

          <section class="panel">
            <div class="title"><h2>// macros</h2>{#if busy}<span class="warn">locked: job running</span>{/if}</div>
            <div class="btns">
              {#each shop.macros as m, i}
                <span class="macro">
                  <button disabled={busy} title={m.gcode} onclick={() => runMacro(m)}>[ {m.name} ]</button><button class="link danger" aria-label="Remove {m.name}" onclick={() => saveShop(d.id, { macros: shop.macros.filter((_, j) => j !== i) })}>✕</button>
                </span>
              {:else}
                <span class="dim">none yet: e.g. park, probe Z, cooldown</span>
              {/each}
            </div>
            <form class="plugform" onsubmit={async (e) => { e.preventDefault(); if (await saveShop(d.id, { macros: [...shop.macros, { name: newMacro.name.trim(), gcode: newMacro.gcode }] })) newMacro = { name: '', gcode: '' }; }}>
              <label>name <input bind:value={newMacro.name} placeholder="park" required /></label>
              <label>g-code <span class="dim">(one command per line)</span>
                <textarea bind:value={newMacro.gcode} rows="3" spellcheck="false" required placeholder={d.kind === 'grbl' ? 'G91\nG0 Z10\nG90\nG53 G0 X0 Y0' : d.kind === 'moonraker' ? 'PARK  (or any Klipper macro / G-code)' : 'G28\nM104 S0\nM140 S0'}></textarea>
              </label>
              <div><button>[ + add macro ]</button></div>
            </form>
          </section>

          <section class="panel console">
            <h2>// console</h2>
            <form class="trow" onsubmit={sendLine}>
              <span class="prompt">&gt;</span>
              <input bind:value={gline} disabled={busy} placeholder={busy ? 'locked: job running' : 'G-code, e.g. G0 X10'} aria-label="G-code line" autocomplete="off" spellcheck="false" />
              <button disabled={busy || !gline.trim()}>[ send ]</button>
            </form>
            <pre class="log" aria-live="polite">{#each log as l}<span class={l.ok ? '' : 'err'}>{l.text}
</span>{:else}<span class="dim">no commands sent</span>{/each}</pre>
          </section>
        </fieldset>
        {/if}
      </div>
    </div>
  {:else if tab === 'dash'}
    {#if devices.some(hasCamera)}
      <div class="gridbar"><button onclick={toggleGrid}>{gridLive ? '[ stop live grid ]' : '[ live grid ]'}</button>{#if gridLive}<span class="dim">all cameras streaming · the P1S allows one viewer, so Bambu Studio / Handy lose its feed</span>{/if}</div>
    {/if}
    <div class="grid" role="tabpanel">
      {#each devices as d (d.id)}
        {@const s = status[d.id]}
        {@const st = stateOf(s)}
        <section class="card {st}">
          <div class="thumb">{@render screen(d, s, st)}</div>
          <div class="body">
            <div class="title">
              <h2><button class="open" onclick={() => open(d)} aria-label="Open {d.name} controls">{d.name}</button></h2>
              <span class="dim">{kindOf(d)}</span>
            </div>
            {@render stats(d, s, st)}
          </div>
        </section>
      {:else}
        <div class="empty">
          <p>&gt; no nodes registered<span class="cursor">█</span></p>
          <button onclick={() => (tab = 'config')}>[ open config ]</button>
        </div>
      {/each}
    </div>
  {:else if tab === 'projects'}
    <div class="history" role="tabpanel">
      <div class="gridbar">
        <span class="dim">finished jobs count toward the project that lists their file, oldest project first</span>
        <span class="spacer"></span>
        <button onclick={() => editProject()} disabled={pEdit?.id === null}>[ + new project ]</button>
      </div>
      {#if pEdit?.id === null}<section class="panel">{@render projectForm()}</section>{/if}
      {#each pSorted as p (p.id)}
        {@const t = pTotals(p)}
        {@const sh = pv.sheets[p.id]}
        {@const waiting = pv.pending[p.id] ?? 0}
        <section class="panel" class:archived={!p.active}>
          {#if pEdit?.id === p.id}
            {@render projectForm()}
          {:else}
            <div class="title">
              <h2>// {p.name} {#if pComplete(p)}<span class="tag done">complete</span>{:else if !p.active}<span class="tag">archived</span>{/if}</h2>
              <span><button class="link" onclick={() => openSheet(p.id)} aria-expanded={sheetFor === p.id}>[ sheet ]</button> <button class="link" onclick={() => editProject(p)}>[ edit ]</button></span>
            </div>
            <div class="meter" role="progressbar" aria-valuenow={Math.round(t.pct)} aria-label="{p.name}: {t.done} of {t.qty} parts"><span style="width: {t.pct}%"></span></div>
            <p class="dim">{t.done} / {t.qty} parts{#if t.left} · {t.left} file{t.left === 1 ? '' : 's'} to go{/if}
              {#if p.sheet} · {#if sh?.error}<span class="warn">sheet: {sh.error}{#if waiting} ({waiting} waiting, retrying each minute){/if}</span>{:else}sheet{sh?.name ? ` "${sh.name}"` : ''}{#if waiting} · sending {waiting}…{/if}{/if}{/if}</p>
            {#if sheetFor === p.id}{@render sheetSetup(p)}{/if}
            {#if p.parts.length}
              <table>
                <thead><tr><th>file</th><th>parts</th><th class="mini"></th><th>jobs left</th></tr></thead>
                <tbody>
                  {#each p.parts as x (x.file)}
                    <tr class:finished={x.done >= x.qty}>
                      <td class="file">{x.file}</td>
                      <td>{x.done} / {x.qty}{#if x.per > 1}<span class="dim"> · {x.per} per job</span>{/if}</td>
                      <td class="mini"><div class="meter"><span style="width: {Math.min(100, (x.done / x.qty) * 100)}%"></span></div></td>
                      <td>{x.done >= x.qty ? '✓' : Math.ceil((x.qty - x.done) / x.per)}</td>
                    </tr>
                  {/each}
                </tbody>
              </table>
            {:else}
              <p class="dim">no files yet: [ edit ] and paste a list.</p>
            {/if}
          {/if}
        </section>
      {:else}
        {#if !pEdit}
          <section class="panel">
            <p class="dim">no projects yet. A project is a list of files and how many of each you need. As jobs finish, MakerMon counts them toward the project that lists the file, so you can see what's left without ticking anything off. Each project can also log its jobs to a Google Sheet.</p>
          </section>
        {/if}
      {/each}
    </div>
  {:else if tab === 'history'}
    <div class="history" role="tabpanel">
      <div class="gridbar">
        <label>machine <select bind:value={hDev}><option value="all">all machines</option>{#each hDevices as [id, name] (id)}<option value={id}>{name}</option>{/each}</select></label>
        <label>range <select bind:value={hDays}>{#each [7, 30, 90, 365] as n}<option value={n}>last {n} days</option>{/each}</select></label>
        <span class="spacer"></span>
        <button onclick={exportHistory} disabled={!jobs.length}>[ export csv ]</button>
        <button class="danger" disabled={!jobs.length} onblur={() => (confirming = null)} onclick={() => confirmThen('clearhist', clearHistory)}>{confirming === 'clearhist' ? '[ confirm clear ]' : '[ clear ]'}</button>
      </div>

      <div class="tiles">
        <div class="panel"><span class="dim">JOBS</span><b>{hStats.n}</b></div>
        <div class="panel"><span class="dim">RUN TIME</span><b>{hStats.h.toFixed(1)} h</b></div>
        <div class="panel"><span class="dim">FINISHED</span><b>{hStats.rate == null ? '---' : `${hStats.rate}%`}</b></div>
        <div class="panel"><span class="dim">AVG JOB</span><b>{hStats.n ? dur(hStats.avg * 3600) : '---'}</b></div>
      </div>

      <section class="panel">
        <h2>// run hours per day</h2>
        {#if hJobs.length}
          <div class="chart">
            <svg viewBox="0 0 {CW} {CH}" role="img" aria-label="Run hours per day, last {hDays} days: {hStats.h.toFixed(1)} hours over {hStats.n} jobs. The table below lists every job.">
              {#each Array.from({ length: Math.round(hMax / hStep) + 1 }, (_, i) => i * hStep) as v}
                <line x1={PL} x2={CW} y1={yOf(v)} y2={yOf(v)} class="gridline" />
                <text x={PL - 6} y={yOf(v) + 4} text-anchor="end" class="axis">{v}h</text>
              {/each}
              {#each hDaysData as d, i}
                {#if d.h > 0}<path d={barPath(PL + i * bw + 1, Math.max(bw - 2, 1), d.h)} class="bar" class:hot={hTip?.i === i} />{/if}
                {#if i % Math.ceil(hDays / 6) === 0}<text x={PL + i * bw + bw / 2} y={CH - 6} text-anchor="middle" class="axis">{shortDate(d.date)}</text>{/if}
                <!-- hit target: the whole column, wider than the bar -->
                <rect x={PL + i * bw} y={PT} width={bw} height={CH - PT - PB} fill="transparent" role="presentation" onmouseenter={() => (hTip = { i })} onmouseleave={() => (hTip = null)} />
              {/each}
            </svg>
            {#if hTip}
              {@const d = hDaysData[hTip.i]}
              <div class="tip" style="left: {((PL + hTip.i * bw + bw / 2) / CW) * 100}%">
                <b>{shortDate(d.date)}</b><br />{d.h.toFixed(1)} h · {d.n} job{d.n === 1 ? '' : 's'}
              </div>
            {/if}
          </div>
        {:else}
          <p class="dim">no finished jobs in this range yet. Jobs are recorded from now on, as each one ends.</p>
        {/if}
      </section>

      {#if hDev === 'all' && hDevices.length > 1}
        <section class="panel">
          <h2>// by machine</h2>
          <table>
            <thead><tr><th>machine</th><th>jobs</th><th>run time</th><th>finished</th><th>avg job</th></tr></thead>
            <tbody>
              {#each hDevices as [id, name] (id)}
                {@const st = summary(hJobs.filter((j) => j.device === id))}
                <tr><td>{name}</td><td>{st.n}</td><td>{st.h.toFixed(1)} h</td><td>{st.rate == null ? '---' : `${st.rate}%`}</td><td>{st.n ? dur(st.avg * 3600) : '---'}</td></tr>
              {/each}
            </tbody>
          </table>
        </section>
      {/if}

      <section class="panel">
        <h2>// jobs</h2>
        {#if hJobs.length}
          <table>
            <thead><tr><th>ended</th><th>machine</th><th>file</th><th>run time</th><th>result</th></tr></thead>
            <tbody>
              {#each hJobs.toReversed().slice(0, 200) as j (j.device + j.end)}
                <tr>
                  <td>{new Date(j.end * 1000).toLocaleString(undefined, { month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' })}</td>
                  <td>{devices.find((d) => d.id === j.device)?.name ?? j.name}</td>
                  <td class="file">{j.file || '---'}{#if projectName(j.project)}<span class="dim"> · {projectName(j.project)}</span>{/if}</td>
                  <td>{dur(j.run_s)}{#if j.partial}<span class="dim" title="MakerMon started mid-job, so only part of it was seen"> +</span>{/if}</td>
                  <td><span class="tag {j.result}" title={j.result === 'interrupted' ? 'MakerMon lost track of this job: the machine came back without it (power cut, reboot) or stayed offline for a day. Ends when it was last seen.' : undefined}>{RESULT[j.result] ?? j.result}</span></td>
                </tr>
              {/each}
            </tbody>
          </table>
          {#if hJobs.length > 200}<p class="dim">showing the latest 200; export the CSV for all of them.</p>{/if}
        {:else}
          <p class="dim">none yet</p>
        {/if}
      </section>
    </div>
  {:else}
    <div class="config" role="tabpanel">
      <section class="panel">
        <h2>// devices</h2>
        {#each devices as d (d.id)}
          <div class="row">
            <span><span class="tag">{kindOf(d)}</span> {d.name} <span class="dim">{where(d)}</span></span>
            <span>
              <button onclick={() => openEdit(d)}>[ edit ]</button>
              <button class="danger" onclick={() => remove(d)} onblur={() => (confirming = null)}>
                {confirming === d.id ? '[ confirm rm ]' : '[ rm ]'}
              </button>
            </span>
          </div>
        {:else}
          <p class="dim">none yet: scan the network below, or add one by hand.</p>
        {/each}
      </section>

      <section class="panel">
        <div class="title">
          <h2>// discover</h2>
          <span><button onclick={scan} disabled={scanning}>{scanning ? '[ scanning… ]' : '[ scan network ]'}</button>
          <button onclick={() => openAdd()}>[ add by hand ]</button></span>
        </div>
        {#if found}
          {#each found as f}
            <div class="row">
              <span><span class="tag">{kindOf(f)}</span> {f.name} <span class="dim">{f.kind === 'bambu' ? `${f.model ?? ''} ${f.host}` : f.url}</span></span>
              {#if isKnown(f)}<span class="dim">added ✓</span>{:else}<button onclick={() => openAdd(f)}>[ + add ]</button>{/if}
            </div>
          {:else}
            <p class="dim">nothing found. Bambu printers need LAN mode on; FluidNC / GRBL machines are added by hand.</p>
          {/each}
        {:else}
          <p class="dim">Bambu over SSDP (~8 s) + Klipper on the local /24. FluidNC / GRBL machines are never probed (it could interrupt a running job): add them by hand.</p>
        {/if}
      </section>

      {#if adding}
        <dialog class="panel popup" use:modal onclose={() => (adding = null)} onclick={(e) => e.target === e.currentTarget && (adding = null)}>
          <div>
            <div class="title">
              <h2>// {adding === 'known' ? form.name : adding === 'edit' ? `edit ${form.name}` : 'add device'}</h2>
              <button class="x" aria-label="close" onclick={() => (adding = null)}>✕</button>
            </div>
            {#if adding === 'known'}
              <p>Already added.</p>
            {:else}
            <form onsubmit={(e) => { e.preventDefault(); save(); }}>
        <label>machine type
          <select bind:value={() => form.kind, setKind} required>
            <option value="" disabled>choose…</option>
            <optgroup label="3D printers">
              <option value="bambu" disabled={locked('bambu')}>Bambu Lab (LAN mode)</option>
              <option value="moonraker" disabled={locked('moonraker')}>Klipper / Moonraker (Snapmaker U1, Fluidd)</option>
            </optgroup>
            <optgroup label="CNC: through its sender (recommended)">
              {#each Object.entries(SENDERS) as [v, a]}
                <option value={v} disabled={locked(v as App)}>{a.label}</option>
              {/each}
            </optgroup>
            <optgroup label="CNC: straight to the controller">
              <option value="fluidnc" disabled={locked('fluidnc')}>FluidNC (WiFi / Ethernet)</option>
              <option value="genmitsu" disabled={locked('genmitsu')}>Genmitsu ESP32 Wi-Fi (GRBL, port 10086)</option>
              <option value="grbl" disabled={locked('grbl')}>GRBL 1.1 (grblHAL, ESP3D, other network bridges)</option>
            </optgroup>
          </select>
        </label>
        {#if form.kind}
          <label>name <input bind:value={form.name} placeholder={isCnc(form.kind) || isSender(form.kind) ? 'workshop-router' : 'workshop-p1s'} /></label>
        {/if}
        {#if form.kind === 'bambu'}
          <label>ip <input bind:value={form.host} placeholder="192.168.1.50" required /></label>
          <label>serial <input bind:value={form.serial} required /></label>
          <label>lan access code <input type="password" bind:value={form.secret} required={adding !== 'edit'} placeholder={adding === 'edit' ? 'unchanged' : ''} autocomplete="off" /></label>
          <p class="dim">printer: Settings → Network → LAN Only / access code</p>
        {:else if isSender(form.kind)}
          {@const a = SENDERS[form.kind]}
          <label>{a.label} address <span class="dim">(the PC it runs on)</span>
            <input bind:value={form.url} placeholder="192.168.1.20:{a.port}" required />
          </label>
          <p class="dim">{a.how}</p>
          {#if form.kind === 'gsender'}
            <label>machine <span class="dim">(Wi-Fi / Ethernet machines: the controller's IP, as gSender connects to it)</span>
              <input bind:value={form.machine} placeholder="10.1.0.217" autocomplete="off" />
            </label>
            <p class="dim">gSender doesn't list a machine it reaches over the network, so MakerMon needs its IP to find it. USB machines are found on their own.</p>
          {/if}
          {#if form.kind === 'cncjs'}
            <label>user <span class="dim">(only if CNCjs has users set up)</span> <input bind:value={form.user} autocomplete="off" /></label>
            <label>password <input type="password" bind:value={form.secret} placeholder={adding === 'edit' ? 'unchanged' : ''} autocomplete="off" /></label>
          {/if}
          <p class="dim">MakerMon only listens to {a.label}: it shows the job, position and progress and never sends the machine anything. Add a camera on the machine's page.</p>
        {:else if isCnc(form.kind)}
          <label>host <input bind:value={form.host} placeholder={form.kind === 'fluidnc' ? 'fluidnc.local or 192.168.1.70' : '192.168.1.70'} required /></label>
          <label>port <input type="number" min="1" max="65535" bind:value={form.port} required /></label>
          {#if form.kind === 'fluidnc'}
            <p class="dim">FluidNC's telnet port (23). Jobs run from its SD card or flash show the file, progress and time left; jobs streamed from gSender are watched too.</p>
          {:else if form.kind === 'genmitsu'}
            <p class="dim">The controller's IP from its Wi-Fi setup. GRBL over TCP on 10086 (port 23 refuses it).</p>
          {:else}
          <label>transport
            <select bind:value={form.udp}>
              <option value={false}>TCP (telnet bridge: FluidNC, grblHAL, ESP3D)</option>
              <option value={true}>UDP</option>
            </select>
          </label>
          {/if}
          <label>camera snapshot url <span class="dim">(optional, any IP cam JPEG endpoint; RTSP / ONVIF cameras: add them on the machine's page)</span>
            <input bind:value={form.camera_url} placeholder="http://192.168.1.80/snapshot.jpg" />
          </label>
          <p class="warn">Most Wi-Fi GRBL controllers take one connection: while MakerMon is connected, gSender or UGS can't connect (and the other way round). If you run jobs from a sender, add the machine through the sender instead.</p>
        {:else if form.kind === 'moonraker'}
          <label>moonraker url <input bind:value={form.url} placeholder="http://192.168.1.60:7125" required /></label>
          <label>api key <span class="dim">(optional)</span> <input type="password" bind:value={form.secret} placeholder={adding === 'edit' ? 'unchanged' : ''} autocomplete="off" /></label>
        {/if}
        <div class="row"><button type="button" onclick={() => (adding = null)}>[ cancel ]</button><button type="submit" disabled={!form.kind}>{adding === 'edit' ? '[ save ]' : '[ add ]'}</button></div>
            </form>
            {/if}
          </div>
        </dialog>
      {/if}

      <section class="panel">
        <h2>// notifications</h2>
        <p class="dim">desktop alerts (macOS Notification Center / Windows notification center). When enabled, fail / cancel / pause / CNC alarm always alert, plus finish or the progress marks you pick.</p>
        <div class="row marks" role="radiogroup" aria-label="Job alerts">
          {#each [['off', 'disabled'], ['finish', 'finish only (100%)'], ['custom', 'progress marks']] as [v, label] (v)}
            <label><input type="radio" name="alerts" checked={alertMode === v} onchange={() => setMode(v as typeof alertMode)} /> {label}</label>
          {/each}
        </div>
        {#if alertMode === 'custom'}
          <h3>progress alerts</h3>
          <p class="dim">notify when a print crosses these marks. 100% = the "finished" alert. CNC: only FluidNC jobs run from its SD card report progress.</p>
          <div class="row marks">
            {#each marks as m (m)}
              <label><input type="checkbox" checked={cfg.milestones.includes(m)} onchange={() => toggleMark(m)} /> {m}%</label>
            {/each}
            <form class="row" onsubmit={(e) => { e.preventDefault(); if (extraMark) setMilestones([...cfg.milestones, extraMark]); extraMark = null; }}>
              <input type="number" min="1" max="100" bind:value={extraMark} placeholder="%" aria-label="Add a custom progress mark" />
              <button type="submit" disabled={!extraMark || extraMark < 1 || extraMark > 100}>[ add ]</button>
            </form>
          </div>
        {/if}
        <h3>walk-away alerts</h3>
        <div class="checks">
          <label class="btns">
            <input type="checkbox" checked={cfg.bed_cool > 0} disabled={!cfg.notify} onchange={() => saveSettings({ bed_cool: cfg.bed_cool ? 0 : 35 })} />
            bed cooled below
            <input type="number" min="1" max="60" value={cfg.bed_cool || 35} disabled={!cfg.notify || !cfg.bed_cool} aria-label="Bed cool-down °C" onchange={(e) => saveSettings({ bed_cool: Number(e.currentTarget.value) })} />
            °C: ready to remove the part <span class="dim">(only after jobs that heated the bed)</span>
          </label>
          <label class="btns">
            <input type="checkbox" checked={cfg.stall_min > 0} disabled={!cfg.notify} onchange={() => saveSettings({ stall_min: cfg.stall_min ? 0 : 30 })} />
            job shows no progress for
            <input type="number" min="1" max="1440" value={cfg.stall_min || 30} disabled={!cfg.notify || !cfg.stall_min} aria-label="Stall minutes" onchange={(e) => saveSettings({ stall_min: Number(e.currentTarget.value) })} />
            min <span class="dim">(clog, frozen host; progress, layer and CNC position all count as movement)</span>
          </label>
          <label class="btns">
            <input type="checkbox" checked={cfg.sender_stall_s > 0} disabled={!cfg.notify} onchange={() => saveSettings({ sender_stall_s: cfg.sender_stall_s ? 0 : 60 })} />
            gSender / CNCjs job sends no G-code lines for
            <input type="number" min="10" max="3600" value={cfg.sender_stall_s || 60} disabled={!cfg.notify || !cfg.sender_stall_s} aria-label="Sender stall seconds" onchange={(e) => saveSettings({ sender_stall_s: Number(e.currentTarget.value) })} />
            s <span class="dim">(controller stopped answering; raise it if very slow, long moves false-alarm)</span>
          </label>
        </div>
        <div><button onclick={() => invoke('test_notify').then(() => (msg = 'test notification sent')).catch(fail)}>[ send test ]</button> <span class="dim">(desktop, and every service that's on)</span></div>
      </section>

      {#each cfg.notifiers as n (n.id)}
        {@const k = kindOfN(n.kind)}
        <section class="panel">
          <div class="title">
            <h2>// {n.name}</h2>
            {#if k && k.label !== n.name}<span class="dim">{k.label}</span>{/if}
          </div>
          {#if nForm?.id === n.id}
            {@render notifierForm()}
          {:else}
            <div class="row">
              <label><input type="checkbox" checked={n.enabled} disabled={!cfg.notify} onchange={() => saveNotifier({ ...n, enabled: !n.enabled })} /> send alerts here {#if !cfg.notify}<span class="dim">(notifications disabled)</span>{/if}</label>
              <span class="btns">
                <button onclick={() => testNotifier(n)}>[ test ]</button>
                <button onclick={() => openNotifier(n.kind, n)}>[ edit ]</button>
                <button class="danger" onblur={() => (confirming = null)} onclick={() => confirmThen('n' + n.id, () => removeNotifier(n.id))}>{confirming === 'n' + n.id ? '[ confirm rm ]' : '[ rm ]'}</button>
              </span>
            </div>
            {#if nErrors[n.id]}<p class="warn">last send failed: {nErrors[n.id]}</p>{/if}
            <div class="events">
              {#each eventList as [key, label, photo, note] (key)}
                <label>
                  <input type="checkbox" checked={n.events[key]} disabled={!cfg.notify || !n.enabled} onchange={() => saveNotifier({ ...n, events: { ...n.events, [key]: !n.events[key] } })} />
                  {label}{#if photo && k?.photo} <span class="dim">+ photo</span>{/if}
                  {#if note}<span class="dim">({note})</span>{/if}
                </label>
              {/each}
            </div>
          {/if}
        </section>
      {/each}

      <section class="panel">
        <h2>// add notification service</h2>
        <p class="dim">send alerts to your phone or chat as well as the desktop. Add as many as you like, even several of one kind, each with its own alerts. Tokens and webhook URLs are kept in the system keychain.</p>
        {#if nForm?.id === ''}
          {@render notifierForm()}
        {:else}
          <div class="row">
            <select bind:value={nAdd} aria-label="Service">
              <option value="" disabled>pick a service…</option>
              {#each nKinds as k (k.id)}<option value={k.id}>{k.label}</option>{/each}
            </select>
            <button disabled={!nAdd} onclick={() => openNotifier(nAdd)}>[ + add ]</button>
          </div>
        {/if}
      </section>

      <section class="panel">
        <h2>// tray</h2>
        <p class="dim">device status, % and time left in the {isMac ? 'menu bar' : 'system tray'}, with Show and Quit.</p>
        <div class="checks">
          <label><input type="checkbox" checked={cfg.tray} onchange={() => saveSettings({ tray: !cfg.tray })} /> show tray icon</label>
          <label><input type="checkbox" checked={cfg.close_to_tray} disabled={!cfg.tray} onchange={() => saveSettings({ close_to_tray: !cfg.close_to_tray })} /> closing the window keeps MakerMon running in the tray <span class="dim">(quit from the tray)</span></label>
          {#if isMac}
            <label><input type="checkbox" checked={cfg.hide_dock} disabled={!cfg.tray} onchange={() => saveSettings({ hide_dock: !cfg.hide_dock })} /> hide the Dock icon while the window is closed <span class="dim">(it returns with the window, so Cmd+Tab keeps working)</span></label>
          {/if}
        </div>
        <h3>startup</h3>
        <div class="checks">
          <label><input type="checkbox" checked={cfg.autostart} onchange={() => saveSettings({ autostart: !cfg.autostart })} /> start MakerMon when I log in <span class="dim">({isMac ? 'a login item' : 'Windows startup apps'})</span></label>
          <label><input type="checkbox" checked={cfg.start_minimized} onchange={() => saveSettings({ start_minimized: !cfg.start_minimized })} /> start minimized <span class="dim">({cfg.tray ? 'only the tray icon shows; it keeps watching and notifying' : 'to the ' + (isMac ? 'Dock' : 'taskbar')})</span></label>
        </div>
      </section>

      <section class="panel">
        <h2>// updates</h2>
        <p class="dim">MakerMon looks for a newer published release on GitHub. It only tells you; nothing is installed automatically. Also in the {isMac ? 'menu bar' : 'tray'} menu.</p>
        <div class="checks">
          <label><input type="checkbox" checked={cfg.check_updates} onchange={() => saveSettings({ check_updates: !cfg.check_updates })} /> check automatically <span class="dim">(30 s after launch, then once a day)</span></label>
        </div>
        {#if update}
          <p>MakerMon {update.version} is available <span class="dim">(you have {update.current})</span></p>
        {/if}
        <div class="btns">
          <button onclick={checkNow}>[ check now ]</button>
          {#if update}<button onclick={() => invoke('open_release').catch(fail)}>[ download {update.version} ]</button>{/if}
        </div>
      </section>

      <section class="panel">
        <h2>// appearance</h2>
        <div class="themes" role="radiogroup" aria-label="Theme">
          {#each THEMES as [id, name]}
            <!-- each swatch renders in its own theme's variables -->
            <button data-theme={id} class="swatch" role="radio" aria-checked={theme === id} onclick={() => (theme = id)}>
              <span class="dots"><i style="background: var(--accent)"></i><i style="background: var(--ok)"></i><i style="background: var(--warn)"></i><i style="background: var(--err)"></i></span>
              {name}
            </button>
          {/each}
        </div>
        <label><input type="checkbox" bind:checked={scanlines} /> CRT scanlines over camera images and snapshots <span class="dim">(off = clean picture)</span></label>
      </section>
    </div>
  {/if}
</div>

{#snippet notifierForm()}
  {#if nForm}
    {@const k = kindOfN(nForm.kind)}
    {@const editing = nForm.id !== ''}
    <form class="plugform" onsubmit={(e) => { e.preventDefault(); submitNotifier(); }}>
      {#if k}<p class="dim">{k.label}: {k.help}</p>{/if}
      <label class="field">name <input bind:value={nForm.name} placeholder={k?.label ?? ''} /></label>
      {#each k?.fields ?? [] as f (f.key)}
        <label class="field">{f.label}{#if !f.required} <span class="dim">(optional)</span>{/if}
          {#if f.input === 'select'}
            <select bind:value={() => nForm!.values[f.key] ?? f.default, (v) => (nForm!.values[f.key] = v)}>
              {#each f.options as [v, label] (v)}<option value={v}>{label}</option>{/each}
            </select>
          {:else if f.input === 'secret'}
            <input type="password" autocomplete="off" bind:value={nForm.values[f.key]} required={f.required && !editing} placeholder={editing ? 'stored: leave empty to keep' : f.placeholder} />
          {:else}
            <input bind:value={nForm.values[f.key]} required={f.required} placeholder={f.default || f.placeholder} />
          {/if}
        </label>
      {/each}
      <div class="btns">
        <button type="submit">[ save ]</button>
        <button type="button" onclick={() => (nForm = null)}>[ cancel ]</button>
      </div>
    </form>
  {/if}
{/snippet}

{#snippet projectForm()}
  {#if pEdit}
    <form class="plugform" onsubmit={(e) => { e.preventDefault(); saveProject(); }}>
      <input bind:value={pEdit.name} required placeholder="project name, e.g. Order 1042" aria-label="Project name" />
      <textarea bind:value={pEdit.list} rows={Math.min(16, Math.max(4, pEdit.list.split('\n').length + 1))} spellcheck="false" aria-label="Files" placeholder={'file, qty, parts per job, done\nbracket-v2, 12, 4\nlid, 3'}></textarea>
      <p class="dim">one file per line: file, qty, then optionally parts per job (a full plate) and parts already done. Pasting the file and qty columns from a spreadsheet works. Names match whatever folder, extension or case the job has, and slicer suffixes like _PLA_1h20m are fine.</p>
      {#if pEdit.id}<label><input type="checkbox" bind:checked={pEdit.active} /> taking jobs <span class="dim">(untick to archive: counts are kept)</span></label>{/if}
      <div class="btns">
        <button type="submit">[ save ]</button>
        <button type="button" onclick={() => (pEdit = null)}>[ cancel ]</button>
        {#if pEdit.id}
          {@const id = pEdit.id}
          <span class="spacer"></span>
          <button type="button" class="danger" onblur={() => (confirming = null)} onclick={() => confirmThen('proj' + id, () => removeProject(id))}>{confirming === 'proj' + id ? '[ confirm rm ]' : '[ rm ]'}</button>
        {/if}
      </div>
    </form>
  {/if}
{/snippet}

{#snippet plugResult(key: string)}
  {#if plugTest?.key === key}
    <p class={plugTest.ok === false ? 'err' : 'plugok'} role="status">&gt; {plugTest.text}</p>
  {/if}
{/snippet}

{#snippet sheetSetup(p: Project)}
  <div class="sheet">
    {#if p.sheet}
      <div class="row">
        <span>linked{pv.sheets[p.id]?.name ? ` to "${pv.sheets[p.id].name}"` : ''}{#if pv.sheets[p.id]?.sent}<span class="dim"> · last sent {clock(pv.sheets[p.id].sent!)}</span>{/if}</span>
        <button class="danger" onclick={() => linkSheet(p.id, null)}>[ unlink ]</button>
      </div>
      <p class="dim">each job of this project adds a row to the "MakerMon history" tab; "MakerMon progress" keeps the counts. Rows wait and retry if the sheet can't be reached.</p>
    {:else}
      <ol class="steps">
        <li><button onclick={() => copyScript(p.id)}>[ copy setup script ]</button></li>
        <li>in your Google Sheet: <b>Extensions → Apps Script</b>, paste it over everything, save</li>
        <li><b>Deploy → New deployment → Web app</b>, Execute as: Me, Who has access: Anyone. Allow access <span class="dim">("Google hasn't verified this app" is expected for your own script: Advanced → Go to…)</span></li>
        <li>paste the web app URL here:</li>
      </ol>
      {#if scriptText}<textarea class="script" readonly rows="6" value={scriptText} aria-label="Setup script" onfocus={(e) => e.currentTarget.select()}></textarea>{/if}
      <form class="row" onsubmit={(e) => { e.preventDefault(); linkSheet(p.id, sheetUrl.trim()); }}>
        <input bind:value={sheetUrl} placeholder="https://script.google.com/macros/s/…/exec" aria-label="Apps Script web app URL" autocomplete="off" />
        <button type="submit" disabled={!sheetUrl.trim() || linking}>{linking ? '[ testing… ]' : '[ link ]'}</button>
      </form>
    {/if}
  </div>
{/snippet}

<style>
  .rain { position: fixed; inset: 0; z-index: 0; opacity: .14; pointer-events: none; }
  .shell { position: relative; z-index: 1; padding: 0 1.25rem 2rem; }

  header {
    display: flex; align-items: center; gap: 1.5rem; flex-wrap: wrap; padding: .9rem 0; margin-bottom: 1rem;
    border-bottom: 1px solid var(--line); position: sticky; top: 0; background: var(--bg); z-index: 2;
  }
  .brand { font-size: 1.15rem; font-weight: 700; letter-spacing: .2em; color: var(--accent); text-shadow: var(--glow); }
  .prompt { color: var(--dim); }
  .cursor { animation: blink 1s steps(1) infinite; color: var(--accent); margin-left: .15em; }
  @keyframes blink { 50% { opacity: 0; } }
  .tabs { display: flex; gap: .25rem; }
  .tabs button { border: none; background: none; color: var(--dim); }
  .tabs button[aria-selected='true'] { color: var(--accent); text-shadow: var(--glow); }
  .sys { margin-left: auto; font-size: .85rem; letter-spacing: .05em; }
  .sys b { color: var(--fg); }

  button, input, select {
    font: inherit; color: var(--fg); background: var(--panel); border: 1px solid var(--line);
    padding: .4rem .7rem; border-radius: 2px;
  }
  button { cursor: pointer; color: var(--accent); text-transform: lowercase; }
  button:hover:not(:disabled) { border-color: var(--accent); box-shadow: var(--glow); }
  button:disabled { opacity: .45; cursor: default; }
  input:focus, select:focus { border-color: var(--accent); outline: none; box-shadow: var(--glow); }
  .link { border: none; background: none; padding: 0 .25rem; }
  .danger { color: var(--err); }

  .dim { color: var(--dim); }
  .ok { color: var(--ok); }
  .msg { display: flex; justify-content: space-between; gap: 1rem; color: var(--warn); border: 1px dashed var(--line); padding: .4rem .7rem; margin: 0 0 1rem; }

  /* state colours, shared by badges, text and card edges */
  .printing { --c: var(--accent); } .done { --c: var(--ok); } .paused { --c: var(--warn); }
  .failed, .cancelled, .offline, .alarm { --c: var(--err); } .idle, .connecting { --c: var(--dim); }
  b.printing, b.failed { color: var(--c); }

  .grid { display: grid; grid-template-columns: repeat(auto-fill, minmax(300px, 1fr)); gap: 1rem; }
  .card { position: relative; background: var(--panel); border: 1px solid var(--line); border-left: 3px solid var(--c, var(--line)); display: flex; flex-direction: column; transition: border-color .15s; }
  .card:has(.open:hover), .card:has(.open:focus-visible) { border-color: var(--accent); border-left-color: var(--c, var(--accent)); }
  /* the name button stretches over the whole card, so any click opens the drilldown */
  .open { all: unset; cursor: pointer; }
  .open::after { content: ''; position: absolute; inset: 0; z-index: 3; }
  .open:focus-visible { outline: none; }
  .card.printing { box-shadow: var(--glow); }

  .thumb { position: relative; aspect-ratio: 16 / 9; border-bottom: 1px solid var(--line); background: var(--bg); overflow: hidden; }
  .thumb img, .thumb video { width: 100%; height: 100%; object-fit: cover; display: block; }
  .scanlines .thumb::after { /* optional CRT effect, Config → appearance */
    content: ''; position: absolute; inset: 0; pointer-events: none;
    background: repeating-linear-gradient(transparent 0 2px, rgb(0 0 0 / .18) 2px 3px);
  }
  .placeholder {
    position: absolute; inset: 18% 25%; background: var(--dim); opacity: .7;
    mask: var(--icon) center / contain no-repeat; -webkit-mask: var(--icon) center / contain no-repeat;
  }
  .badge { position: absolute; top: .5rem; padding: .1rem .45rem; font-size: .75rem; letter-spacing: .1em; text-transform: uppercase; background: rgb(0 0 0 / .65); z-index: 1; }
  .badge.state { left: .5rem; color: var(--c); border: 1px solid var(--c); }
  .badge.live { right: .5rem; color: var(--err); animation: blink 1.4s steps(1) infinite; }
  .bar { position: absolute; left: 0; bottom: 0; height: 3px; background: var(--c); box-shadow: var(--glow); z-index: 1; transition: width .6s; }

  .body { padding: .75rem .9rem .9rem; }
  .title { display: flex; justify-content: space-between; align-items: baseline; gap: .5rem; }
  h2 { margin: 0 0 .5rem; font-size: 1rem; color: var(--fg); letter-spacing: .04em; }
  h3 { margin: .8rem 0 0; font-size: .85rem; color: var(--accent); }
  .checks { display: grid; gap: .4rem; }
  .events { display: grid; grid-template-columns: repeat(auto-fill, minmax(220px, 1fr)); gap: .4rem .8rem; }
  .marks { justify-content: flex-start; flex-wrap: wrap; border: 0; }
  .marks input[type='number'] { width: 5rem; }
  dl { display: grid; grid-template-columns: 3.5rem 1fr; gap: .15rem .5rem; margin: 0; font-size: .9rem; }
  dt { color: var(--dim); }
  dd { margin: 0; overflow-wrap: anywhere; }
  .file { color: var(--accent); }
  .err { color: var(--err); font-size: .85rem; margin-top: .5rem; overflow-wrap: anywhere; white-space: pre-line; }
  .plugok { color: var(--ok); font-size: .85rem; margin: .5rem 0 0; overflow-wrap: anywhere; }
  .empty { grid-column: 1 / -1; color: var(--dim); }

  .config { display: grid; grid-template-columns: repeat(auto-fit, minmax(380px, 1fr)); gap: 1rem; align-items: start; }
  .panel { background: var(--panel); border: 1px solid var(--line); padding: 1rem; display: flex; flex-direction: column; gap: .6rem; }
  .panel h2 { color: var(--accent); text-shadow: var(--glow); }
  .panel p { margin: 0; font-size: .85rem; }
  label { display: flex; flex-direction: column; gap: .25rem; font-size: .85rem; color: var(--dim); }
  .row { display: flex; justify-content: space-between; align-items: center; gap: .5rem; border-bottom: 1px dashed var(--line); padding-bottom: .4rem; }
  .row input { flex: 1; }
  .tag { color: var(--bg); background: var(--dim); padding: 0 .35rem; font-size: .75rem; margin-right: .35rem; }

  .themes { display: grid; grid-template-columns: repeat(auto-fill, minmax(150px, 1fr)); gap: .5rem; }
  .swatch { background: var(--bg); color: var(--fg); text-align: left; display: flex; flex-direction: column; gap: .4rem; text-transform: none; }
  .swatch[aria-checked='true'] { border-color: var(--accent); box-shadow: 0 0 0 1px var(--accent); }
  .dots { display: flex; gap: .3rem; }
  .dots i { width: .8rem; height: .8rem; border-radius: 50%; display: block; }

  .warn { color: var(--warn); font-size: .8rem; }
  .drill-head { display: flex; align-items: baseline; gap: 1rem; flex-wrap: wrap; margin-bottom: 1rem; }
  .drill-head h2 { margin: 0; font-size: 1.2rem; color: var(--accent); text-shadow: var(--glow); }
  .drill-grid { display: grid; grid-template-columns: minmax(320px, 1.3fr) minmax(340px, 1fr); gap: 1rem; align-items: start; }
  @media (max-width: 860px) { .drill-grid { grid-template-columns: 1fr; } }
  .viewer .thumb { border: 1px solid var(--line); }
  .controls { border: none; padding: 0; margin: 0; min-width: 0; display: flex; flex-direction: column; gap: 1rem; }
  .btns { display: flex; flex-wrap: wrap; align-items: center; gap: .4rem; }
  .btns input { width: 6rem; }
  .trow { display: grid; grid-template-columns: 9rem 1fr auto; gap: .5rem; align-items: center; }
  .console .trow { grid-template-columns: auto 1fr auto; }
  .motion { display: flex; gap: 1rem; flex-wrap: wrap; align-items: flex-start; }
  .pad { display: grid; grid-template-columns: repeat(3, 3rem); grid-auto-rows: 3rem; gap: .3rem; }
  .zcol { display: grid; grid-auto-rows: 3rem; gap: .3rem; grid-template-columns: 3rem; padding-top: 1.65rem; }
  .pad button, .zcol button { padding: 0; text-transform: none; font-weight: 700; }
  .opts { display: flex; flex-direction: column; gap: .5rem; min-width: 9rem; }
  .estop { color: var(--bg); background: var(--err); border-color: var(--err); font-weight: 700; margin-left: auto; }
  .log { margin: 0; max-height: 11rem; overflow: auto; font: inherit; font-size: .85rem; white-space: pre-wrap; background: var(--bg); border: 1px solid var(--line); padding: .5rem; }

  @media (prefers-reduced-motion: reduce) { .cursor, .badge.live { animation: none; } .bar { transition: none; } }
  .popup { padding: 0; width: min(32rem, 92vw); max-height: 90vh; color: inherit; }
  .popup > div, .popup form { padding: 1rem; display: flex; flex-direction: column; gap: .6rem; }
  .popup form { padding: 0; }
  .popup::backdrop { background: rgb(0 0 0 / .6); }
  .x { border: none; font-size: 1.1rem; padding: 0 .3rem; }
  .plugform { display: flex; flex-direction: column; gap: .4rem; }
  .plugform textarea { font: inherit; background: inherit; color: inherit; border: 1px solid var(--line); padding: .3rem; }
  .macro { display: inline-flex; align-items: center; }
  .gridbar { display: flex; align-items: center; gap: 1rem; margin-bottom: 1rem; flex-wrap: wrap; }
  .history { display: flex; flex-direction: column; gap: 1rem; }
  .spacer { flex: 1; }
  .tiles { display: grid; grid-template-columns: repeat(auto-fit, minmax(150px, 1fr)); gap: 1rem; }
  .tiles .panel { gap: .2rem; }
  .tiles b { font-size: 1.6rem; color: var(--accent); text-shadow: var(--glow); }
  .chart { position: relative; }
  .chart svg { width: 100%; height: auto; display: block; overflow: visible; }
  .gridline { stroke: var(--line); stroke-width: 1; stroke-dasharray: 2 3; }
  .axis { fill: var(--dim); font-size: 11px; font-family: inherit; }
  .bar { fill: var(--accent); opacity: .85; }
  .bar.hot { opacity: 1; }
  .tip { position: absolute; top: 0; transform: translateX(-50%); background: var(--panel); border: 1px solid var(--line); padding: .3rem .5rem; font-size: .8rem; pointer-events: none; white-space: nowrap; }
  table { width: 100%; border-collapse: collapse; font-size: .85rem; }
  th { text-align: left; color: var(--dim); font-weight: normal; border-bottom: 1px solid var(--line); padding: .3rem .4rem; }
  td { border-bottom: 1px dashed var(--line); padding: .3rem .4rem; }
  td.file { max-width: 22rem; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .field { display: grid; gap: .2rem; }
  .meter { height: 4px; background: var(--line); }
  .meter span { display: block; height: 100%; background: var(--accent); transition: width .6s; }
  th.mini, td.mini { width: 25%; }
  tr.finished td { color: var(--dim); }
  .archived { opacity: .6; }
  .sheet { display: flex; flex-direction: column; gap: .5rem; border: 1px dashed var(--line); padding: .6rem; }
  .steps { margin: 0; padding-left: 1.4rem; display: grid; gap: .3rem; }
  .script { font: inherit; font-size: .75rem; background: inherit; color: inherit; border: 1px solid var(--line); padding: .3rem; }
  .tag.done { color: var(--ok); } .tag.failed, .tag.alarm { color: var(--err); } .tag.cancelled, .tag.idle, .tag.interrupted { color: var(--warn); }
</style>
