// FileStar – two-pane FTP / SFTP / SMB / S3 / OneDrive / Google Drive client.
// Every tab is one connection: local files on the left, remote on the right.

import { t, setLang, getLang } from './i18n.js';
import {
  invoke, h, icon, toast, modal, confirmDlg, formDlg, contextMenu, fitTabs, dragTab, editMenu, fmtDate,
  initUiState, uiGet, uiSet, splitter, debounce, markdown,
} from './util.js';
import { aiUsageInit, aiUsageItem } from './aiusage.js';
import { dirEditor, dirIo, newImageDlg, newAdfDlg, newHdfDlg, hostNameBytes, nameCanvas, lineCanvas, headerCells, entryCells, textCells, paddedName, cssRgb } from './petscii.js';

const listen = (ev, cb) => window.__TAURI__.event.listen(ev, cb);

const S = {
  settings: null,
  sites: [],
  local: { home: '/', roots: ['/'], sep: '/' },
  tabs: [],
  active: -1,
  queue: [],
  queueOpen: true,
  watches: [],
  busy: 0,
  info: { version: '' },
  donationVisible: false,
  update: null,
  /** FileStar's own clipboard: {cut, side, tabId, session, dir, items, names} */
  clip: null,
};

export const PROTOS = {
  ftp: { label: 'FTP', icon: 'server', port: 21 },
  ftps: { label: 'FTPS (explicit TLS)', icon: 'lock', port: 21 },
  'ftps-implicit': { label: 'FTPS (implicit TLS)', icon: 'lock', port: 990 },
  sftp: { label: 'SFTP (SSH)', icon: 'key', port: 22 },
  s3: { label: 'Amazon S3', icon: 'bucket', port: 0 },
  onedrive: { label: 'Microsoft OneDrive', icon: 'cloud', port: 0 },
  gdrive: { label: 'Google Drive', icon: 'cloud', port: 0 },
  smb: { get label() { return t('SMB / Samba (Windows-megosztás)'); }, icon: 'folder', port: 445 },
  next: { label: 'ZX Spectrum Next (Wi-Fi)', icon: 'chip', port: 0 },
  nextsd: { label: 'ZX Spectrum Next SD (hdfmonkey)', icon: 'drive', port: 0 },
  cbm: { label: 'Commodore D64 / D71 / D81', icon: 'disk', port: 0 },
  adf: { label: 'Amiga ADF / HDF', icon: 'disk', port: 0 },
  ultimate: { label: 'Commodore Ultimate (U64, II+, C64U)', icon: 'chip', port: 21 },
  agon: { get label() { return t('Agon Light 2 / Console8 (USB soros port)'); }, icon: 'chip', port: 0 },
  local: { get label() { return t('Helyi mappa (a jobb oldalon is helyi fájlok)'); }, icon: 'drive', port: 0 },
};
/** The right pane shows local files too (a "local" tab: two local panes). */
const isLocalTab = (tab) => tab?.site.protocol === 'local';
/** The right pane of a local tab uses "/" paths; on Windows "/C:/a" is C:\a. */
const nativeOf = (p) => (isWin() ? (p.replace(/^\/+/, '').replace(/\//g, '\\').replace(/^([A-Za-z]:)$/, '$1\\')) : p);
const paneOfNative = (p) => (isWin() ? '/' + p.replace(/\\/g, '/').replace(/\/+$/, '') : p);
/** Opens a new tab with local files on both sides. */
function openLocalTab() {
  const tab = openTab({ ...blankSite('local'), name: t('Helyi fájlok') }, { connect: false });
  connectTab(tab, null, '');
}
/** A Commodore disk image: it has a PETSCII directory and no folders. */
const isCbmImage = (name) => /\.(d64|d71|d81)$/i.test(name || '');
/** An Amiga floppy (.adf) or hard disk (.hdf, .vhd) image. */
const isAmigaImage = (name) => /\.(adf|hdf|vhd)$/i.test(name || '');
/** A disk image file, opened like a folder or as its own tab. */
const isDiskImage = (name) => isCbmImage(name) || isAmigaImage(name);
/** The local pane shows the contents of a Commodore disk image (opened like a folder). */
const inImage = (tab, side) => !!tab && fsSide(tab, side) && isCbmImage(tab[side].path);
/** The local pane is in an Amiga disk image, or in a folder of it. */
const inAmiga = (tab, side) => !!tab && fsSide(tab, side) && /\.(adf|hdf|vhd)([\\/]|$)/i.test(tab[side].path || '');
/** The folder an Amiga disk image is in. */
const amigaOuter = (p) => { const o = p.replace(/[\\/][^\\/]*\.(adf|hdf|vhd)([\\/].*)?$/i, '') || '/'; return /^[A-Za-z]:$/.test(o) ? o + '\\' : o; };
/** A compressed archive, or a CD / disk image (.iso, .img), opened like a folder in the local panes (read-only). */
const isArchive = (name) => /\.(zip|jar|7z|tar|tgz|tar\.gz|lha|lzh|iso|img)$/i.test(name || '');
const inArchive = (tab, side) => !!tab && fsSide(tab, side) && /\.(zip|jar|7z|tar|tgz|tar\.gz|lha|lzh|iso|img)([\\/]|$)/i.test(tab[side].path || '');
/** The pane shows local files: the left one, or the right one of a local tab. */
const fsSide = (tab, side) => side === 'local' || isLocalTab(tab);
/** The real path of a pane path (the right pane of a local tab uses "/" paths). */
const fsPath = (side, p) => (side === 'local' ? p : nativeOf(p));
/** The pane shows the files of a Commodore disk image (left: opened like a folder; right: a disk image tab). */
const diskPane = (tab, side) => inImage(tab, side) || (side === 'remote' && tab?.site.protocol === 'cbm' && !!tab.session);
/** File names of disk images drawn with the C64 characters (the PETSCII button of the pane). */
const petsciiNames = () => uiGet('fs.petscii') !== '0';
/** The name of a row: PETSCII when it is switched on for a disk image, else the text. */
const rowName = (tab, side, e) => (diskPane(tab, side) && petsciiNames() && !e.dir ? nameCanvas(hostNameBytes(e.name)) : e.name);

/** A tab of a disk image: the images of its left pane can be put in the right one. */
const isDiskTab = (tab) => tab?.site.protocol === 'cbm' || tab?.site.protocol === 'adf';

/** The side whose disk image the directory editor works on: the focused one first. */
function dirSide(tab) {
  if (!tab) return null;
  const has = (side) => inImage(tab, side) || (side === 'remote' && tab.site.protocol === 'cbm' && !!tab.session);
  return has(tab.focus) ? tab.focus : has('local') ? 'local' : has('remote') ? 'remote' : null;
}
/** An Agon over its USB serial cable: send-only, files go in one YMODEM batch. */
const isAgon = (tab) => tab?.site.protocol === 'agon';
/** An Agon without console mode: send-only (no folder view). */
const agonSendOnly = (tab) => isAgon(tab) && !tab.site.agon_console;
/** Files can come from the Agon in console mode (/bin/sendhex.bin, or `ymodem -s` on it). */
const agonCanDownload = (tab) => !!tab?.site.agon_console;
/** A program the Agon can start from the folder view (console mode). */
const agonCanRun = (tab, name) => isAgon(tab) && !!tab.site.agon_console && /\.bin$/i.test(name || '');
/** A real ZX Spectrum Next: it calls this computer (.sync5), so connecting means waiting for it. */
const isNext = (tab) => tab?.site.protocol === 'next';
/** Protocols with a server address (URL, password, quick connect). */
const isServer = (p) => ['ftp', 'ftps', 'ftps-implicit', 'sftp', 'smb', 'ultimate'].includes(p);
/** File name of a path, for the SD image's label. */
const baseName = (p) => (p || '').split(/[\\/]/).filter(Boolean).pop() || '';
const TAB_COLORS = ['', '#4c8dff', '#3fbf74', '#e3a33a', '#ef5d5d', '#b65cf0', '#22d3ee', '#e05577'];

const cur = () => S.tabs[S.active] || null;
const aiOn = () => !!S.settings?.ai_enabled;
const isDeepSeek = () => S.settings?.ai_provider === 'deepseek';
const isClaudeCli = () => S.settings?.ai_provider === 'claude-cli';
const isOllama = () => S.settings?.ai_provider === 'ollama';
const aiKey = () => (isOllama() ? S.settings?.ollama_model || '' : isClaudeCli() ? 'cli' : (isDeepSeek() ? S.settings?.deepseek_api_key : S.settings?.anthropic_api_key) || '');
const aiProviderName = () => (isOllama() ? 'Ollama' : isDeepSeek() ? 'DeepSeek' : isClaudeCli() ? 'Claude Code CLI' : 'Anthropic Claude');
const aiModel = () => (isOllama() ? S.settings?.ollama_model : isDeepSeek() ? S.settings?.deepseek_model : S.settings?.ai_model) || '';
// Stop of the running AI requests (backend ai_cancel). The next request waits
// until the stop has reached the backend, so it is not stopped itself.
let aiStopping = Promise.resolve();
const aiStop = () => (aiStopping = invoke('ai_cancel').catch(() => {}));
// Closes the AI panel and stops its request (a local model would keep working).
const closeAiPanel = () => { const p = document.querySelector('.ai-panel'); p?.stopAi?.(); p?.remove(); };
const uid = () => Math.random().toString(36).slice(2, 10) + Date.now().toString(36);

// ───────────────────────── formatting ─────────────────────────

function fmtSize(n) {
  if (n == null) return '';
  if (n < 1024) return n + ' B';
  const u = ['KB', 'MB', 'GB', 'TB'];
  let i = -1;
  do { n /= 1024; i++; } while (n >= 1024 && i < u.length - 1);
  return (n >= 100 ? n.toFixed(0) : n.toFixed(1)) + ' ' + u[i];
}
const fmtSpeed = (bps) => (bps > 0 ? fmtSize(bps) + '/s' : '');
function fmtEta(sec) {
  if (!isFinite(sec) || sec <= 0) return '';
  if (sec < 60) return Math.ceil(sec) + ' s';
  if (sec < 3600) return Math.floor(sec / 60) + ' min ' + Math.floor(sec % 60) + ' s';
  return Math.floor(sec / 3600) + ' h ' + Math.floor((sec % 3600) / 60) + ' min';
}

/** Readable text for the backend's error codes. */
function friendly(e) {
  const s = String(e);
  if (s === 'AUTH_FAILED') return t('Sikertelen bejelentkezés: hibás felhasználónév, jelszó vagy kulcs.');
  if (s === 'NOT_CONNECTED') return t('Nincs kapcsolat. Kapcsolódj újra.');
  if (s === 'CANCELLED') return t('Megszakítva');
  if (s === 'ONEDRIVE_NO_CLIENT_ID') return t('Add meg a OneDrive-kapcsolat Azure alkalmazás (client) azonosítóját az Oldalkezelőben.');
  if (s === 'GDRIVE_NO_CLIENT') return t('Add meg a Google Drive-kapcsolat OAuth kliens azonosítóját és titkát az Oldalkezelőben.');
  if (s.startsWith('GDRIVE_SIGN_IN')) return t('Jelentkezz be a Google Drive-ba az Oldalkezelőben.') + (s.includes(':') ? '\n' + s.split(':').slice(1).join(':') : '');
  if (s.startsWith('ONEDRIVE_SIGN_IN')) return t('Jelentkezz be a OneDrive-ba az Oldalkezelőben.') + (s.includes(':') ? '\n' + s.split(':').slice(1).join(':') : '');
  return s;
}

// ───────────────────────── paths ─────────────────────────

const isWin = () => S.local.sep === '\\';
function localJoin(dir, name) {
  if (!dir) return name; // drive list
  return /[\\/]$/.test(dir) ? dir + name : dir + S.local.sep + name;
}
function localParent(p) {
  if (!p) return null;
  if (isWin()) {
    if (/^[A-Za-z]:\\?$/.test(p)) return ''; // drive root → drive list
    const s = p.replace(/\\+$/, '');
    const i = s.lastIndexOf('\\');
    if (i < 0) return '';
    return i === 2 ? s.slice(0, 3) : s.slice(0, i);
  }
  if (p === '/') return null;
  const s = p.replace(/\/+$/, '');
  const i = s.lastIndexOf('/');
  return i <= 0 ? '/' : s.slice(0, i);
}
const remoteJoin = (dir, name) => (dir.endsWith('/') ? dir + name : dir + '/' + name);
function remoteParent(p) {
  if (!p || p === '/') return null;
  const s = p.replace(/\/+$/, '');
  const i = s.lastIndexOf('/');
  return i <= 0 ? '/' : s.slice(0, i);
}
const sideJoin = (side, dir, name) => (side === 'local' ? localJoin(dir, name) : remoteJoin(dir, name));
const sideParent = (side, p) => (side === 'local' ? localParent(p) : remoteParent(p));
/** "a/b/c.txt" under a folder of the given side */
const sideJoinRel = (side, dir, rel) => rel.split('/').reduce((d, part) => sideJoin(side, d, part), dir);

// ───────────────────────── busy indicator ─────────────────────────

let busyTimer;
function setBusy(on) {
  S.busy = Math.max(0, S.busy + (on ? 1 : -1));
  const bar = document.getElementById('busybar');
  clearTimeout(busyTimer);
  if (S.busy > 0) busyTimer = setTimeout(() => bar.classList.add('on'), 150);
  else bar.classList.remove('on');
}
async function busy(fn) {
  setBusy(true);
  try { return await fn(); } finally { setBusy(false); }
}

// ───────────────────────── settings ─────────────────────────

const saveSettings = debounce(() => invoke('save_settings', { settings: S.settings }).catch((e) => toast(e, 'err')), 300);
const saveSites = () => invoke('save_sites', { sites: S.sites }).catch((e) => toast(e, 'err'));

function applyLang() {
  setLang(S.settings.ui_language === 'auto' ? '' : S.settings.ui_language);
  invoke('set_ui_language', { lang: getLang() }).catch(() => {});
}
function applyTheme() {
  let th = S.settings.theme || 'dark';
  if (th === 'system') th = matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light';
  document.documentElement.dataset.theme = th;
  document.documentElement.style.setProperty('--font-size', (S.settings.font_size || 13) + 'px');
}
const ZOOMS = [0.8, 0.9, 1, 1.1, 1.25, 1.5, 1.75, 2];
function applyZoom() { invoke('set_zoom', { scale: S.settings.zoom || 1 }).catch(() => {}); }
function stepZoom(d) {
  const z = S.settings.zoom || 1;
  let i = ZOOMS.findIndex((x) => x >= z - 0.001);
  if (i < 0) i = 2;
  S.settings.zoom = d === 0 ? 1 : ZOOMS[Math.max(0, Math.min(ZOOMS.length - 1, i + d))];
  applyZoom(); saveSettings(); renderStatus();
}

function rememberTabs() {
  // saved sites by id; an unsaved local tab (two local panes) with its two folders
  // (a saved disk image site with another disk put in it: the site and that disk)
  const saved = (id) => S.sites.some((s) => s.id === id);
  S.settings.open_sites = S.tabs.map((tb) => (saved(tb.site.id) ? tb.site.id : saved(tb.baseSite) ? 'disk:' + JSON.stringify({ site: tb.baseSite, path: tb.site.disk_image })
    : isLocalTab(tb) ? 'local:' + JSON.stringify({ name: tb.site.name, l: tb.local.path, r: tb.remote.path }) : null)).filter(Boolean);
  saveSettings();
}

// ───────────────────────── tabs & connections ─────────────────────────

function newPane(side, path) {
  return { side, path, view: uiGet('fs.view.' + side) || 'details', entries: [], sel: new Set(), anchor: null, cursor: null, sort: loadSort(side), filter: '', back: [], loading: false, error: null };
}

/** The site fields a connection is made with. */
const CONN_KEYS = ['protocol', 'host', 'port', 'user', 'password', 'key_path', 'passphrase', 'active', 's3_region', 's3_endpoint', 's3_bucket', 's3_path_style', 'sd_image', 'disk_image'];
/** The connection attempt still running in the tab no longer counts: whatever comes of it is ignored. */
const dropAttempt = (tab) => { tab.attempt = (tab.attempt || 0) + 1; };

// A tab gets its site's new settings. A connected Agon takes the receiver and
// the download program at once; console mode or the port need a new connection.
function siteChanged(tab, site) {
  const old = tab.site;
  tab.site = { ...site };
  // still trying the old address: give that up, so the new one can be tried at once
  if (tab.status === 'connecting' && !isNext(tab) && !isAgon(tab) && CONN_KEYS.some((k) => (old[k] || '') !== (site[k] || ''))) {
    dropAttempt(tab);
    tab.status = 'offline';
    tab.error = null;
  }
  if (!isAgon(tab) || !tab.session) return;
  invoke('agon_update', { session: tab.session, site: tab.site })
    .then((reconnect) => { if (reconnect) toast(t('Az Agon új beállításai (konzol mód, port) újrakapcsolódás után lépnek életbe.'), 'info', 8000); })
    .catch((e) => toast(friendly(e), 'err'));
  renderAll();
}

function openTab(site, { connect = true, baseSite = null } = {}) {
  // an Agon's serial port can be open only once: a second tab of it would not connect
  const same = site.protocol === 'agon' ? S.tabs.find((tb) => tb.site.protocol === 'agon' && (tb.site.id === site.id || (site.agon_port && tb.site.agon_port === site.agon_port)))
    : site.protocol === 'next' ? S.tabs.find((tb) => isNext(tb) && tb.site.id === site.id) // nor would the one port a Next calls
    : null;
  if (same) {
    if (same.site.id === site.id) siteChanged(same, site);
    S.active = S.tabs.indexOf(same);
    rememberTabs();
    renderAll();
    if (connect && !same.session) connectTab(same);
    return same;
  }
  const tab = {
    id: uid(), site: { ...site }, baseSite, session: null, status: 'offline', error: null, compare: false, focus: 'remote',
    local: newPane('local', site.local_dir || S.settings.last_local_dir || S.local.home),
    remote: newPane('remote', site.remote_dir || '/'),
  };
  S.tabs.push(tab);
  S.active = S.tabs.length - 1;
  rememberTabs();
  renderAll();
  listPane(tab, 'local');
  if (connect) connectTab(tab);
  return tab;
}

/** Closing a tab asks first: the × is easy to hit by accident. */
async function closeTab(i) {
  const tab = S.tabs[i];
  if (!tab) return;
  const running = S.queue.filter((j) => j.tabId === tab.id && (j.status === 'running' || j.status === 'queued'));
  const ok = running.length
    ? await confirmDlg(t('Fül bezárása'), t('Bezárod a(z) „{0}” fület?\n{1} átvitel még fut vagy várakozik ezen a kapcsolaton, ezek megszakadnak.', tab.site.name || tab.site.host, running.length), t('Bezárás'), true)
    : !S.sites.some((s) => s.id === tab.site.id) ? await confirmDlg(t('Fül bezárása'), t('Bezárod a(z) „{0}” fület?', tab.site.name || tab.site.host), t('Bezárás'))
    : await confirmDlg(t('Fül bezárása'), t('Bezárod a(z) „{0}” fület?\nA kapcsolat bontódik, az oldal az Oldalkezelőben megmarad.', tab.site.name || tab.site.host), t('Bezárás'));
  if (!ok) return;
  i = S.tabs.indexOf(tab);
  if (i < 0) return;
  for (const j of running) cancelJob(j);
  S.watches = S.watches.filter((w) => w.tabId !== tab.id);
  dropAttempt(tab);
  if (tab.session) invoke('disconnect', { session: tab.session }).catch(() => {});
  else if (isNext(tab)) nextStopWaiting(tab);
  S.tabs.splice(i, 1);
  if (S.active >= S.tabs.length) S.active = S.tabs.length - 1;
  rememberTabs();
  renderAll();
}

function activate(i) {
  S.active = i;
  renderAll();
}

/** Asks for the password when the site has none saved. Returns null on cancel. */
async function askPassword(tab) {
  const p = tab.site.protocol;
  // the Ultimate's network password is optional: an empty field means none is set
  if (p === 'smb' && (!tab.site.user.trim() || tab.site.user.trim().toLowerCase() === 'guest')) return ''; // guest access
  if (p === 'onedrive' || p === 'gdrive' || p === 'nextsd' || p === 'cbm' || p === 'adf' || p === 'local' || p === 'ultimate' || p === 'agon' || p === 'next' || tab.site.password) return '';
  if (p === 'sftp' && !tab.askPass) return ''; // keys are tried first
  const pw = h('input.inp', { type: 'password', spellcheck: 'false' });
  const save = h('input', { type: 'checkbox' });
  const saved = S.sites.some((s) => s.id === tab.site.id);
  const res = await modal({
    title: t('Jelszó – {0}', tab.site.name || tab.site.host),
    body: h('div',
      h('label.field', h('span', p === 's3' ? t('Titkos kulcs (secret access key)') : t('Jelszó ({0}@{1})', tab.site.user || 'anonymous', tab.site.host)), pw),
      saved ? h('label.chk', { style: { marginTop: '10px' } }, save, t('Mentés az oldalhoz')) : null),
    buttons: [{ label: t('Mégse'), value: null }, { label: t('Kapcsolódás'), value: () => ({ pw: pw.value, save: save.checked }), primary: true }],
  });
  if (!res) return null;
  if (res.save) {
    tab.site.password = res.pw;
    const s = S.sites.find((x) => x.id === tab.site.id);
    if (s) { s.password = res.pw; saveSites(); }
  }
  return res.pw;
}

/** What is missing for a connection, or null. */
function siteProblem(s) {
  if (s.protocol === 'smb' && !s.host.trim()) return t('Nincs megadva a szerver címe. Írd be a Szerver mezőbe a gép nevét vagy IP-címét (pl. 192.168.0.10 vagy nas.local; a saját Mac megosztásaihoz 127.0.0.1).');
  if (isServer(s.protocol) && !s.host.trim()) return t('Nincs megadva a szerver címe.');
  if (s.protocol === 's3' && !s.s3_bucket.trim()) return t('Nincs megadva a bucket neve.');
  if (s.protocol === 'onedrive' && !(s.onedrive_client_id || S.settings.onedrive_client_id || '').trim()) return t('Add meg a OneDrive-kapcsolat Azure alkalmazás (client) azonosítóját az Oldalkezelőben.');
  if (s.protocol === 'onedrive' && !s.onedrive_refresh_token) return t('Jelentkezz be a OneDrive-ba az Oldalkezelőben.');
  if (s.protocol === 'gdrive' && !((s.gdrive_client_id || '').trim() && (s.gdrive_client_secret || '').trim())) return t('Add meg a Google Drive-kapcsolat OAuth kliens azonosítóját és titkát az Oldalkezelőben.');
  if (s.protocol === 'gdrive' && !s.gdrive_refresh_token) return t('Jelentkezz be a Google Drive-ba az Oldalkezelőben.');
  if (s.protocol === 'nextsd' && !(s.sd_image || '').trim()) return t('Nincs megadva az SD kártya képfájlja.');
  if ((s.protocol === 'cbm' || s.protocol === 'adf') && !(s.disk_image || '').trim()) return t('Nincs megadva a lemezkép fájl.');
  return null;
}

async function connectTab(tab, accept = null, password = null) {
  if (tab.status === 'connecting') return;
  const problem = siteProblem(tab.site);
  if (problem) {
    tab.error = problem;
    renderAll();
    toast(problem, 'err');
    if (S.sites.some((x) => x.id === tab.site.id)) siteManager(tab.site.id);
    return;
  }
  if (password == null) {
    password = await askPassword(tab);
    if (password == null) { tab.status = 'offline'; renderAll(); return; }
  }
  tab.status = 'connecting';
  tab.error = null;
  dropAttempt(tab);
  const my = tab.attempt;
  if (isNext(tab)) tab.pcAddresses = await invoke('next_addresses').catch(() => []);
  renderAll();
  try {
    const go = () => invoke('connect', { site: tab.site, password, acceptFingerprint: accept });
    const r = await (isNext(tab) ? go() : busy(go)); // the wait for a Next can be long: no busy bar
    if (tab.attempt !== my) { invoke('disconnect', { session: r.session }).catch(() => {}); return; } // given up meanwhile
    tab.session = r.session;
    tab.status = 'connected';
    tab.askPass = false;
    tab.remote.path = tab.resume || r.home || '/';
    tab.home = r.home || '/';
    tab.resume = null;
    tab.remote.back = [];
    renderAll();
    if (isUltimate(tab)) ultStatus(tab);
    await listPane(tab, 'remote');
  } catch (e) {
    if (tab.attempt !== my) return; // given up meanwhile: a newer attempt may be running, or connected
    const s = String(e);
    tab.status = 'offline';
    if (isNext(tab) && s === 'CANCELLED') { renderAll(); return; } // stopped waiting
    if (s.startsWith('HOSTKEY_UNKNOWN:')) {
      const fp = s.slice('HOSTKEY_UNKNOWN:'.length);
      const ok = await confirmDlg(t('Ismeretlen szerver'),
        t('Először kapcsolódsz ehhez a szerverhez: {0}\n\nA szerver kulcsának ujjlenyomata:\n{1}\n\nHa ez megegyezik a szerver valódi kulcsával, fogadd el. A FileStar megjegyzi, és legközelebb nem kérdez.', `${tab.site.host}:${tab.site.port || 22}`, fp),
        t('Elfogadás és kapcsolódás'));
      if (ok) return connectTab(tab, fp, password);
    } else if (s.startsWith('HOSTKEY_CHANGED:')) {
      await modal({ title: t('FIGYELEM: megváltozott a szerver kulcsa!'), body: h('div.desc',
        t('A(z) {0} szerver kulcsa nem egyezik az elmentettel.\nÚj ujjlenyomat: {1}\n\nEz lehet szándékos (újratelepített szerver), de jelenthet lehallgatási kísérletet is. A FileStar nem kapcsolódik. Ha biztos vagy benne, hogy a változás rendben van, töröld a szervert a known_hosts.json-ból a beállítások mappájában.', tab.site.host, s.slice(16))),
        buttons: [{ label: 'OK', value: true, primary: true }] });
    } else if (tab.site.protocol === 'smb' && (s === 'AUTH_FAILED' || /0xc000006e|0xc0000072|0xc0000022/i.test(s)) && !s.includes('share')) {
      // a refused guest or a wrong password: ask for the login and try again
      const login = await smbLogin(tab, friendly(e));
      if (login) { tab.status = 'offline'; return connectTab(tab, null, login.password); }
      tab.error = friendly(e);
    } else if (s === 'AUTH_FAILED' && tab.site.protocol === 'sftp' && !tab.site.password && !tab.askPass) {
      tab.askPass = true; // the keys did not work: try a password
      tab.status = 'offline';
      return connectTab(tab);
    } else {
      tab.error = friendly(e);
      toast(t('Kapcsolódás sikertelen – {0}:\n{1}', tab.site.name || tab.site.host, tab.error), 'err');
    }
    renderAll();
  }
}

/** Asks for the SMB user name and password after a refused login; saves them on request. */
async function smbLogin(tab, why) {
  const saved = S.sites.find((x) => x.id === tab.site.id);
  const r = await formDlg(t('Bejelentkezés – {0}', tab.site.name || tab.site.host), [
    { name: 'user', label: t('Felhasználónév'), value: tab.site.user, placeholder: t('Macen a fiók rövid neve; tartománnyal: TARTOMÁNY\\név') },
    { name: 'password', label: t('Jelszó'), type: 'password' },
    ...(saved ? [{ name: 'save', label: t('Mentés az oldalhoz'), type: 'checkbox', value: true }] : []),
  ], t('Kapcsolódás'), t('A szerver nem engedte be ({0}). Add meg a felhasználónevet és a jelszót.', why));
  if (!r || !r.user.trim()) return null;
  tab.site.user = r.user.trim();
  tab.site.password = r.save ? r.password : '';
  if (r.save && saved) { saved.user = tab.site.user; saved.password = r.password; saveSites(); }
  return r;
}

/** Gives up waiting for the Next to call. */
const nextStopWaiting = (tab) => invoke('next_cancel_wait', { site: tab.site.id }).catch(() => {});

/** The remote pane while a Next is awaited: what to type on it. */
function nextWaiting(tab) {
  const [first, ...rest] = tab.pcAddresses || [];
  return h('div.empty.next-wait', icon('refresh', 'spin'),
    h('div', t('Várakozás a Nextre… Írd be a Nexten (NextBASIC vagy Command Line):')),
    h('code.next-cmd', first ? `.sync5 ${first}` : t('.sync5 <a gép IP-címe>')),
    h('div.p', t('Legközelebb elég ennyi: .sync5 (a címet a Next megjegyzi).')),
    rest.length ? h('div.p', t('Ha így nem kapcsolódik, a gép többi címe: {0}', rest.join(', '))) : null,
    h('div.p', t('A Next legyen ugyanazon a hálózaton, és a tűzfal engedje be a FileStart (TCP 2048-as port). Ha a Next nem ismeri a .sync5 parancsot, tedd fel az SD kártyájára az oldal beállításaiból.')),
    h('div.row', h('button.btn', { on: { click: () => nextStopWaiting(tab) } }, icon('close'), t('Mégse')),
      S.sites.some((s) => s.id === tab.site.id) ? h('button.btn', { on: { click: () => siteManager(tab.site.id) } }, icon('edit'), t('Oldal beállításai')) : null));
}

async function disconnectTab(tab) {
  if (tab.status === 'connecting') {
    dropAttempt(tab);
    if (isNext(tab)) await nextStopWaiting(tab); // frees the port for the next wait
  }
  if (tab.session) await invoke('disconnect', { session: tab.session }).catch(() => {});
  tab.session = null;
  tab.status = 'offline';
  tab.remote.entries = [];
  renderAll();
}

// ───────────────────────── listing ─────────────────────────

/** `quiet`: a refresh nobody asked for (files are arriving): only the rows are drawn again, and only when they changed. */
async function listPane(tab, side, { keepSel = true, quiet = false } = {}) {
  const pane = tab[side];
  if (side === 'remote' && !tab.session) { renderPane(tab, side); return; }
  const path = pane.path, before = quiet && !pane.error ? JSON.stringify(pane.entries) : null;
  const moved = () => pane.path !== path; // the user went to another folder meanwhile: that listing counts
  if (!quiet) {
    pane.loading = true;
    pane.error = null;
    if (tab === cur()) renderPaneHead(tab, side);
  }
  setBusy(true);
  try {
    let entries;
    if (side === 'local') {
      entries = pane.path === '' ? S.local.roots.map((r) => ({ name: r, dir: true, size: 0, mtime: null, drive: true }))
        : await invoke('local_list', { path: pane.path, showHidden: !!S.settings.show_hidden });
      if (moved()) return;
      if (pane.path && !quiet) { S.settings.last_local_dir = pane.path; saveSettings(); }
    } else {
      entries = await invoke('remote_list', { session: tab.session, path: pane.path });
      if (moved()) return;
      if (!S.settings.show_hidden) entries = entries.filter((e) => !e.name.startsWith('.'));
    }
    if (before != null && JSON.stringify(entries) === before) return;
    pane.error = null;
    pane.entries = entries;
    if (isLocalTab(tab) && !S.sites.some((x) => x.id === tab.site.id)) rememberTabs(); // its folders are kept
    pane.disk = null;
    const diskIo = inImage(tab, side) ? dirIo.path(fsPath(side, pane.path)) : side === 'remote' && tab.site.protocol === 'cbm' ? dirIo.session(tab.session)
      : inAmiga(tab, side) ? { read: () => invoke('adf_info_path', { path: fsPath(side, pane.path) }) } : side === 'remote' && tab.site.protocol === 'adf' ? { read: () => invoke('adf_info', { session: tab.session, path: pane.path }) } : null;
    if (diskIo) diskIo.read().then((d) => { pane.disk = d; if (tab === cur()) { if (pane.c64) renderRows(tab, side); else renderFoot(tab, side); } }).catch(() => {});
    if (keepSel) { const names = new Set(entries.map((e) => e.name)); pane.sel = new Set([...pane.sel].filter((n) => names.has(n))); }
    else pane.sel.clear();
  } catch (e) {
    if (moved()) return;
    pane.entries = [];
    pane.error = friendly(e);
    if (side === 'remote' && String(e) === 'NOT_CONNECTED') { tab.session = null; tab.status = 'offline'; }
  } finally {
    if (!quiet && !moved()) pane.loading = false;
    setBusy(false);
  }
  // the head stays when quiet: the user may be typing in its fields
  if (tab === cur()) { if (quiet && !pane.error) renderRows(tab, side); else renderPane(tab, side); renderStatus(); renderToolbar(); }
}

function navigate(tab, side, path, { push = true } = {}) {
  const pane = tab[side];
  if (path == null) return;
  if (push && pane.path !== path) pane.back.push(pane.path);
  const from = pane.path;
  pane.path = path;
  pane.sel.clear();
  pane.filter = '';
  // going up: put the cursor on the folder we came from
  pane.cursor = sideParent(side, from) === path ? lastName(side, from) : null;
  listPane(tab, side, { keepSel: false });
}
const lastName = (side, p) => (side === 'local' && isWin() && /^[A-Za-z]:\\?$/.test(p) ? p.replace(/\\?$/, '\\') : p.replace(/[\\/]+$/, '').split(/[\\/]/).pop());
const goUp = (tab, side) => { const p = sideParent(side, tab[side].path); if (p != null) navigate(tab, side, p); };
function goBack(tab, side) {
  const pane = tab[side];
  const p = pane.back.pop();
  if (p != null) navigate(tab, side, p, { push: false });
}

// ───────────────────────── visible rows ─────────────────────────

function filterRe(f) {
  if (!f) return null;
  const esc = f.replace(/[.+^${}()|[\]\\]/g, '\\$&').replace(/\*/g, '.*').replace(/\?/g, '.');
  return new RegExp(f.includes('*') || f.includes('?') ? `^${esc}$` : esc, 'i');
}

function visibleEntries(pane) {
  const re = filterRe(pane.filter);
  const list = re ? pane.entries.filter((e) => re.test(e.name)) : pane.entries.slice();
  if (pane.c64) return list; // a disk image as the C64 lists it: in directory order
  const { key, asc } = pane.sort;
  const dir = asc ? 1 : -1;
  list.sort((a, b) => {
    if (a.dir !== b.dir) return a.dir ? -1 : 1;
    let c = 0;
    if (key === 'size') c = (a.size || 0) - (b.size || 0);
    else if (key === 'mtime') c = (a.mtime || 0) - (b.mtime || 0);
    else if (key === 'ext' && !a.dir) c = ext(a.name).localeCompare(ext(b.name));
    if (!c) c = a.name.localeCompare(b.name, undefined, { numeric: true, sensitivity: 'base' });
    return c * dir;
  });
  return list;
}
const ext = (n) => { const i = n.lastIndexOf('.'); return i > 0 ? n.slice(i + 1).toLowerCase() : ''; };

/** Compare mode: how a row differs from the same name on the other side. */
function compareMark(tab, side, e) {
  if (!tab.compare || !tab.session) return '';
  const other = tab[side === 'local' ? 'remote' : 'local'];
  const o = other.entries.find((x) => x.name === e.name && x.dir === e.dir);
  if (!o) return 'only';
  if (e.dir) return '';
  if (e.size !== o.size) return (e.mtime || 0) > (o.mtime || 0) ? 'newer' : 'diff';
  return (e.mtime || 0) > (o.mtime || 0) + 60 ? 'newer' : 'same';
}

// ───────────────────────── rendering: shell ─────────────────────────

function renderAll() {
  renderTabs();
  renderToolbar();
  renderMain();
  renderQueue();
  renderStatus();
  const tab = cur();
  document.title = tab ? `FileStar — ${tab.site.name || tab.site.host}` : 'FileStar';
}

function statusDot(tab) {
  return h('span.cdot.' + tab.status, { title: { connected: t('Kapcsolódva'), connecting: t('Kapcsolódás…'), offline: t('Nincs kapcsolat') }[tab.status] });
}

/** Drag & drop reorder of the tabs; the active tab stays active. */
function moveTab(from, to) {
  const active = cur();
  S.tabs.splice(to, 0, ...S.tabs.splice(from, 1));
  S.active = S.tabs.indexOf(active);
  renderTabs();
}

function renderTabs() {
  const el = document.getElementById('tabs');
  el.replaceChildren(
    ...S.tabs.map((tab, i) => {
      const running = S.queue.filter((j) => j.tabId === tab.id && j.status === 'running').length;
      return h('div.tab' + (i === S.active ? '.active' : ''), {
        style: tab.site.color ? { '--tab-color': tab.site.color } : {},
        title: `${PROTOS[tab.site.protocol]?.label || ''} · ${tab.site.user ? tab.site.user + '@' : ''}${tab.site.host || tab.site.s3_bucket || tab.site.onedrive_account || tab.site.gdrive_account || tab.site.sd_image || ''}`,
        on: {
          mousedown: (e) => { if (e.button === 1) { e.preventDefault(); closeTab(i); } },
          pointerdown: (e) => dragTab(e, i, moveTab),
          click: () => activate(i),
          contextmenu: (e) => contextMenu(e, [
            tab.session ? { label: t('Kapcsolat bontása'), icon: 'unplug', action: () => disconnectTab(tab) } : { label: t('Kapcsolódás'), icon: 'plug', action: () => connectTab(tab) },
            { label: t('Újrakapcsolódás'), icon: 'refresh', action: async () => { await disconnectTab(tab); connectTab(tab); } },
            { label: t('Fül duplikálása'), icon: 'copy', action: () => openTab(tab.site) },
            S.sites.some((s) => s.id === tab.site.id) ? { label: t('Oldal szerkesztése…'), icon: 'edit', action: () => siteManager(tab.site.id) } : null,
            '-',
            { label: t('Bezárás'), icon: 'close', action: () => closeTab(i) },
          ]),
        },
      }, tab.site.color ? h('span.tcolor') : null, statusDot(tab), icon(PROTOS[tab.site.protocol]?.icon || 'server'),
      h('span.name', tab.site.name || tab.site.host || '?'),
      running ? h('span.tab-changes', String(running)) : null,
      h('button.x', { title: t('Bezárás'), on: { click: (e) => { e.stopPropagation(); closeTab(i); } } }, icon('close')));
    }),
    h('button.tab-add', { title: t('Új kapcsolat (Oldalkezelő)'), on: { click: () => siteManager() } }, icon('plus')));
  fitTabs(el, S.active, (i) => {
    const s = S.tabs[i].site;
    return { label: s.name || s.host || '?', icon: PROTOS[s.protocol]?.icon || 'server', action: () => activate(i) };
  });
}

function tb(ic, label, action, { disabled = false, title = '', badge = null, cls = '' } = {}) {
  return h('button.tb' + cls, { disabled: disabled || null, title: title || label, on: { click: action } },
    icon(ic), h('span', label), badge ? h('span.badge', String(badge)) : null);
}

function renderToolbar() {
  const tab = cur();
  const on = !!tab?.session;
  const fp = tab ? tab[tab.focus] : null;
  const hasSel = !!fp && fp.sel.size > 0;
  const active = S.queue.filter((j) => j.status === 'running' || j.status === 'queued').length;
  document.getElementById('toolbar').replaceChildren(
    tb('server', t('Oldalak'), () => siteManager(), { title: t('Oldalkezelő (Ctrl+S)') }),
    tb('bolt', t('Gyors'), quickConnect, { title: t('Gyors kapcsolódás (Ctrl+Q)') }),
    tb('drive', t('Helyi'), openLocalTab, { title: t('Új fül, amelyen a jobb oldalon is helyi fájlok vannak (két helyi panel)') }),
    h('div.tb-sep'),
    on ? tb('unplug', t('Bontás'), () => disconnectTab(tab))
      : tb('plug', t('Kapcsolódás'), () => tab && connectTab(tab), { disabled: !tab || tab.status === 'connecting' }),
    h('div.tb-sep'),
    tb('upload', t('Feltöltés'), () => transfer(tab, 'local'), { disabled: !on || !tab.local.sel.size, title: t('A kijelölt helyi elemek feltöltése (F5)') }),
    tb('download', t('Letöltés'), () => transfer(tab, 'remote'), { disabled: !on || !tab.remote.sel.size || (isAgon(tab) && !agonCanDownload(tab)), title: t('A kijelölt távoli elemek letöltése (F5)') }),
    h('div.tb-sep'),
    tb('folderPlus', t('Új mappa'), () => mkdirDlg(tab, tab.focus), { disabled: !tab || inImage(tab, tab.focus) || inArchive(tab, tab.focus) || (tab.focus === 'remote' && (!on || tab.site.protocol === 'cbm')), title: t('Új mappa (F7)') }),
    tb('rename', t('Átnevezés'), () => renameDlg(tab, tab.focus), { disabled: !hasSel || fp.sel.size !== 1, title: t('Átnevezés (F2)') }),
    tb('trash', t('Törlés'), () => deleteSel(tab, tab.focus), { disabled: !hasSel, title: t('Törlés (Del)') }),
    tb('refresh', t('Frissítés'), () => { listPane(tab, 'local'); listPane(tab, 'remote'); }, { disabled: !tab, title: t('Frissítés (Ctrl+R)') }),
    h('div.tb-sep'),
    tb('sync', t('Csak újak'), () => syncNewDlg(tab, tab.focus), { disabled: !on, title: t('Csak az új fájlok átmásolása a kijelölt (aktív) oldalról a másikra, az almappákkal együtt; előtte megmutatja, mi kerül át') }),
    tb('compare', t('Összevetés'), () => { tab.compare = !tab.compare; renderAll(); }, { disabled: !on, cls: tab?.compare ? '.on' : '', title: t('A két oldal összevetése: hiányzó, eltérő és újabb fájlok kiemelése') }),
    aiOn() ? tb('sparkle', t('AI elemzés'), () => aiFolder(tab), { disabled: !on, cls: '.ai', title: t('A két mappa (almappákkal) összevetése, és AI összefoglaló: mi változott, melyik oldal újabb, kockázatok, teendők') }) : null,
    isAgon(tab) ? tb('console', t('Konzol'), () => agonConsole(tab), { disabled: !on, title: t('Az Agon szövege (konzol módban) és parancsok gépelése') }) : null,
    tb('edit', t('Szerkesztés'), () => editRemote(tab), { disabled: !on || (isAgon(tab) && !agonCanDownload(tab)) || tab.focus !== 'remote' || fp.sel.size !== 1 || [...fp.entries].find((e) => fp.sel.has(e.name))?.dir, title: t('Távoli fájl megnyitása szerkesztésre; mentéskor automatikusan visszatöltődik') }),
    dirSide(tab) || tab?.site.protocol === 'cbm' ? tb('disk', t('Könyvtár'), () => editDir(tab), { disabled: !dirSide(tab), title: t('A lemez könyvtárának szerkesztése PETSCII-szerkesztővel: sorrend, nevek, típusok, „direktori art”') }) : null,
    h('div.tb-spacer'),
    ...(S.donationVisible ? [h('span.tb-donate', tb('coffee', t('Vegyél nekem egy kávét'), () => openDonate(), { title: t('A FileStar ingyenes. Ha hasznos neked, egy kis adománnyal támogathatod a fejlesztést.') }))] : []),
    tb('queue', t('Átvitelek'), () => { S.queueOpen = !S.queueOpen; uiSet('fs.queueOpen', S.queueOpen ? '1' : '0'); renderQueue(); renderXferStatus(); }, { badge: active || null, cls: S.queueOpen ? '.on' : '' }),
    tb(document.documentElement.dataset.theme === 'light' ? 'moon' : 'sun', t('Téma'), toggleTheme),
    tb('settings', t('Beállítások'), settingsDlg),
    tb('info', t('Névjegy'), aboutDlg),
  );
}

function toggleTheme() {
  S.settings.theme = document.documentElement.dataset.theme === 'light' ? 'dark' : 'light';
  applyTheme(); saveSettings(); renderAll();
}

function renderMain() {
  const main = document.getElementById('main');
  const tab = cur();
  if (!tab) { main.replaceChildren(welcome()); return; }
  const left = paneShell(tab, 'local');
  const right = paneShell(tab, 'remote');
  const split = h('div.splitter-v');
  main.replaceChildren(left, split, right);
  splitter(split, left, { min: 260, max: 3000, key: 'fs.leftWidth' });
  renderPane(tab, 'local');
  renderPane(tab, 'remote');
}

function welcome() {
  const recent = S.sites.slice(0, 12);
  return h('div.welcome', h('div.welcome-box',
    h('h1', h('img', { src: 'img/icon.svg', alt: '' }), 'FileStar'),
    h('div.lead', t('FTP, FTPS, SFTP, Amazon S3 és OneDrive kliens két panellel, átviteli sorral.')),
    h('div.actions',
      h('button.btn.primary', { on: { click: () => siteManager() } }, icon('server'), t('Oldalkezelő')),
      h('button.btn', { on: { click: quickConnect } }, icon('bolt'), t('Gyors kapcsolódás')),
      h('button.btn', { on: { click: openLocalTab } }, icon('drive'), t('Két helyi panel')),
      h('button.btn', { on: { click: () => siteManager(null, 'new') } }, icon('plus'), t('Új oldal'))),
    recent.length ? h('div.recent', ...recent.map((s) => h('div.recent-item', { on: { dblclick: () => openTab(s), click: () => openTab(s) } },
      s.color ? h('span.sdot', { style: { background: s.color } }) : icon(PROTOS[s.protocol]?.icon || 'server'),
      h('div', h('div', s.name || s.host), h('div.p', siteSubtitle(s))),
      h('span.x.p', PROTOS[s.protocol]?.label || '')))) : h('div.empty-sites', t('Még nincs mentett oldal. Hozz létre egyet az Oldalkezelőben.'))));
}

function siteSubtitle(s) {
  if (s.protocol === 's3') return `${s.s3_bucket || '?'} · ${s.s3_endpoint || s.s3_region || 'AWS'}`;
  if (s.protocol === 'onedrive') return s.onedrive_account || t('nincs bejelentkezve');
  if (s.protocol === 'gdrive') return s.gdrive_account || t('nincs bejelentkezve');
  if (s.protocol === 'nextsd') return s.sd_image || '?';
  if (s.protocol === 'cbm' || s.protocol === 'adf') return s.disk_image || '?';
  if (s.protocol === 'local') return s.remote_dir || t('Helyi gép');
  if (s.protocol === 'next') return '.sync5 · TCP 2048';
  if (s.protocol === 'agon') return `${s.agon_port || t('automatikus port')} · ${s.remote_dir || '/'}`;
  return `${s.user ? s.user + '@' : ''}${s.host}${s.port ? ':' + s.port : ''}`;
}

// ───────────────────────── rendering: panes ─────────────────────────

const COLS = [
  { key: 'name', label: () => t('Név') },
  { key: 'ext', label: () => t('Típus') },
  { key: 'size', label: () => t('Méret') },
  { key: 'mtime', label: () => t('Módosítva') },
  { key: 'perms', label: () => t('Jogok') },
];

function paneShell(tab, side) {
  const el = h('section.fpane.' + side + (tab.focus === side ? '.focus' : ''), {
    on: { mousedown: () => setFocus(tab, side) },
  });
  el.dataset.side = side;
  el.append(h('div.fp-head'), h('div.fp-cols'), h('div.fp-body', { tabindex: '0' }), h('div.fp-foot'));
  tab[side].el = el;
  wireBody(tab, side, el.querySelector('.fp-body'));
  return el;
}

function setFocus(tab, side) {
  if (tab.focus === side) return;
  tab.focus = side;
  tab.local.el?.classList.toggle('focus', side === 'local');
  tab.remote.el?.classList.toggle('focus', side === 'remote');
  renderToolbar();
}

const VIEWS = [
  ['details', 'viewList', () => t('Részletek')],
  ['small', 'viewSmall', () => t('Kis ikonok')],
  ['large', 'viewLarge', () => t('Nagy ikonok (képek előnézetével)')],
];
/** Sort orders of the file list (folders always come first). */
const SORTS = [
  ['name', () => t('Név')],
  ['ext', () => t('Típus (kiterjesztés)')],
  ['size', () => t('Méret')],
  ['mtime', () => t('Módosítás dátuma')],
];

/** The remembered sort of a side, stored as "key:1" / "key:0". */
function loadSort(side) {
  const [key, asc] = String(uiGet('fs.sort.' + side) || '').split(':');
  return SORTS.some(([k]) => k === key) ? { key, asc: asc !== '0' } : { key: 'name', asc: true };
}

function setSort(tab, side, sort) {
  const pane = tab[side];
  pane.sort = sort;
  uiSet('fs.sort.' + side, `${sort.key}:${sort.asc ? 1 : 0}`);
  renderPane(tab, side);
}

/** Menu items: the sort keys, then ascending / descending. */
function sortItems(tab, side) {
  const { key, asc } = tab[side].sort;
  return [
    { header: t('Rendezés') },
    ...SORTS.map(([k, label]) => ({ label: label() + (key === k ? '  ✓' : ''), action: () => setSort(tab, side, { key: k, asc: key === k ? asc : true }) })),
    '-',
    { label: t('Növekvő') + (asc ? '  ✓' : ''), icon: 'up', action: () => setSort(tab, side, { key, asc: true }) },
    { label: t('Csökkenő') + (!asc ? '  ✓' : ''), icon: 'down', action: () => setSort(tab, side, { key, asc: false }) },
  ];
}

const IMG_EXT = /\.(jpe?g|png|gif|webp|bmp|ico|svg)$/i;

/** Details, small icons or large icons; remembered for the side. */
function setView(tab, side, view) {
  const pane = tab[side];
  if (pane.view === view) return;
  pane.view = view;
  uiSet('fs.view.' + side, view);
  renderPane(tab, side);
  setFocus(tab, side);
}

// ── thumbnails: made in Rust, cached here, loaded as the tiles scroll into view ──
const thumbCache = new Map();
const thumbQueue = { local: [], remote: [] };
const thumbBusy = { local: 0, remote: 0 };
const THUMB_PARALLEL = { local: 4, remote: 2 };

function thumbKey(tab, side, e, px) {
  return `${side === 'remote' ? tab.site.id : ''}|${sideJoin(side, tab[side].path, e.name)}|${e.size}|${e.mtime}|${px}`;
}

function wantThumb(tab, side, e, px, img) {
  const key = thumbKey(tab, side, e, px);
  if (thumbCache.has(key)) { const v = thumbCache.get(key); if (v) showThumb(img, v); return; }
  const kind = side === 'remote' ? 'remote' : 'local';
  thumbQueue[kind].push({ tab, side, e, px, img, key, path: sideJoin(side, tab[side].path, e.name) });
  pumpThumbs(kind);
}

function showThumb(img, url) {
  img.src = url;
  img.closest('.ti')?.classList.add('has-thumb');
}

async function pumpThumbs(kind) {
  while (thumbBusy[kind] < THUMB_PARALLEL[kind] && thumbQueue[kind].length) {
    const job = thumbQueue[kind].pop(); // the newest first: what is on screen now
    if (!job.img.isConnected) continue;
    if (thumbCache.has(job.key)) { const v = thumbCache.get(job.key); if (v) showThumb(job.img, v); continue; }
    thumbBusy[kind]++;
    (async () => {
      let url = null;
      try {
        url = kind === 'local'
          ? await invoke('local_thumb', { path: job.path, size: job.px })
          : job.tab.session ? await invoke('remote_thumb', { session: job.tab.session, server: job.tab.site.id, path: job.path, fileSize: job.e.size || 0, mtime: job.e.mtime || 0, size: job.px }) : null;
      } catch { url = null; }
      if (job.tab.session || kind === 'local') thumbCache.set(job.key, url);
      if (url && job.img.isConnected) showThumb(job.img, url);
      thumbBusy[kind]--;
      pumpThumbs(kind);
    })();
  }
}

const thumbObserver = new IntersectionObserver((list) => {
  for (const it of list) {
    if (!it.isIntersecting) continue;
    thumbObserver.unobserve(it.target);
    it.target._want?.();
  }
}, { rootMargin: '200px' });

function renderPaneHead(tab, side) {
  const pane = tab[side];
  if (!pane.el) return;
  const head = pane.el.querySelector('.fp-head');
  const remote = side === 'remote';
  const title = remote ? (tab.site.name || tab.site.host || t('Helyi gép')) : t('Helyi gép');
  const pathInp = h('input.inp.fp-path', { value: pane.path || (isWin() ? t('Meghajtók') : '/'), spellcheck: 'false',
    on: { keydown: (e) => { if (e.key === 'Enter') { e.preventDefault(); let v = e.target.value.trim() || (remote ? '/' : ''); if (remote && isLocalTab(tab) && (/^[A-Za-z]:/.test(v) || v.includes('\\'))) v = paneOfNative(v); if (remote && !v.startsWith('/')) v = remoteJoin(pane.path, v); navigate(tab, side, v); } if (e.key === 'Escape') e.target.value = pane.path; } } });
  const filter = h('input.inp.fp-filter', { value: pane.filter, placeholder: t('Szűrő (pl. *.jpg)'), spellcheck: 'false',
    on: { input: (e) => { pane.filter = e.target.value; renderRows(tab, side); } } });
  head.replaceChildren(
    h('div.fp-title', icon(remote ? (PROTOS[tab.site.protocol]?.icon || 'server') : 'drive'), h('span.t', title),
      remote ? statusDot(tab) : null, pane.loading ? icon('refresh', 'spin') : null, h('span.grow'),
      remote && !tab.session && tab.status !== 'connecting' ? h('button.btn.sm.primary', { on: { click: () => connectTab(tab) } }, icon('plug'), t('Kapcsolódás')) : null,
      h('div.fp-views',
        diskPane(tab, side) ? h('button.icon-btn.petscii-btn' + (petsciiNames() ? '.on' : ''), {
          title: t('PETSCII nevek: a fájlnevek a C64 karaktereivel (be / ki)'),
          on: { click: () => { uiSet('fs.petscii', petsciiNames() ? '0' : '1'); for (const sd of ['local', 'remote']) if (diskPane(tab, sd)) renderPane(tab, sd); } } }, 'C64') : null,
        h('button.icon-btn', { title: t('Rendezés: {0} ({1})', SORTS.find(([k]) => k === pane.sort.key)?.[1]() || '', pane.sort.asc ? t('növekvő') : t('csökkenő')),
          on: { click: (e) => contextMenu(e, sortItems(tab, side)) } }, icon('sort')),
        VIEWS.map(([v, ic, label]) => h('button.icon-btn' + (pane.view === v ? '.on' : ''),
          { title: label(), on: { click: () => setView(tab, side, v) } }, icon(ic)))),
      filter),
    h('div.fp-nav',
      h('button.icon-btn', { title: t('Vissza (Alt+←)'), disabled: !pane.back.length || null, on: { click: () => goBack(tab, side) } }, icon('undo')),
      h('button.icon-btn', { title: t('Fel (Backspace)'), on: { click: () => goUp(tab, side) } }, icon('arrowUp')),
      h('button.icon-btn', { title: t('Kezdőmappa'), on: { click: () => navigate(tab, side, remote ? (isLocalTab(tab) || isAgon(tab) ? tab.home || '/' : tab.site.remote_dir || '/') : S.local.home) } }, icon('home')),
      !remote && isWin() ? h('button.icon-btn', { title: t('Meghajtók'), on: { click: () => navigate(tab, side, '') } }, icon('drive')) : null,
      pathInp,
      h('button.icon-btn', { title: t('Frissítés'), on: { click: () => listPane(tab, side) } }, icon('refresh'))));
}

function renderPane(tab, side) {
  const pane = tab[side];
  if (!pane.el) return;
  renderPaneHead(tab, side);
  const cols = pane.el.querySelector('.fp-cols');
  cols.replaceChildren(...COLS.map((c) => h('div.fc.c-' + c.key + (pane.sort.key === c.key ? '.sorted' : ''), {
    on: { click: () => setSort(tab, side, { key: c.key === 'perms' ? 'name' : c.key, asc: pane.sort.key === c.key ? !pane.sort.asc : true }) },
  }, c.label(), pane.sort.key === c.key ? icon(pane.sort.asc ? 'up' : 'down') : null)));
  renderRows(tab, side);
}

function renderRows(tab, side) {
  const pane = tab[side];
  const body = pane.el?.querySelector('.fp-body');
  if (!body) return;
  body.className = 'fp-body';
  pane.el.classList.remove('tiles');
  if (side === 'remote' && !tab.session) {
    if (isNext(tab) && tab.status === 'connecting') body.replaceChildren(nextWaiting(tab));
    else body.replaceChildren(h('div.empty', icon(tab.status === 'connecting' ? 'refresh' : 'unplug', tab.status === 'connecting' ? 'spin' : ''),
      tab.status === 'connecting' ? t('Kapcsolódás…') : (tab.error || t('Nincs kapcsolat')),
      tab.status !== 'connecting' ? h('button.btn.primary', { on: { click: () => connectTab(tab) } }, icon('plug'), t('Kapcsolódás')) : null));
    renderFoot(tab, side);
    return;
  }
  if (pane.error) {
    body.replaceChildren(h('div.empty', icon('info'), pane.error, h('button.btn', { on: { click: () => listPane(tab, side) } }, icon('refresh'), t('Újra'))));
    renderFoot(tab, side);
    return;
  }
  pane.c64 = diskPane(tab, side) && petsciiNames();
  pane.el.classList.toggle('c64', pane.c64);
  if (pane.c64) { renderC64Rows(tab, side, body); return; }
  const list = visibleEntries(pane);
  const frag = document.createDocumentFragment();
  const parent = sideParent(side, pane.path);
  const tiles = pane.view !== 'details';
  body.className = 'fp-body view-' + pane.view;
  pane.el.classList.toggle('tiles', tiles);
  const px = pane.view === 'large' ? 160 : 64;
  if (parent != null && !pane.filter) {
    frag.append(tiles
      ? h('div.frow.tile.up', { dataset: { name: '..' }, title: t('Fel (Backspace)') }, h('div.ti', icon('arrowUp')), h('div.tn', '..'))
      : h('div.frow.up', { dataset: { name: '..' } }, h('div.fc.c-name', icon('arrowUp'), h('span.n', '..')), h('div.fc.c-ext'), h('div.fc.c-size'), h('div.fc.c-mtime'), h('div.fc.c-perms')));
  }
  for (const e of list) {
    const mark = compareMark(tab, side, e);
    const cls = (pane.sel.has(e.name) ? '.sel' : '') + (pane.cursor === e.name ? '.cur' : '') + (e.dir ? '.dir' : '') + (mark ? '.cmp-' + mark : '') + (isCut(tab, side, e) ? '.cut' : '');
    if (tiles) {
      const isImg = !e.dir && IMG_EXT.test(e.name);
      const img = isImg ? h('img', { alt: '', draggable: 'false' }) : null;
      const tile = h('div.frow.tile' + cls, { dataset: { name: e.name },
        title: `${e.name}${e.dir ? '' : '\n' + fmtSize(e.size)}${e.mtime ? '\n' + fmtDate(e.mtime, true) : ''}` },
        h('div.ti', icon(e.drive ? 'drive' : e.dir ? 'folder' : isImg ? 'image' : fileIcon(e.name)), img),
        h('div.tn', rowName(tab, side, e), e.link ? h('span.lnk', ' ↪') : null),
        pane.view === 'large' ? h('div.tm', e.dir ? '' : fmtSize(e.size)) : null);
      if (img) { tile._want = () => wantThumb(tab, side, e, px, img); thumbObserver.observe(tile); }
      frag.append(tile);
      continue;
    }
    frag.append(h('div.frow' + cls, { dataset: { name: e.name } },
      h('div.fc.c-name', { title: diskPane(tab, side) && petsciiNames() ? e.name : null }, icon(e.drive ? 'drive' : e.dir ? 'folder' : fileIcon(e.name)), h('span.n', rowName(tab, side, e)), e.link ? h('span.lnk', '↪') : null),
      h('div.fc.c-ext', e.dir ? '' : ext(e.name).toUpperCase()),
      h('div.fc.c-size', e.dir ? '' : fmtSize(e.size)),
      h('div.fc.c-mtime', e.mtime ? fmtDate(e.mtime, true) : ''),
      h('div.fc.c-perms', e.perms || '')));
  }
  if (!list.length && side === 'remote' && agonSendOnly(tab) && !pane.filter) frag.append(agonEmpty(tab));
  else if (!list.length && parent == null) frag.append(h('div.empty.small', pane.filter ? t('Nincs találat') : t('Üres mappa')));
  else if (!list.length) frag.append(h('div.empty.small', pane.filter ? t('Nincs találat') : t('Üres mappa')));
  body.replaceChildren(frag);
  body.querySelector('.frow.cur')?.scrollIntoView({ block: 'nearest' });
  renderFoot(tab, side);
}

/**
 * A disk image as LIST shows it on a C64: the header in reverse, a line per
 * file (blocks, "name", type) in directory order, BLOCKS FREE. Drawn with the
 * C64 characters in the theme's text colour on the pane's own background; the
 * names and block counts come from the disk's directory.
 */
function renderC64Rows(tab, side, body) {
  const pane = tab[side];
  body.className = 'fp-body c64-list';
  pane.el.classList.remove('tiles');
  const d = pane.disk;
  const list = visibleEntries(pane);
  const colors = { fg: cssRgb(getComputedStyle(body).color), bg: null };
  const line = (cells, width) => lineCanvas(cells, width, colors);
  // the directory read with the listing: the same files in the same order
  const dirOf = d && d.entries.length === pane.entries.length ? (e) => d.entries[pane.entries.indexOf(e)] : () => null;
  const TYPES = ['DEL', 'SEQ', 'PRG', 'USR', 'REL', 'CBM'];
  const frag = document.createDocumentFragment();
  if (sideParent(side, pane.path) != null && side === 'local' && !pane.filter) {
    frag.append(h('div.frow.up.c64-row', { dataset: { name: '..' }, title: t('Kilépés a lemezképből') }, line(textCells('..'))));
  }
  if (d) frag.append(h('div.c64-line', line(headerCells({ name: d.name, id: d.id }))));
  for (const e of list) {
    const di = dirOf(e);
    const p = e.perms || '';
    const ftype = di ? di.ftype : ((p.startsWith('*') ? 0 : 0x80) | (p.endsWith('<') ? 0x40 : 0) | Math.max(0, TYPES.indexOf(p.replace(/[*<]/g, ''))));
    const blocks = di ? di.blocks : Math.ceil((e.size || 0) / 254);
    const name = di ? di.name : paddedName(hostNameBytes(e.name));
    const mark = compareMark(tab, side, e);
    const cls = (pane.sel.has(e.name) ? '.sel' : '') + (pane.cursor === e.name ? '.cur' : '') + (mark ? '.cmp-' + mark : '') + (isCut(tab, side, e) ? '.cut' : '');
    frag.append(h('div.frow.c64-row' + cls, { dataset: { name: e.name }, title: `${e.name} · ${fmtSize(e.size)}` },
      line(entryCells({ blocks, ftype, name }), 28)));
  }
  if (!list.length && pane.filter) frag.append(h('div.empty.small', t('Nincs találat')));
  if (d) frag.append(h('div.c64-line', line(textCells(`${d.free} BLOCKS FREE.`))));
  body.replaceChildren(frag);
  body.querySelector('.frow.cur')?.scrollIntoView({ block: 'nearest' });
  renderFoot(tab, side);
}

function fileIcon(name) {
  return 'file';
}

function renderFoot(tab, side) {
  const pane = tab[side];
  const foot = pane.el?.querySelector('.fp-foot');
  if (!foot) return;
  const files = pane.entries.filter((e) => !e.dir);
  const sel = pane.entries.filter((e) => pane.sel.has(e.name));
  const selSize = sel.reduce((a, e) => a + (e.dir ? 0 : e.size || 0), 0);
  foot.replaceChildren(
    h('span', sel.length ? t('{0} kijelölve ({1})', sel.length, fmtSize(selSize)) : t('{0} mappa, {1} fájl ({2})', pane.entries.length - files.length, files.length, fmtSize(files.reduce((a, e) => a + (e.size || 0), 0)))),
    pane.disk ? diskFree(pane.disk) : null,
    tab.compare && side === 'remote' ? h('span.legend', h('i.cmp-only'), t('csak itt'), h('i.cmp-newer'), t('újabb'), h('i.cmp-diff'), t('eltér')) : null);
}

/** "D64 · 600 / 664 blokk szabad" with a bar, and the directory entries (Amiga: name and file system), for a disk image's footer. */
function diskFree(d) {
  if (d.kind === 'hdf' && !d.total) return h('span.disk-free', h('b', 'HDF'), h('span.disk-ent', d.fs === 'RDB' ? t('Partíciók: {0}', d.name) : `${d.name} · ${d.fs}`)); // the list of partitions
  const total = d.total || d.free;
  const used = total ? Math.max(0, Math.min(1, (total - d.free) / total)) : 0;
  return h('span.disk-free', { title: t('{0} szabad blokk ({1}), {2} foglalt', d.free, fmtSize(d.free * (d.block || 254)), total - d.free) },
    h('b', d.kind.toUpperCase()),
    h('span.disk-bar', h('i', { style: { width: Math.round(used * 100) + '%' }, class: used > 0.9 ? 'full' : '' })),
    t('{0} / {1} blokk szabad', d.free, total),
    h('span.disk-ent', d.entries ? t('{0} / {1} bejegyzés', d.entries.length, d.max) : `${d.name} · ${d.fs}${d.read_only ? ' · ' + t('csak olvasható') : ''}`));
}

// ───────────────────────── pane interaction ─────────────────────────

function rowsOrder(tab, side) {
  return visibleEntries(tab[side]).map((e) => e.name);
}

function selectRow(tab, side, name, e) {
  const pane = tab[side];
  if (name === '..') { pane.sel.clear(); pane.cursor = null; paintSelection(tab, side); renderToolbar(); return; }
  if (e?.shiftKey && pane.anchor) {
    const order = rowsOrder(tab, side);
    const a = order.indexOf(pane.anchor), b = order.indexOf(name);
    if (!(e.ctrlKey || e.metaKey)) pane.sel.clear();
    for (let i = Math.min(a, b); i <= Math.max(a, b); i++) pane.sel.add(order[i]);
  } else if (e?.ctrlKey || e?.metaKey) {
    if (pane.sel.has(name)) pane.sel.delete(name); else pane.sel.add(name);
    pane.anchor = name;
  } else {
    pane.sel = new Set([name]);
    pane.anchor = name;
  }
  pane.cursor = name;
  paintSelection(tab, side);
  renderToolbar();
  renderStatus();
}

/** Updates the selected / cursor marks on the existing rows, keeping the
 * row elements (rebuilding them between two clicks breaks double-click). */
function paintSelection(tab, side) {
  const pane = tab[side];
  const body = pane.el?.querySelector('.fp-body');
  if (!body) return;
  for (const r of body.querySelectorAll('.frow')) {
    const n = r.dataset.name;
    r.classList.toggle('sel', pane.sel.has(n));
    r.classList.toggle('cur', pane.cursor === n);
  }
  body.querySelector('.frow.cur')?.scrollIntoView({ block: 'nearest' });
  renderFoot(tab, side);
}

/** The site of a local disk image: the saved one, or a new unsaved one. */
function imageSite(path) {
  const protocol = isAmigaImage(path) ? 'adf' : 'cbm';
  return S.sites.find((s) => s.protocol === protocol && normPath(s.disk_image || '') === normPath(path))
    || { ...blankSite(protocol), name: baseName(path), disk_image: path, local_dir: localParent(path) || '' };
}

/** Puts another disk image in the right pane of a disk image tab. The old one stays when the new one cannot be opened. */
async function changeDisk(tab, path) {
  if (tab.status === 'connecting' || tab.changing) return;
  if (tab.session && normPath(tab.site.disk_image || '') === normPath(path)) return listPane(tab, 'remote');
  const busyJobs = () => S.queue.some((j) => j.tabId === tab.id && (j.status === 'running' || j.status === 'queued'));
  const wait = () => toast(t('Még fut átvitel ezen a lemezen. Várd meg a végét, utána cserélhetsz lemezt.'), 'err');
  if (busyJobs()) return wait();
  const edited = S.watches.filter((w) => w.tabId === tab.id);
  if (edited.length && !await confirmDlg(t('Lemezcsere'), t('Erről a lemezről szerkesztésre megnyitott fájlok: {0}\nA csere után a mentésük már nem kerül vissza a lemezre.', edited.map((w) => w.name).join(', ')), t('Lemezcsere'))) return;
  const site = { ...imageSite(path) };
  tab.changing = true;
  try {
    const r = await busy(() => invoke('connect', { site, password: '', acceptFingerprint: null }));
    // closed, or something was started on the old disk in the meantime
    if (!S.tabs.includes(tab) || busyJobs()) {
      invoke('disconnect', { session: r.session }).catch(() => {});
      if (S.tabs.includes(tab)) wait();
      return;
    }
    if (tab.session) invoke('disconnect', { session: tab.session }).catch(() => {});
    // nothing of the old disk may be written to the new one
    S.watches = S.watches.filter((w) => w.tabId !== tab.id);
    for (const j of S.queue) if (j.tabId === tab.id) j.tabId = null;
    if (S.clip?.side === 'remote' && S.clip.tabId === tab.id) S.clip = null;
    if (S.sites.some((x) => x.id === tab.site.id)) tab.baseSite = tab.site.id;
    Object.assign(tab, { site, session: r.session, status: 'connected', error: null, home: r.home || '/', resume: null });
    const old = tab.remote;
    tab.remote = { ...newPane('remote', tab.home), view: old.view, sort: old.sort };
    rememberTabs();
    renderAll();
    await listPane(tab, 'remote', { keepSel: false });
  } catch (e) {
    toast(`${baseName(path)}: ${friendly(e)}`, 'err');
  } finally {
    tab.changing = false;
  }
}

/** Opens a local disk image in a tab: its saved site, an open tab, or a new unsaved one. */
async function openImageTab(path, { edit = false } = {}) {
  const site = imageSite(path);
  const same = (s) => s.protocol === site.protocol && normPath(s.disk_image || '') === normPath(path);
  let tab = S.tabs.find((tb) => same(tb.site));
  if (tab) activate(S.tabs.indexOf(tab));
  else {
    tab = openTab(site, { connect: false });
  }
  if (!tab.session) await connectTab(tab);
  if (edit && tab.session && site.protocol === 'cbm') editDir(tab);
}

// ───────────────────────── uploads from GitStar ─────────────────────────

/** Files handed over by another app (GitStar: `filestar --upload <repo> <files…>`). */
async function takeUploads() {
  let reqs = [];
  try { reqs = await invoke('take_uploads'); } catch {}
  for (const r of reqs) await uploadRequestDlg(r);
}

/** "a/b.txt" of a file under the base folder (its name alone when it is outside). */
function relUnder(base, file) {
  const b = base.replace(/[\\/]+$/, '');
  const norm = (x) => (isWin() ? x.toLowerCase() : x);
  if (b && norm(file).startsWith(norm(b)) && /[\\/]/.test(file[b.length] || '')) return file.slice(b.length + 1).replace(/\\/g, '/');
  return baseName(file);
}

/**
 * Asks where the files go (a saved site and a folder on it, remembered per base folder),
 * then uploads them through that site's tab, keeping their folders under the base.
 */
async function uploadRequestDlg({ base, files }) {
  const sites = S.sites.filter((x) => x.protocol !== 'local');
  if (!sites.length) {
    toast(t('Nincs mentett oldal: előbb vegyél fel egyet az Oldalkezelőben.'), 'err');
    siteManager();
    return;
  }
  const key = 'upload.' + base;
  let last = {};
  try { last = JSON.parse(uiGet(key) || '{}'); } catch {}
  const rels = files.map((f) => relUnder(base, f));
  const siteSel = h('select.inp', sites.map((x) => h('option', { value: x.id }, `${x.name || x.host} · ${PROTOS[x.protocol]?.label || x.protocol}`)));
  siteSel.value = sites.some((x) => x.id === last.site) ? last.site : sites[0].id;
  const siteOf = () => sites.find((x) => x.id === siteSel.value);
  const keep = h('input', { type: 'checkbox', checked: last.keep !== false });
  const shown = rels.slice(0, 12).join('\n') + (rels.length > 12 ? `\n… (+${rels.length - 12})` : '');

  // the target folder is picked from the server's real folders (no typed path that may not exist):
  // the list holds the folder itself, its parent and its subfolders, and "new folder…"
  const folderSel = h('select.inp', { disabled: true });
  const folderNote = h('div.desc', { style: { marginTop: '4px' } });
  const noteText = h('span');
  const reconnectBtn = h('button.btn', { type: 'button', style: { marginLeft: '8px', display: 'none' }, on: { click: () => reconnect() } }, icon('refresh'), t('Újrakapcsolódás'));
  folderNote.append(noteText, reconnectBtn);
  /** The note under the folder list; `retry` offers a reconnect button. */
  const note = (text, retry = false) => { noteText.textContent = text; reconnectBtn.style.display = retry ? '' : 'none'; };
  let tab = null, dir = null, primary = null, gen = 0, retried = false;
  /** Whether the tab's connection still answers. */
  const alive = async () => {
    if (!tab?.session) return false;
    try { await invoke('remote_list', { session: tab.session, path: tab.home || '/' }); return true; } catch { return false; }
  };
  /** Drops the tab's connection and connects again, then lists `path` (else the last folder). */
  async function reconnect(path = null, my = ++gen) {
    setReady(false);
    const site = siteOf();
    note(t('Újrakapcsolódás: {0}…', site.name || site.host));
    const tb = tab || S.tabs.find((x) => x.site.id === site.id);
    if (tb) { await disconnectTab(tb); tab = null; }
    return connectSite(site, my, path || dir);
  }
  const upParent = (p) => { const x = p.replace(/\/+$/, ''); const i = x.lastIndexOf('/'); return i <= 0 ? '/' : x.slice(0, i); };
  const setReady = (ok) => { if (primary) primary.disabled = !ok; folderSel.disabled = !ok; };
  async function show(path) {
    const my = ++gen;
    setReady(false);
    note(t('Mappák betöltése…'));
    let entries;
    try { entries = await invoke('remote_list', { session: tab.session, path }); }
    catch (e) {
      if (my !== gen) return false;
      // a dropped connection (the home folder cannot be listed either): reconnect once
      if (!retried && !(await alive())) {
        retried = true;
        if (await reconnect(path, my)) return true;
        return false;
      }
      note(friendly(e), true);
      return false;
    }
    if (my !== gen) return false;
    dir = path;
    const subs = entries.filter((x) => x.dir && x.name !== '.' && x.name !== '..').map((x) => x.name).sort((a, b) => a.localeCompare(b));
    folderSel.replaceChildren(
      h('option', { value: '=' }, path),
      path !== '/' ? h('option', { value: '..' }, '↑ ' + t('Szülőmappa') + ' (' + upParent(path) + ')') : null,
      ...subs.map((n) => h('option', { value: '/' + n }, '› ' + n)),
      h('option', { value: '+' }, '+ ' + t('Új mappa…')),
    );
    folderSel.value = '=';
    note(subs.length ? t('{0} almappa – válassz egyet a belépéshez.', subs.length) : t('Nincs almappa.'));
    setReady(true);
    return true;
  }
  folderSel.addEventListener('change', async () => {
    const v = folderSel.value;
    folderSel.value = '=';
    if (v === '..') return show(upParent(dir));
    if (v.startsWith('/')) return show(remoteJoin(dir, v.slice(1)));
    if (v === '+') {
      const r = await formDlg(t('Új mappa'), [{ name: 'name', label: t('Név'), value: '' }], t('Létrehozás'));
      const name = r?.name?.trim();
      if (!name || /[\\/]/.test(name)) return;
      const p = remoteJoin(dir, name);
      try { await invoke('remote_mkdir', { session: tab.session, path: p }); } catch (e) { toast(friendly(e), 'err'); return; }
      show(p);
    }
  });
  // connects to the chosen site (its tab, opened if needed), then lists the remembered folder
  async function pickSite() {
    const my = ++gen;
    setReady(false);
    folderSel.replaceChildren();
    retried = false;
    const site = siteOf();
    note(t('Kapcsolódás: {0}…', site.name || site.host));
    return connectSite(site, my, last.site === site.id && last.path ? last.path : site.remote_dir || '/');
  }
  /** Connects the site's tab (opened if needed) and lists `want`, else its start folder. */
  async function connectSite(site, my, want) {
    let tb = S.tabs.find((x) => x.site.id === site.id);
    if (!tb) tb = openTab(site, { connect: false });
    if (!tb.session) await connectTab(tb);
    while (tb.status === 'connecting') await new Promise((r) => setTimeout(r, 150));
    if (my !== gen) return false;
    if (!tb.session) { note(tb.error || t('Nem sikerült kapcsolódni.'), true); return false; }
    tab = tb;
    if (await show(want)) return true;
    if (gen === my + 1 && want !== '/') return show(site.remote_dir && site.remote_dir !== want ? site.remote_dir : '/');
    return false;
  }
  siteSel.addEventListener('change', pickSite);

  const ok = await modal({
    title: t('Feltöltés ({0} fájl)', files.length),
    wide: true,
    body: h('div',
      h('div.desc', t('A(z) {0} mappából:', base)),
      h('pre.upload-list', shown),
      h('label.field', h('span', t('Oldal')), siteSel),
      h('label.field', { style: { marginTop: '10px' } }, h('span', t('Célmappa a szerveren')), folderSel),
      folderNote,
      h('label.chk', { style: { marginTop: '10px' } }, keep, t('A mappaszerkezet megtartása')),
    ),
    buttons: [{ label: t('Mégse'), value: false }, { label: t('Feltöltés'), value: true, primary: true }],
    onOpen: (m) => { primary = m.querySelector('.modal-f .primary'); setReady(false); pickSite(); },
  });
  gen++;
  if (!ok || !tab?.session || dir == null) return;
  const site = siteOf();
  uiSet(key, JSON.stringify({ site: site.id, path: dir, keep: keep.checked }));
  S.active = S.tabs.indexOf(tab);
  renderAll();

  // one transfer per target folder; the folders are made first (an error = it exists)
  const groups = new Map();
  files.forEach((f, i) => {
    const rel = keep.checked ? rels[i] : baseName(f);
    const sub = rel.includes('/') ? rel.slice(0, rel.lastIndexOf('/')) : '';
    if (!groups.has(sub)) groups.set(sub, []);
    groups.get(sub).push(f);
  });
  const decide = {};
  const mkdirs = new Set([dir]);
  for (const sub of groups.keys()) {
    let p = dir;
    for (const part of sub.split('/').filter(Boolean)) { p = remoteJoin(p, part); mkdirs.add(p); }
  }
  setBusy(true);
  try {
    for (const p of mkdirs) await invoke('remote_mkdir', { session: tab.session, path: p }).catch(() => {});
  } finally { setBusy(false); }
  for (const [sub, list] of groups) {
    const items = [];
    for (const f of list) {
      let size = 0;
      try { size = (await invoke('local_list', { path: localParent(f), showHidden: true })).find((x) => x.name === baseName(f))?.size || 0; } catch {}
      items.push({ name: baseName(f), path: f, size, dir: false });
    }
    const r = await transfer(tab, 'local', { dstPath: sub ? sideJoinRel('remote', dir, sub) : dir, items, decide });
    if (r === null) break; // cancelled at the overwrite question
  }
  navigate(tab, 'remote', dir);
}

/** Disk images handed over by the system (double-click in Finder / Explorer, "Open with"). */
async function takeOpenFiles() {
  let paths = [];
  try { paths = await invoke('take_open_files'); } catch {}
  for (const p of paths) await openImageTab(p, { edit: true });
}

function openEntry(tab, side, name) {
  const pane = tab[side];
  if (name === '..') return goUp(tab, side);
  const e = pane.entries.find((x) => x.name === name);
  if (!e) return;
  if (e.dir) return navigate(tab, side, e.drive ? e.name : sideJoin(side, pane.path, e.name));
  // a file: open it in its default app (a remote one through a temporary
  // copy that is uploaded again when saved); F5 / dragging transfers
  if (fsSide(tab, side) && isArchive(name) && !inArchive(tab, side) && !inAmiga(tab, side)) return navigate(tab, side, sideJoin(side, pane.path, name));
  if (fsSide(tab, side) && isDiskImage(name) && !inImage(tab, side) && !inAmiga(tab, side)) {
    const p = sideJoin(side, pane.path, name);
    return side === 'local' && isDiskTab(tab) && !inArchive(tab, side) ? changeDisk(tab, p) : navigate(tab, side, p);
  }
  if (side === 'local') invoke('open_path', { path: sideJoin(side, pane.path, name) }).catch((er) => toast(String(er), 'err'));
  else if (isLocalTab(tab)) invoke('open_path', { path: nativeOf(sideJoin(side, pane.path, name)) }).catch((er) => toast(String(er), 'err'));
  else if (tab.session && isUltimate(tab) && ultRunOp(name)) ultRun(tab, { file: sideJoin(side, pane.path, name) }, name);
  else if (tab.session && agonCanRun(tab, name)) agonRun(tab, sideJoin(side, pane.path, name));
  else if (tab.session) { pane.sel = new Set([name]); pane.cursor = name; paintSelection(tab, side); editRemote(tab); }
}

let drag = null;
let lastClick = null;

function wireBody(tab, side, body) {
  const rowOf = (ev) => ev.target.closest('.frow');
  body.addEventListener('click', (e) => {
    const r = rowOf(e);
    if (!r) { if (!e.ctrlKey && !e.shiftKey) { tab[side].sel.clear(); renderRows(tab, side); renderToolbar(); } return; }
    if (drag?.moved) return;
    const name = r.dataset.name;
    // our own double-click detection: the same row twice within 450 ms
    const now = performance.now();
    const dbl = lastClick && lastClick.body === body && lastClick.name === name && now - lastClick.time < 450
      && Math.hypot(e.clientX - lastClick.x, e.clientY - lastClick.y) < 6 && !e.shiftKey && !e.ctrlKey && !e.metaKey;
    lastClick = dbl ? null : { body, name, time: now, x: e.clientX, y: e.clientY };
    if (dbl) { openEntry(tab, side, name); return; }
    selectRow(tab, side, name, e);
  });
  body.addEventListener('contextmenu', (e) => {
    const r = rowOf(e);
    const pane = tab[side];
    if (r && r.dataset.name !== '..' && !pane.sel.has(r.dataset.name)) selectRow(tab, side, r.dataset.name);
    setFocus(tab, side);
    paneMenu(e, tab, side);
  });
  body.addEventListener('mousedown', (e) => {
    const r = rowOf(e);
    if (e.button !== 0 || !r || r.dataset.name === '..') return;
    drag = { tab, side, x: e.clientX, y: e.clientY, name: r.dataset.name, moved: false, ghost: null, target: null };
  });
}

addEventListener('mousemove', (e) => {
  if (!drag) return;
  if (!drag.moved && Math.hypot(e.clientX - drag.x, e.clientY - drag.y) < 6) return;
  const { tab, side } = drag;
  if (!drag.moved) {
    drag.moved = true;
    const pane = tab[side];
    if (!pane.sel.has(drag.name)) { pane.sel = new Set([drag.name]); pane.anchor = drag.name; renderRows(tab, side); }
    drag.ghost = h('div.drag-ghost', icon(side === 'local' ? 'upload' : 'download'), t('{0} elem', pane.sel.size));
    document.body.append(drag.ghost);
    document.body.classList.add('dragging');
  }
  drag.ghost.style.left = e.clientX + 14 + 'px';
  drag.ghost.style.top = e.clientY + 10 + 'px';
  const el = document.elementFromPoint(e.clientX, e.clientY);
  const paneEl = el?.closest('.fpane');
  document.querySelectorAll('.drop-target').forEach((x) => x.classList.remove('drop-target'));
  drag.target = null;
  if (paneEl && paneEl.dataset.side !== side && tab.session) {
    const row = el.closest('.frow.dir');
    const name = row?.dataset.name;
    (row && name !== '..' ? row : paneEl).classList.add('drop-target');
    drag.target = { folder: row && name !== '..' ? name : null };
  } else if (paneEl && paneEl.dataset.side === side && side === 'remote' && tab.session) {
    // within the remote pane, onto a folder (or ..): a move on the server
    const row = el.closest('.frow.dir');
    const name = row?.dataset.name;
    if (row && !tab.remote.sel.has(name) && (name !== '..' || tab.remote.path !== '/')) {
      row.classList.add('drop-target');
      drag.target = { move: name === '..' ? parentOf(tab.remote.path) || '/' : sideJoin('remote', tab.remote.path, name) };
    }
  }
});

addEventListener('mouseup', () => {
  if (!drag) return;
  const d = drag;
  setTimeout(() => { drag = null; }, 0);
  if (!d.moved) return;
  d.ghost?.remove();
  document.body.classList.remove('dragging');
  document.querySelectorAll('.drop-target').forEach((x) => x.classList.remove('drop-target'));
  if (d.target?.move) {
    const pane = d.tab.remote;
    const items = selectedEntries(d.tab, 'remote').map((e) => ({ name: e.name, dir: e.dir, path: sideJoin('remote', pane.path, e.name) }));
    remoteMove(d.tab, { dir: pane.path, items }, d.target.move);
  } else if (d.target) {
    const other = d.side === 'local' ? 'remote' : 'local';
    const dst = d.target.folder ? sideJoin(other, d.tab[other].path, d.target.folder) : null;
    transfer(d.tab, d.side, { dstPath: dst });
  }
});

function selectedEntries(tab, side) {
  const pane = tab[side];
  return pane.entries.filter((e) => pane.sel.has(e.name) && !e.drive);
}

/** Puts the full paths on the clipboard, one per line (local ones as the system writes them). */
function copyPaths(tab, side, paths) {
  const text = paths.map((p) => (fsSide(tab, side) ? fsPath(side, p) : p)).join('\n');
  navigator.clipboard.writeText(text).then(() => toast(paths.length > 1 ? t('{0} útvonal a vágólapon', paths.length) : t('Útvonal a vágólapon: {0}', text), 'ok'), (er) => toast(String(er), 'err'));
}

function paneMenu(e, tab, side) {
  const pane = tab[side];
  const sel = selectedEntries(tab, side);
  const one = sel.length === 1 ? sel[0] : null;
  const remote = side === 'remote';
  const on = !!tab.session;
  const full = one ? sideJoin(side, pane.path, one.name) : pane.path;
  contextMenu(e, [
    one?.dir ? { label: t('Megnyitás'), icon: 'folder', action: () => openEntry(tab, side, one.name) } : null,
    !remote && one && !one.dir ? { label: t('Megnyitás alapértelmezett programmal'), icon: 'file', action: () => invoke('open_path', { path: full }).catch((er) => toast(er, 'err')) } : null,
    remote && one && !one.dir && agonCanRun(tab, one.name) ? { label: t('Futtatás az Agonon'), icon: 'play', disabled: !on, action: () => agonRun(tab, full) } : null,
    remote && one && !one.dir && agonCanRun(tab, one.name) ? { label: t('Futtatás az Agonon paraméterekkel…'), icon: 'play', disabled: !on, action: async () => {
      const r = await formDlg(t('Futtatás az Agonon'), [{ name: 'args', label: t('Paraméterek'), value: '' }], t('Futtatás'), full);
      if (r) agonRun(tab, full, r.args);
    } } : null,
    remote && one && !one.dir ? { label: t('Szerkesztés (automatikus visszatöltés)'), icon: 'edit', action: () => editRemote(tab) } : null,
    !remote && isDiskTab(tab) && one && !one.dir && isDiskImage(one.name) && !inImage(tab, side) && !inAmiga(tab, side) && !inArchive(tab, side) ? { label: t('Lemez berakása a jobb oldalra'), icon: 'disk', action: () => changeDisk(tab, full) } : null,
    fsSide(tab, side) && one && !one.dir && isDiskImage(one.name) && !inImage(tab, side) && !inAmiga(tab, side) ? { label: !remote && isDiskTab(tab) ? t('Lemezkép megnyitása itt, a bal oldalon') : t('Lemezkép megnyitása'), icon: 'disk', action: () => navigate(tab, side, full) } : null,
    fsSide(tab, side) && one && !one.dir && isCbmImage(one.name) && !inImage(tab, side) && !inAmiga(tab, side) ? { label: t('Könyvtár szerkesztése (PETSCII)…'), icon: 'edit', action: () => editImageFile(tab, fsPath(side, full)) } : null,
    fsSide(tab, side) && one && !one.dir && isDiskImage(one.name) && !inImage(tab, side) && !inAmiga(tab, side) ? { label: t('Megnyitás külön fülön'), icon: 'disk', action: () => openImageTab(fsPath(side, full)) } : null,
    inImage(tab, side) ? { label: t('Könyvtár szerkesztése (PETSCII)…'), icon: 'edit', action: () => editDir(tab, side) } : null,
    inImage(tab, side) ? { label: t('Kilépés a lemezképből'), icon: 'up', action: () => goUp(tab, side) } : null,
    inAmiga(tab, side) ? { label: t('Kilépés a lemezképből'), icon: 'up', action: () => navigate(tab, side, amigaOuter(pane.path)) } : null,
    fsSide(tab, side) && one && isArchive(one.name) && !inArchive(tab, side) && !inAmiga(tab, side) ? { label: t('Tömörített fájl megnyitása'), icon: 'folder', action: () => navigate(tab, side, full) } : null,
    fsSide(tab, side) && one && isArchive(one.name) && !inArchive(tab, side) && !inAmiga(tab, side) ? { label: t('Kicsomagolás mappába: „{0}”', archiveStem(one.name)), icon: 'download', action: () => extractArchive(tab, side, full, false) } : null,
    fsSide(tab, side) && one && isArchive(one.name) && !inArchive(tab, side) && !inAmiga(tab, side) ? { label: t('Kicsomagolás ide'), icon: 'download', action: () => extractArchive(tab, side, full, true) } : null,
    inArchive(tab, side) ? { label: t('Kilépés a tömörített fájlból'), icon: 'up', action: () => navigate(tab, side, archiveOuter(tab[side].path)) } : null,
    remote && tab.site.protocol === 'cbm' ? { label: t('Könyvtár szerkesztése (PETSCII)…'), icon: 'disk', disabled: !on, action: () => editDir(tab) } : null,
    ...ultimateItems(tab, side, one, full),
    sel.length ? { label: t('Tulajdonságok…'), icon: 'info', key: 'Alt+Enter', action: () => infoDlg(tab, side) } : null,
    sel.length ? { label: remote ? t('Letöltés ({0})', sel.length) : t('Feltöltés ({0})', sel.length), icon: remote ? 'download' : 'upload', disabled: !on, key: 'F5', action: () => transfer(tab, side) } : null,
    '-',
    { label: remote ? t('Csak az új fájlok letöltése…') : t('Csak az új fájlok feltöltése…'), icon: 'sync', disabled: !on || (!remote && !pane.path), action: () => syncNewDlg(tab, side) },
    '-',
    sel.length ? { label: t('Kivágás'), icon: 'cut', key: 'Ctrl+X', disabled: remote && !on, action: () => clipSel(tab, side, true) } : null,
    sel.length ? { label: t('Másolás'), icon: 'copy', key: 'Ctrl+C', disabled: remote && !on, action: () => clipSel(tab, side, false) } : null,
    { label: t('Beillesztés'), icon: 'paste', key: 'Ctrl+V', disabled: remote ? !on : !pane.path, action: () => pasteTo(tab, side) },
    '-',
    { label: t('Új mappa…'), icon: 'folderPlus', key: 'F7', disabled: inImage(tab, side) || inArchive(tab, side) || (remote && (!on || tab.site.protocol === 'cbm')), action: () => mkdirDlg(tab, side) },
    ...(!remote && pane.path && !inImage(tab, side) && !inAmiga(tab, side) ? [[t('Új Commodore lemezkép…'), newImageDlg], [t('Új Amiga lemezkép (ADF)…'), newAdfDlg], [t('Új Amiga merevlemez-kép (HDF)…'), newHdfDlg]] : []).map(([label, dlg]) => ({ label, icon: 'disk', action: async () => {
      const f = await dlg(pane.path, localJoin);
      if (f) { await listPane(tab, 'local'); pane.sel = new Set([baseName(f)]); pane.cursor = baseName(f); renderRows(tab, 'local'); }
    } })),
    one ? { label: t('Átnevezés…'), icon: 'rename', key: 'F2', action: () => renameDlg(tab, side) } : null,
    sel.length ? { label: t('Törlés ({0})', sel.length), icon: 'trash', key: 'Del', danger: true, action: () => deleteSel(tab, side) } : null,
    '-',
    tab.compare ? { label: t('Eltérők kijelölése'), icon: 'compare', action: () => selectDifferent(tab, side) } : null,
    { label: t('Összes kijelölése'), key: 'Ctrl+A', action: () => { pane.sel = new Set(visibleEntries(pane).map((x) => x.name)); renderRows(tab, side); renderToolbar(); } },
    remote && one && isServer(tab.site.protocol) ? { label: t('URL másolása'), icon: 'link', action: () => navigator.clipboard.writeText(siteUrl(tab.site, full)) } : null,
    { label: sel.length > 1 ? t('Útvonalak másolása ({0})', sel.length) : sel.length ? t('Útvonal másolása') : t('A mappa útvonalának másolása'), icon: 'copy', disabled: !pane.path && !sel.length,
      action: () => copyPaths(tab, side, sel.length ? sel.map((x) => sideJoin(side, pane.path, x.name)) : [pane.path]) },
    fsSide(tab, side) && pane.path ? { label: t('Megjelenítés a Fájlkezelőben'), icon: 'folder', action: () => invoke('reveal_path', { path: fsPath(side, full) }).catch((er) => toast(er, 'err')) } : null,
    { label: t('Frissítés'), icon: 'refresh', key: 'Ctrl+R', action: () => listPane(tab, side) },
    '-',
    ...VIEWS.map(([v, ic, label]) => ({ label: label() + (pane.view === v ? '  ✓' : ''), icon: ic, action: () => setView(tab, side, v) })),
    '-',
    ...sortItems(tab, side),
  ]);
}

// ───────────────────────── Commodore Ultimate ─────────────────────────

const isUltimate = (tab) => tab?.site.protocol === 'ultimate';
const ULT_DISK = /\.(d64|g64|d71|g71|d81)$/i;
/** What a file can do on the Ultimate: [pattern, REST op, label, icon]. */
const ULT_RUN = [
  [/\.prg$/i, 'run_prg', () => t('Futtatás a C64-en'), 'play'],
  [/\.prg$/i, 'load_prg', () => t('Betöltés a C64-be (RUN nélkül)'), 'download'],
  [/\.crt$/i, 'run_crt', () => t('Cartridge indítása'), 'chip'],
  [/\.sid$/i, 'sidplay', () => t('SID lejátszása'), 'music'],
  [/\.mod$/i, 'modplay', () => t('MOD lejátszása'), 'music'],
];

/** How a file runs on the Ultimate: PRG, CRT, or a disk image (mount + LOAD + RUN). */
const ultRunOp = (name) => (/\.prg$/i.test(name) ? 'run_prg' : /\.crt$/i.test(name) ? 'run_crt' : ULT_DISK.test(name) ? 'run_disk' : null);

/** Runs a PRG, CRT or disk image (double-click on the Ultimate's files, or the menu). */
async function ultRun(tab, src, name) {
  const op = ultRunOp(name);
  if (op !== 'run_disk') return ultCall(tab, { op, ...src }, t('Elküldve az Ultimate-nek: {0}', name));
  // mount, reset, LOAD"*",8,1, RUN: it can take minutes, so no busy overlay
  toast(t('{0}: csatolás, LOAD"*", majd RUN…', name), 'info');
  try {
    const r = await invoke('ultimate', { site: tab.site, req: { op, ...src } });
    toast(r.dma ? t('{0} fut ({1} meghajtó, {2}); nem jött READY, ezért az első programja ({3}) DMA-val indult.', name, r.drive.toUpperCase(), r.bus, r.dma)
      : r.run ? t('{0} fut ({1} meghajtó, {2}).', name, r.drive.toUpperCase(), r.bus) : t('{0} betöltve ({1} meghajtó, {2}); a RUN-t nem gépeltem be, mert nem jött READY (a program magától indult, vagy még tölt).', name, r.drive.toUpperCase(), r.bus), 'ok');
  } catch (e) {
    toast(t('Ultimate: {0}', friendly(e)), 'err');
  }
  await ultStatus(tab);
}

/** Product, firmware and the drives, for the menu; quietly empty when the REST API is off. */
async function ultStatus(tab) {
  try { tab.ult = await invoke('ultimate', { site: tab.site, req: { op: 'status' } }); } catch { tab.ult = null; }
}

/** Drives A and B: {id, bus, enabled, type, image}; the usual 8 and 9 when the status is not known. */
function ultDrives(tab) {
  const list = Array.isArray(tab.ult?.drives) ? tab.ult.drives : [];
  return ['a', 'b'].map((id, i) => {
    const d = list.map((x) => x[id]).find(Boolean) || {};
    return { id, bus: d.bus_id ?? 8 + i, enabled: d.enabled ?? true, type: d.type || '', image: d.image_file ? (d.image_path || '') + d.image_file : '' };
  });
}

async function ultCall(tab, req, done) {
  try {
    await busy(() => invoke('ultimate', { site: tab.site, req }));
    if (done) toast(done, 'ok');
  } catch (e) {
    toast(t('Ultimate: {0}', friendly(e)), 'err');
  }
  if (req.op === 'mount' || req.op.startsWith('drive_')) await ultStatus(tab);
}

/** Mounts an image; a drive switched off is switched on first. */
async function ultMount(tab, d, src, name) {
  if (!d.enabled) {
    try { await invoke('ultimate', { site: tab.site, req: { op: 'drive_on', drive: d.id } }); } catch (e) { toast(t('Ultimate: {0}', friendly(e)), 'err'); return; }
  }
  await ultCall(tab, { op: 'mount', drive: d.id, ...src }, t('{0} csatolva: {1} meghajtó ({2})', name, d.id.toUpperCase(), d.bus));
}

/** The Ultimate's part of the file menu: running and mounting what is selected, reset, drives. */
function ultimateItems(tab, side, one, full) {
  if (!isUltimate(tab) || !tab.session) return [];
  const remote = side === 'remote';
  // on the left only plain local files: they are sent in the request, not uploaded
  const file = one && !one.dir && (remote || (!inImage(tab, side) && !inAmiga(tab, side) && !inArchive(tab, side))) ? one : null;
  const src = file ? (remote ? { file: full } : { local: fsPath(side, full) }) : null;
  const via = remote ? '' : t(' (közvetlenül)');
  const items = [];
  if (file) {
    if (ULT_DISK.test(file.name)) items.push({ label: t('Futtatás a C64-en (csatolás, LOAD, RUN)') + via, icon: 'play', action: () => ultRun(tab, src, file.name) });
    for (const [re, op, label, ic] of ULT_RUN) {
      if (re.test(file.name)) items.push({ label: label() + via, icon: ic, action: () => ultCall(tab, { op, ...src }, t('Elküldve az Ultimate-nek: {0}', file.name)) });
    }
    if (ULT_DISK.test(file.name)) {
      for (const d of ultDrives(tab)) {
        items.push({ label: t('Csatolás: {0} meghajtó ({1}){2}', d.id.toUpperCase(), d.bus, d.enabled ? '' : t(' – bekapcsolja')) + via, icon: 'disk', action: () => ultMount(tab, d, src, file.name) });
      }
    }
  }
  if (remote) {
    for (const d of ultDrives(tab).filter((x) => x.image)) {
      items.push({ label: t('Lemez kivétele: {0} meghajtó ({1})', d.id.toUpperCase(), baseName(d.image)), icon: 'up', action: () => ultCall(tab, { op: 'drive_remove', drive: d.id }, t('Lemez kivéve: {0} meghajtó', d.id.toUpperCase())) });
    }
    items.push(
      { label: t('C64 reset'), icon: 'refresh', action: () => ultCall(tab, { op: 'reset' }, t('C64 reset')) },
      { label: t('Ultimate menü (be / ki)'), icon: 'chip', action: () => ultCall(tab, { op: 'menu_button' }) },
      { label: t('Ultimate újraindítása'), icon: 'power', action: () => ultCall(tab, { op: 'reboot' }, t('Az Ultimate újraindul')) },
    );
  }
  if (!items.length) return [];
  const i = tab.ult?.info;
  return ['-', { header: i ? `${i.product || 'Ultimate'} · firmware ${i.firmware_version || '?'}` : 'Commodore Ultimate' }, ...items, '-'];
}

function siteUrl(site, path) {
  const scheme = site.protocol === 'sftp' ? 'sftp' : site.protocol === 'smb' ? 'smb' : site.protocol.startsWith('ftps') ? 'ftps' : 'ftp';
  return `${scheme}://${site.user ? encodeURIComponent(site.user) + '@' : ''}${site.host}${site.port ? ':' + site.port : ''}${path.startsWith('/') ? '' : '/'}${path.split('/').map(encodeURIComponent).join('/')}`;
}

function selectDifferent(tab, side) {
  const pane = tab[side];
  pane.sel = new Set(pane.entries.filter((e) => ['only', 'newer', 'diff'].includes(compareMark(tab, side, e))).map((e) => e.name));
  renderRows(tab, side); renderToolbar();
}

/** Tiles per row in the icon views (1 in the details view). */
function gridColumns(tab, side) {
  const pane = tab[side];
  if (pane.view === 'details') return 1;
  const tiles = pane.el?.querySelectorAll('.fp-body .frow.tile:not(.up)') || [];
  if (tiles.length < 2) return 1;
  const top = tiles[0].offsetTop;
  let n = 0;
  for (const el of tiles) { if (el.offsetTop !== top) break; n++; }
  return Math.max(1, n);
}

function moveCursor(tab, side, e, delta) {
  const pane = tab[side];
  const order = rowsOrder(tab, side);
  let i = order.indexOf(pane.cursor);
  i = i < 0 ? 0 : Math.max(0, Math.min(order.length - 1, i + delta));
  const name = order[i];
  if (e.shiftKey) { pane.sel.add(name); pane.cursor = name; paintSelection(tab, side); renderToolbar(); }
  else selectRow(tab, side, name);
}

// keyboard: Total Commander style
document.addEventListener('keydown', (e) => {
  if (document.querySelector('.overlay')) return;
  const tab = cur();
  const inField = e.target.closest('input,textarea,select');
  const mod = e.ctrlKey || e.metaKey;
  if (mod && (e.key === '+' || e.key === '=')) { e.preventDefault(); return stepZoom(1); }
  if (mod && e.key === '-') { e.preventDefault(); return stepZoom(-1); }
  if (mod && e.key === '0') { e.preventDefault(); return stepZoom(0); }
  if (mod && e.key.toLowerCase() === 's' && !inField) { e.preventDefault(); return siteManager(); }
  if (mod && e.key.toLowerCase() === 'q') { e.preventDefault(); return quickConnect(); }
  if (mod && e.key.toLowerCase() === 'w' && tab) { e.preventDefault(); return closeTab(S.active); }
  if (mod && e.key === 'Tab' && S.tabs.length > 1) { e.preventDefault(); return activate((S.active + (e.shiftKey ? S.tabs.length - 1 : 1)) % S.tabs.length); }
  if (!tab || inField) return;
  const side = tab.focus;
  const pane = tab[side];
  const order = rowsOrder(tab, side);
  const hasUp = sideParent(side, pane.path) != null && !pane.filter;
  if (mod && e.key.toLowerCase() === 'r') { e.preventDefault(); listPane(tab, 'local'); listPane(tab, 'remote'); return; }
  if (mod && e.key.toLowerCase() === 'c') { e.preventDefault(); clipSel(tab, side, false); return; }
  if (mod && e.key.toLowerCase() === 'x') { e.preventDefault(); clipSel(tab, side, true); return; }
  if (mod && e.key.toLowerCase() === 'v') { e.preventDefault(); pasteTo(tab, side); return; }
  if (mod && e.key.toLowerCase() === 'a') { e.preventDefault(); pane.sel = new Set(order); renderRows(tab, side); renderToolbar(); return; }
  switch (e.key) {
    case 'Tab': e.preventDefault(); setFocus(tab, side === 'local' ? 'remote' : 'local'); return;
    case 'Escape': if (S.clip?.cut) { e.preventDefault(); S.clip = null; repaintRows(); } return;
    case 'Backspace': e.preventDefault(); goUp(tab, side); return;
    case 'ArrowLeft': case 'ArrowRight':
      if (e.altKey && e.key === 'ArrowLeft') { e.preventDefault(); goBack(tab, side); return; }
      if (pane.view === 'details' || e.altKey || !order.length) return;
      e.preventDefault();
      moveCursor(tab, side, e, e.key === 'ArrowRight' ? 1 : -1);
      return;
    case 'Enter': e.preventDefault(); if (e.altKey) { infoDlg(tab, side); return; } if (pane.cursor) openEntry(tab, side, pane.cursor); else if (hasUp) goUp(tab, side); return;
    case 'Delete': e.preventDefault(); deleteSel(tab, side); return;
    case 'F2': e.preventDefault(); renameDlg(tab, side); return;
    case 'F5': e.preventDefault(); if (tab.session) transfer(tab, side); return;
    case 'F7': e.preventDefault(); mkdirDlg(tab, side); return;
    case ' ': case 'Insert': {
      e.preventDefault();
      if (!pane.cursor) return;
      if (pane.sel.has(pane.cursor)) pane.sel.delete(pane.cursor); else pane.sel.add(pane.cursor);
      const i = order.indexOf(pane.cursor);
      if (i < order.length - 1) pane.cursor = order[i + 1];
      renderRows(tab, side); renderToolbar();
      return;
    }
    case 'ArrowDown': case 'ArrowUp': case 'Home': case 'End': case 'PageDown': case 'PageUp': {
      e.preventDefault();
      if (!order.length) return;
      let i = order.indexOf(pane.cursor);
      const cols = gridColumns(tab, side);
      const step = e.key.startsWith('Page') ? (cols > 1 ? cols * 4 : 15) : cols;
      if (e.key === 'ArrowDown' || e.key === 'PageDown') i = i < 0 ? 0 : Math.min(order.length - 1, i + step);
      else if (e.key === 'ArrowUp' || e.key === 'PageUp') i = Math.max(0, i - step);
      else if (e.key === 'Home') i = 0; else i = order.length - 1;
      const name = order[i];
      if (e.shiftKey) { pane.sel.add(name); pane.cursor = name; renderRows(tab, side); renderToolbar(); }
      else selectRow(tab, side, name);
      return;
    }
    default:
      // typing jumps to the first matching name
      if (e.key.length === 1 && !mod && !e.altKey) {
        const k = e.key.toLowerCase();
        const name = order.find((n) => n.toLowerCase().startsWith(k));
        if (name) selectRow(tab, side, name);
      }
  }
});

addEventListener('wheel', (e) => { if (e.ctrlKey) { e.preventDefault(); stepZoom(e.deltaY < 0 ? 1 : -1); } }, { passive: false });
document.addEventListener('contextmenu', (e) => { if (!e.defaultPrevented && !editMenu(e)) e.preventDefault(); });

// ───────────────────────── file operations ─────────────────────────

async function mkdirDlg(tab, side) {
  if (!tab || (side === 'remote' && !tab.session)) return;
  const pane = tab[side];
  if (side === 'local' && !pane.path) return;
  const v = await formDlg(t('Új mappa'), [{ name: 'name', label: t('Mappa neve'), placeholder: t('új mappa') }], t('Létrehozás'));
  const name = v?.name?.trim();
  if (!name) return;
  const path = sideJoin(side, pane.path, name);
  try {
    await busy(() => (side === 'local' ? invoke('local_mkdir', { path }) : invoke('remote_mkdir', { session: tab.session, path })));
    pane.sel = new Set([name]); pane.cursor = name;
    await listPane(tab, side);
  } catch (e) { toast(friendly(e), 'err'); }
}

async function renameDlg(tab, side) {
  const sel = selectedEntries(tab, side);
  if (sel.length !== 1) return;
  const e = sel[0];
  const pane = tab[side];
  const v = await formDlg(t('Átnevezés'), [{ name: 'name', label: t('Új név'), value: e.name }], t('Átnevezés'));
  const name = v?.name?.trim();
  if (!name || name === e.name) return;
  const from = sideJoin(side, pane.path, e.name), to = sideJoin(side, pane.path, name);
  try {
    await busy(() => (side === 'local' ? invoke('local_rename', { from, to }) : invoke('remote_rename', { session: tab.session, from, to, dir: e.dir })));
    pane.sel = new Set([name]); pane.cursor = name;
    await listPane(tab, side);
  } catch (er) { toast(friendly(er), 'err'); }
}

async function deleteSel(tab, side) {
  const sel = selectedEntries(tab, side);
  if (!sel.length || (side === 'remote' && !tab.session)) return;
  const pane = tab[side];
  if (S.settings.confirm_delete !== false) {
    const names = sel.slice(0, 8).map((e) => (e.dir ? '📁 ' : '') + e.name).join('\n') + (sel.length > 8 ? `\n… (+${sel.length - 8})` : '');
    const where = side === 'local' ? t('a helyi gépről') : t('a szerverről ({0})', tab.site.name || tab.site.host);
    if (!(await confirmDlg(t('Törlés'), t('Biztosan törlöd {0}? A mappák a teljes tartalmukkal törlődnek, és ez nem vonható vissza.\n\n{1}', where, names), t('Törlés'), true))) return;
  }
  setBusy(true);
  let errors = 0;
  for (const e of sel) {
    const path = sideJoin(side, pane.path, e.name);
    try {
      if (side === 'local') await invoke('local_remove', { path });
      else await invoke('remote_remove', { session: tab.session, path, dir: e.dir });
    } catch (er) {
      errors++;
      // NFS "silly rename": a file deleted while open somewhere; the server removes it itself once closed
      toast(/^\.nfs[0-9a-f]+$/i.test(e.name) ? t('{0}: ez egy ideiglenes NFS-fájl. A szerver akkor hozza létre, ha egy fájlt nyitott állapotban töröltek vagy felülírtak, és csak akkor engedi törölni, amikor a fájlt használó folyamat (pl. a webszerver) bezárta. Általában magától eltűnik; ha napok múlva is megvan, a tárhelyszolgáltató tudja törölni.', e.name)
        : `${e.name}: ${friendly(er)}`, 'err', /^\.nfs/i.test(e.name) ? 15000 : undefined);
    }
  }
  setBusy(false);
  if (!errors) toast(t('{0} elem törölve', sel.length), 'ok');
  pane.sel.clear();
  await listPane(tab, side);
}

// ───────────────────────── transfers ─────────────────────────

/**
 * Queues the selected items of `fromSide` for transfer to the other side
 * (or to `dstPath`). Folders are walked; target folders are created first.
 * `items`: optional [{name, dir, size, mtime, path}] instead of the selection.
 */
async function transfer(tab, fromSide, { dstPath = null, items = null, decide = null } = {}) {
  if (!tab?.session) return;
  const toSide = fromSide === 'local' ? 'remote' : 'local';
  const src = tab[fromSide], dst = tab[toSide];
  const dstDir = dstPath ?? dst.path;
  if (toSide === 'local' && !dstDir) { toast(t('Válassz egy helyi mappát a letöltéshez.'), 'err'); return; }
  const list = items || selectedEntries(tab, fromSide).map((e) => ({ ...e, path: sideJoin(fromSide, src.path, e.name) }));
  if (!list.length) return;
  const up = fromSide === 'local';
  const policy = S.settings.overwrite || 'ask';
  // what exists at the target: the visible listing, or a fresh one for another folder
  let dstEntries = dst.entries;
  if (dstPath) {
    try { dstEntries = await invoke(toSide === 'local' ? 'local_list' : 'remote_list', toSide === 'local' ? { path: dstDir, showHidden: true } : { session: tab.session, path: dstDir }); }
    catch { dstEntries = []; }
  }
  const jobs = [], conflicts = [];
  setBusy(true);
  try {
    for (const it of list) {
      const target = sideJoin(toSide, dstDir, it.name);
      if (!it.dir) {
        const job = mkJob(tab, up, it.path, target, it.name, it.size);
        job.item = it.path;
        const ex = dstEntries.find((x) => x.name === it.name && !x.dir);
        if (ex) conflicts.push({ job, src: it, dst: ex });
        jobs.push(job);
        continue;
      }
      const walked = await invoke(up ? 'local_walk' : 'remote_walk', up ? { path: it.path } : { session: tab.session, path: it.path });
      // existing files under the target folder (for the overwrite question)
      let existing = new Map();
      if (policy !== 'overwrite' && dstEntries.some((x) => x.name === it.name && x.dir)) {
        try {
          const w = await invoke(up ? 'remote_walk' : 'local_walk', up ? { session: tab.session, path: target } : { path: target });
          existing = new Map(w.filter((x) => !x.dir).map((x) => [x.rel, x]));
        } catch { /* unreadable: treat as empty */ }
      }
      // create the folders before the files arrive (errors = already exists)
      const dirs = [{ rel: '' }, ...walked.filter((x) => x.dir)].map((d) => (d.rel ? sideJoinRel(toSide, target, d.rel) : target));
      if (!up) await invoke('local_mkdirs', { paths: dirs });
      else for (const p of dirs) {
        await invoke('remote_mkdir', { session: tab.session, path: p }).catch(() => {});
      }
      for (const f of walked.filter((x) => !x.dir)) {
        const job = mkJob(tab, up, sideJoinRel(fromSide, it.path, f.rel), sideJoinRel(toSide, target, f.rel), `${it.name}/${f.rel}`, f.size);
        job.item = it.path;
        const ex = existing.get(f.rel);
        if (ex) conflicts.push({ job, src: f, dst: ex });
        jobs.push(job);
      }
    }
  } catch (e) {
    toast(friendly(e), 'err');
    return;
  } finally { setBusy(false); }
  if (up && isAgon(tab)) return agonBatch(tab, jobs);

  let skip = new Set();
  if (conflicts.length && policy !== 'overwrite') {
    // `decide` carries one answer over several transfers of one batch (GitStar uploads)
    let choice = policy === 'ask' && decide?.choice ? decide.choice : policy;
    if (choice === 'ask') {
      const names = conflicts.slice(0, 6).map((c) => c.job.name).join('\n') + (conflicts.length > 6 ? `\n… (+${conflicts.length - 6})` : '');
      choice = await modal({
        title: t('A fájl már létezik'),
        body: h('div.desc', t('{0} fájl már létezik a célhelyen:\n\n{1}', conflicts.length, names)),
        buttons: [
          { label: t('Mégse'), value: null },
          { label: t('Kihagyás'), value: 'skip' },
          { label: t('Csak az újabbak'), value: 'newer' },
          { label: t('Mindet felülírja, többé ne kérdezzen'), value: 'always' },
          { label: t('Felülírás'), value: 'overwrite', primary: true },
        ],
      });
      if (!choice) return null;
      if (choice === 'always') {
        choice = 'overwrite';
        S.settings.overwrite = 'overwrite';
        saveSettings();
        toast(t('A létező fájlokat ezután kérdés nélkül felülírja. Visszaállítás: Beállítások → Ha a célfájl már létezik.'));
      }
      if (decide) decide.choice = choice;
    }
    if (choice === 'skip') skip = new Set(conflicts.map((c) => c.job));
    if (choice === 'newer') skip = new Set(conflicts.filter((c) => !((c.src.mtime || 0) > (c.dst.mtime || 0) + 1 || (c.src.size !== c.dst.size && !c.dst.mtime))).map((c) => c.job));
  }
  const add = jobs.filter((j) => !skip.has(j));
  const skipped = jobs.filter((j) => skip.has(j));
  if (!add.length) { toast(t('Nincs mit átvinni (minden fájl kihagyva).')); listPane(tab, toSide); return { jobs: add, skipped }; }
  const queued = inBatches(tab, fromSide, add);
  S.queue.push(...queued);
  renderQueue();
  renderToolbar();
  if (jobs.length > 1) refreshLater(tab, toSide); // the new folders
  pump();
  return { jobs: queued, skipped };
}

/**
 * Files out of an Amiga disk image go in batches: a hard disk can hold hundreds
 * of thousands of small ones, too many for a job (and a row) each.
 */
function inBatches(tab, fromSide, jobs) {
  const amiga = fsSide(tab, fromSide) ? inAmiga(tab, fromSide) : tab.site.protocol === 'adf';
  if (!amiga || !fsSide(tab, fromSide === 'local' ? 'remote' : 'local') || jobs.length < 2) return jobs;
  const out = [];
  let part = [], size = 0;
  const close = () => {
    if (!part.length) return;
    if (part.length === 1) out.push(part[0]);
    else {
      const job = mkJob(tab, part[0].dir === 'up', '', '', t('{0} és még {1} fájl', part[0].name, part.length - 1), size);
      Object.assign(job, { local: part[0].local, remote: part[0].remote, count: part.length, items: new Set(part.map((j) => j.item)) });
      job.files = part.map((j) => ({ local: j.local, remote: j.remote, size: j.size, name: j.name }));
      out.push(job);
    }
    part = []; size = 0;
  };
  for (const j of jobs) {
    if (part.length >= 1000 || (part.length && size + j.size > 128 * 1024 * 1024)) close();
    part.push(j); size += j.size;
  }
  close();
  return out;
}

/** Runs a job of `inBatches`; what failed stays in it, for "Retry failed". */
async function runBatch(tab, job) {
  const failed = await invoke('transfer_batch', { session: tab.session, id: job.id, direction: job.dir, files: job.files.map(({ local, remote }) => ({ local, remote })), size: job.size });
  if (!failed.length) { job.files = null; return; }
  const first = job.files[failed[0].index].name;
  job.files = failed.map((f) => job.files[f.index]);
  job.count = failed.length;
  job.size = job.files.reduce((n, f) => n + f.size, 0);
  job.done = 0;
  throw t('{0} fájl nem sikerült. Az első: {1}: {2}', failed.length, first, friendly(failed[0].error));
}
const filesOf = (jobs) => jobs.reduce((n, j) => n + (j.count || 1), 0);

/**
 * Files to an Agon go as one YMODEM batch (one job): the receiver on the Agon
 * takes a whole batch, then quits. Nothing is asked about existing files: the
 * Agon cannot be listed, the receiver overwrites them.
 */
function agonBatch(tab, jobs) {
  if (!jobs.length) return { jobs: [], skipped: [] };
  const size = jobs.reduce((n, j) => n + (j.size || 0), 0);
  const name = jobs.length === 1 ? jobs[0].name : t('{0} fájl egy kötegben', jobs.length);
  const job = mkJob(tab, true, jobs[0].local, jobs[0].remote, name, size);
  job.batch = jobs.map((j) => ({ local: j.local, remote: j.remote }));
  S.queue.push(job);
  renderQueue();
  renderToolbar();
  pump();
  if (!tab.site.agon_console) toast(t('Indítsd el a fogadót az Agonon a célmappában: {0}', tab.site.agon_receiver || 'recv'));
  return { jobs: [job], skipped: [] };
}

function mkJob(tab, up, srcPath, dstPath, name, size) {
  const job = {
    id: uid(), tabId: tab.id, dir: up ? 'up' : 'down',
    local: up ? srcPath : dstPath, remote: up ? dstPath : srcPath,
    name, size: size || 0, done: 0, status: 'queued', error: null, speed: 0, started: 0, last: null, el: null,
  };
  // resolved when the job ends (done, failed or stopped)
  job.finished = new Promise((r) => { job.fin = r; });
  return job;
}

function pump() {
  const max = Math.max(1, Math.min(8, S.settings.parallel || 2));
  for (const tab of S.tabs) {
    if (!tab.session) continue;
    let running = S.queue.filter((j) => j.tabId === tab.id && j.status === 'running').length;
    for (const j of S.queue) {
      if (running >= (isAgon(tab) || isNext(tab) ? 1 : max)) break; // one serial line, one Next
      if (j.tabId === tab.id && j.status === 'queued') { running++; runJob(tab, j); }
    }
  }
  renderTabs();
}

const refreshAfter = new Map(), refreshTook = new Map();
/** Shows the files that have arrived so far, at most about once a second. */
function refreshLater(tab, side) {
  const k = tab.id + side;
  if (refreshAfter.has(k)) return; // not put off by the next file, or it would only come at the end
  const last = refreshTook.get(k) || 0;
  refreshAfter.set(k, setTimeout(async () => {
    const start = Date.now();
    refreshAfter.delete(k);
    if (S.tabs.includes(tab)) await listPane(tab, side, { quiet: true });
    refreshTook.set(k, Date.now() - start);
  }, Math.min(15000, Math.max(fsSide(tab, side) ? 1000 : 2000, last * 5)))); // a slow server is asked less often
}

async function runJob(tab, job) {
  job.status = 'running';
  job.started = Date.now();
  job.last = { t: job.started, done: 0 };
  updateJobRow(job);
  setBusy(true); // the bar under the toolbar runs while files are moving
  try {
    if (job.batch) await invoke('agon_send', { session: tab.session, id: job.id, files: job.batch });
    else if (job.files) await runBatch(tab, job);
    else await invoke('transfer', { session: tab.session, id: job.id, direction: job.dir, local: job.local, remote: job.remote, size: job.size });
    job.status = 'done';
    job.done = Math.max(job.done, job.size);
  } catch (e) {
    job.status = String(e) === 'CANCELLED' ? 'cancelled' : 'error';
    job.error = friendly(e);
  } finally { setBusy(false); }
  job.speed = job.status === 'done' ? (job.size / Math.max(0.001, (Date.now() - job.started) / 1000)) : 0;
  updateJobRow(job);
  renderQueueHead();
  job.fin();
  refreshLater(tab, job.dir === 'up' ? 'remote' : 'local');
  const left = S.queue.some((j) => j.tabId === tab.id && (j.status === 'queued' || j.status === 'running'));
  if (!left) {
    const batch = S.queue.filter((j) => j.tabId === tab.id && j.finishedShown !== true && (j.status === 'done' || j.status === 'error'));
    batch.forEach((j) => (j.finishedShown = true));
    const errs = filesOf(batch.filter((j) => j.status === 'error'));
    if (filesOf(batch) > 1 || errs) toast(errs ? t('Átvitel kész, {0} hibával.', errs) : t('{0} fájl átvitele kész.', filesOf(batch)), errs ? 'err' : 'ok');
  }
  renderToolbar();
  pump();
}

function cancelJob(job) {
  if (job.status === 'queued') { job.status = 'cancelled'; updateJobRow(job); renderQueueHead(); job.fin(); }
  else if (job.status === 'running') invoke('cancel_transfer', { id: job.id });
}

listen('xfer', (ev) => {
  const { id, done, total } = ev.payload;
  const job = S.queue.find((j) => j.id === id);
  if (!job) return;
  job.done = done;
  if (total) job.size = total;
  const now = Date.now();
  if (job.last && now - job.last.t >= 500) {
    const inst = ((done - job.last.done) * 1000) / (now - job.last.t);
    job.speed = job.speed ? job.speed * 0.6 + inst * 0.4 : inst;
    job.last = { t: now, done };
  }
  updateJobRow(job);
  renderQueueHeadSoon();
  if (job.files) { const tab = S.tabs.find((x) => x.id === job.tabId); if (tab) refreshLater(tab, job.dir === 'up' ? 'remote' : 'local'); }
});

// OS files dropped on the window: upload when dropped on the remote side
/** Uploads files / folders given by their local paths (drop, paste). */
async function uploadPaths(tab, paths, folder = null) {
  if (!tab.session) { toast(t('Nincs kapcsolat.'), 'err'); return; }
  const items = [];
  for (const p of paths) {
    const st = await invoke('local_stat', { path: p });
    if (st.exists) items.push({ name: p.replace(/[\\/]+$/, '').split(/[\\/]/).pop(), dir: st.dir, size: st.size, mtime: st.mtime, path: p });
  }
  if (items.length) transfer(tab, 'local', { items, dstPath: folder });
}

// ───────────────────────── Agon ─────────────────────────

/** The remote pane of an Agon without console mode: nothing sent yet, and how to get the folder view. */
function agonEmpty(tab) {
  return h('div.empty.small.agon-empty', icon('chip'),
    h('div', t('Konzol mód nélkül az Agon csak fogad: a mappái innen nem láthatók.')),
    h('div', t('Húzz ide fájlokat, vagy jelöld ki őket a bal oldalon és nyomd meg az F5-öt: egy kötegben mennek el. Itt az ebben a munkamenetben küldött fájlok látszanak.')),
    h('div', t('Küldés előtt indítsd el az Agonon a célmappában: {0}', tab.site.agon_receiver || 'recv')),
    h('div.note', icon('info'), t('Mappanézethez (listázás, mappa létrehozása, átnevezés, törlés): írd be az Agonon: VDU 23 0 254 1 (vagy tedd az autoexec.txt-be, MOS 3-on: SET Console 1), majd kapcsold be a „Konzol mód” lehetőséget az oldal beállításaiban, és kapcsolódj újra.')),
    h('div.row', h('button.btn', { on: { click: () => agonConsole(tab) } }, icon('console'), t('Konzol')),
      S.sites.some((x) => x.id === tab.site.id) ? h('button.btn', { on: { click: () => siteManager(tab.site.id) } }, icon('settings'), t('Oldal beállításai')) : null));
}

/** What the Agon prints (console mode, boot messages), and a command line to type on it. */
/** Starts a .bin on the Agon (in its folder) and shows its output in the Console window. */
async function agonRun(tab, path, args = '') {
  if (!tab?.session) return;
  try {
    await invoke('agon_run', { session: tab.session, path, args });
  } catch (e) { toast(friendly(e), 'err'); return; }
  if (!agonConsoleOpen) agonConsole(tab);
}

let agonConsoleOpen = false;

async function agonConsole(tab) {
  if (!tab?.session || agonConsoleOpen) return;
  agonConsoleOpen = true;
  try { await agonConsoleDlg(tab); } finally { agonConsoleOpen = false; }
}

async function agonConsoleDlg(tab) {
  const MAX = 64 * 1024;
  const pre = h('pre.agon-log');
  const add = (text) => {
    const end = pre.scrollTop + pre.clientHeight >= pre.scrollHeight - 4;
    let v = pre.textContent + text;
    if (v.length > MAX) v = v.slice(v.length - MAX / 2);
    pre.textContent = v;
    if (end) pre.scrollTop = pre.scrollHeight;
  };
  try { add(await invoke('agon_console', { session: tab.session })); } catch (e) { add(friendly(e)); }
  const session = tab.session;
  const unlisten = await listen('agon-log', (ev) => { if (ev.payload.session === session) add(ev.payload.text); });
  const on = !!tab.site.agon_console;
  const line = h('input.inp', { spellcheck: 'false', disabled: !on || null, placeholder: on ? t('Parancs az Agonnak, pl. dir vagy cd /bin (Enter)') : t('Konzol mód nélkül nem lehet gépelni') });
  const send = async () => {
    const v = line.value;
    line.value = '';
    try { await invoke('agon_type', { session, line: v }); } catch (e) { toast(friendly(e), 'err'); }
  };
  line.addEventListener('keydown', (e) => { if (e.key === 'Enter') { e.preventDefault(); e.stopPropagation(); send(); } });
  // in the command line, Escape goes to the Agon (window capture: before the dialog's own
  // key handling); Ctrl-C too, when the line is empty
  const onKey = (e) => {
    if (e.target !== line) return;
    if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); key('escape'); }
    else if (e.key === 'c' && e.ctrlKey && !line.value) { e.preventDefault(); e.stopPropagation(); key('ctrl-c'); }
  };
  window.addEventListener('keydown', onKey, true);
  const key = async (k) => { try { await invoke('agon_key', { session, key: k }); } catch (er) { toast(friendly(er), 'err'); } };
  const reset = async () => {
    if (!(await confirmDlg(t('Az Agon újraindítása'), t('Újraindítod az Agont? A futó program leáll, az Agon újra lefuttatja az autoexec.txt-t.'), t('Újraindítás'), true))) return;
    resetBtn.disabled = true;
    try {
      await invoke('agon_reset', { session });
      toast(t('Az Agon újraindult.'), 'ok');
      if (tab.session === session) listPane(tab, 'remote');
    } catch (er) { toast(friendly(er), 'err'); } finally { resetBtn.disabled = false; }
  };
  const resetBtn = h('button.btn', { type: 'button', title: t('Az egész Agon újraindítása (eZ80 és VDP) az USB-kábelen át'), on: { click: reset } }, icon('refresh'), t('Újraindítás'));
  const install = async () => {
    kitBtn.disabled = true;
    try {
      await invoke('agon_install_kit', { session });
      toast(t('A recv.bin és a sendhex.bin az Agon /bin mappájában van.'), 'ok');
      if (tab.session === session) listPane(tab, 'remote');
    } catch (er) { toast(friendly(er), 'err', 12000); } finally { kitBtn.disabled = false; }
  };
  const kitBtn = h('button.btn', { type: 'button', disabled: !on || null, title: t('A FileStar Agon-programjai (recv.bin, sendhex.bin) a /bin mappába, az USB-kábelen át'), on: { click: install } }, icon('upload'), t('recv és sendhex feltöltése'));
  await modal({
    title: t('Agon konzol – {0}', tab.site.name || 'Agon'),
    wide: true,
    body: h('div.agon-console', pre,
      h('div.row', line, h('button.btn', { type: 'button', disabled: !on || null, on: { click: send } }, t('Küldés'))),
      h('div.row',
        h('button.btn', { type: 'button', disabled: !on || null, title: t('Escape: leállítja a legtöbb MOS parancsot, a BASIC-et és sok programot'), on: { click: () => key('escape') } }, 'Esc'),
        h('button.btn', { type: 'button', disabled: !on || null, title: t('Ctrl-C (amelyik program figyeli)'), on: { click: () => key('ctrl-c') } }, 'Ctrl-C'),
        kitBtn, resetBtn),
      h('div.note', icon('info'), on
        ? t('A gépelt sor billentyűleütésként jut az Agonra (a VDP konzol módjában), az Agon szövege ide jön vissza. Átvitel közben ne gépelj. Csak karakterek jutnak át: a billentyűzet-mátrixot olvasó játékok (pl. az LZ80N key() függvénye) innen nem irányíthatók.')
        : t('Az Agon szövegét csak konzol módban küldi a VDP (VDU 23,0,254,1 vagy SET Console 1), és a gépeléshez az oldal beállításaiban is be kell kapcsolni.'))),
    buttons: [{ label: t('Bezárás'), value: null }],
    onOpen: () => { pre.scrollTop = pre.scrollHeight; },
  });
  window.removeEventListener('keydown', onKey, true);
  unlisten();
}

// ───────────────────────── file info ─────────────────────────

/** Right click → Properties (Alt+Enter): details of the selected files, folder sizes, image preview. */
async function infoDlg(tab, side) {
  const pane = tab[side];
  const sel = selectedEntries(tab, side);
  if (!sel.length) return;
  const remote = side === 'remote';
  const one = sel.length === 1 ? sel[0] : null;
  const full = one ? sideJoin(side, pane.path, one.name) : pane.path;
  const row = (k, v, cls = '') => [h('span.k', k), h('span.v' + cls, { title: String(v ?? '') }, v ?? '–')];
  const sizeOf = (n) => (n == null ? '–' : `${fmtSize(n)}${n >= 1024 ? ` (${n.toLocaleString()} ${t('bájt')})` : ''}`);
  const dirs = sel.filter((e) => e.dir);
  const files = sel.filter((e) => !e.dir);
  // folders: everything in them is counted in the background
  const total = h('span.v', dirs.length ? t('Számolás…') : sizeOf(files.reduce((s, e) => s + (e.size || 0), 0)));
  const contents = h('span.v', '–');
  const where = remote ? `${PROTOS[tab.site.protocol]?.label || ''} · ${tab.site.user ? tab.site.user + '@' : ''}${tab.site.host || tab.site.s3_bucket || tab.site.onedrive_account || tab.site.gdrive_account || tab.site.sd_image || ''}` : t('Helyi gép');
  const ext = one && !one.dir && one.name.includes('.') ? one.name.split('.').pop().toUpperCase() : '';
  const kind = one ? (one.drive ? t('Meghajtó') : one.dir ? t('Mappa') : ext ? t('{0} fájl', ext) : t('Fájl')) : t('{0} mappa, {1} fájl', dirs.length, files.length);
  const preview = one && !one.dir && IMG_EXT.test(one.name) ? h('img.info-img', { alt: '' }) : null;
  const info = h('div.about-info.file-info',
    ...(one ? row(t('Név'), one.name) : row(t('Kijelölve'), t('{0} elem', sel.length))),
    ...row(t('Típus'), kind),
    ...row(t('Hely'), one ? sideParent(side, full) ?? pane.path : pane.path),
    ...row(t('Kapcsolat'), where),
    h('span.k', t('Méret')), total,
    ...(dirs.length ? [h('span.k', t('Tartalom')), contents] : []),
    ...(one?.mtime ? row(t('Módosítva'), `${fmtDate(one.mtime, true)}`) : []),
    ...(one?.perms ? row(t('Jogosultságok'), one.perms, '.mono') : []),
    ...(one?.link ? row(t('Hivatkozás'), t('Szimbolikus link')) : []),
    ...(remote && one && isServer(tab.site.protocol) ? row('URL', siteUrl(tab.site, full)) : []),
  );
  if (dirs.length) {
    (async () => {
      let size = files.reduce((s, e) => s + (e.size || 0), 0), nf = files.length, nd = 0;
      try {
        for (const d of dirs) {
          const p = sideJoin(side, pane.path, d.name);
          const w = await invoke(remote ? 'remote_walk' : 'local_walk', remote ? { session: tab.session, path: p } : { path: p });
          for (const x of w) { if (x.dir) nd++; else { nf++; size += x.size || 0; } }
        }
        total.textContent = sizeOf(size);
        contents.textContent = t('{0} fájl, {1} mappa', nf, nd);
      } catch (er) { total.textContent = friendly(er); }
    })();
  }
  if (preview) {
    const big = 360;
    (async () => {
      try {
        preview.src = remote
          ? await invoke('remote_thumb', { session: tab.session, server: tab.site.id, path: full, fileSize: one.size || 0, mtime: one.mtime || 0, size: big })
          : await invoke('local_thumb', { path: full, size: big });
        preview.onload = () => { if (preview.naturalWidth) preview.title = `${preview.naturalWidth} × ${preview.naturalHeight}`; };
      } catch { preview.remove(); }
    })();
  }
  const head = h('div.info-head', icon(one ? (one.drive ? 'drive' : one.dir ? 'folder' : IMG_EXT.test(one.name) ? 'image' : fileIcon(one.name)) : 'copy'),
    h('b', one ? one.name : t('{0} elem', sel.length)));
  const buttons = [
    { label: t('Útvonal másolása'), value: () => { navigator.clipboard.writeText(fsSide(tab, side) ? fsPath(side, full) : full); return null; } },
    fsSide(tab, side) && pane.path ? { label: t('Megjelenítés a Fájlkezelőben'), value: () => { invoke('reveal_path', { path: fsPath(side, full) }).catch((er) => toast(er, 'err')); return null; } } : null,
    { label: t('Bezárás'), value: null, primary: true },
  ].filter(Boolean);
  await modal({ title: t('Tulajdonságok'), body: h('div', head, preview, info), buttons });
}

// ───────────────────────── copy only the new files ─────────────────────────

/**
 * The folder shown on the active side is compared with the folder on the other side
 * (with subfolders); files missing on the target (and, if asked, newer at the source)
 * are listed with a tick box each, and the ticked ones are queued.
 */
async function syncNewDlg(tab, fromSide) {
  if (!tab?.session) { toast(t('Nincs kapcsolat.'), 'err'); return; }
  const toSide = fromSide === 'local' ? 'remote' : 'local';
  const srcDir = tab[fromSide].path, dstDir = tab[toSide].path;
  if (!srcDir || !dstDir) { toast(t('Válassz egy helyi mappát.'), 'err'); return; }
  const walk = (side, path) => invoke(side === 'local' ? 'local_walk' : 'remote_walk', side === 'local' ? { path } : { session: tab.session, path });
  let src, dst;
  setBusy(true);
  try {
    src = await walk(fromSide, srcDir);
    dst = await walk(toSide, dstDir).catch(() => []);
  } catch (e) { toast(friendly(e), 'err'); return; } finally { setBusy(false); }
  if (!S.settings.show_hidden) src = src.filter((x) => !x.rel.split('/').some((p) => p.startsWith('.')));
  const have = new Map(dst.map((x) => [x.rel.toLowerCase(), x]));

  // the two options are kept for next time (subfolders on, newer off at first)
  const subs = h('input', { type: 'checkbox', checked: uiGet('fs.syncSubs') !== '0' });
  const newer = h('input', { type: 'checkbox', checked: uiGet('fs.syncNewer') === '1' });
  const sum = h('div.sync-sum');
  const all = h('input', { type: 'checkbox' });
  const allRow = h('label.chk.sync-all', all, ' ', t('Mind'));
  const list = h('div.sync-list');
  const MAX_ROWS = 2000;
  // found: the listed rows (kind: dir = folder missing on the target, new, upd);
  // plan: what the ticked rows copy — files, and the folders to create
  let found = [], plan = { files: [], dirs: [] };
  const skip = new Set(); // rel paths unticked by the user (kept when the options change)
  const offered = new Set(); // 'chg' rows already listed once (unticked the first time only)
  const boxes = new Map(); // rel → tick box of the rows shown
  const under = (dir, rel) => rel.startsWith(dir + '/');
  // what is ticked: the summary, the "all" box and the plan
  const recount = () => {
    const ticked = found.filter((p) => !skip.has(p.f.rel));
    const files = ticked.filter((p) => p.kind !== 'dir');
    const dirs = new Set(ticked.filter((p) => p.kind === 'dir').map((p) => p.f.rel));
    // without subfolders a new folder is listed alone, and comes with everything in it
    if (!subs.checked) {
      for (const d of [...dirs]) {
        for (const f of src) if (under(d, f.rel)) { if (f.dir) dirs.add(f.rel); else files.push({ f, kind: 'new' }); }
      }
    }
    for (const p of files) { const parts = p.f.rel.split('/'); for (let i = 1; i < parts.length; i++) dirs.add(parts.slice(0, i).join('/')); }
    plan = { files, dirs: [...dirs].filter((d) => !have.has(d.toLowerCase())).sort() };
    const bytes = files.reduce((a, p) => a + (p.f.size || 0), 0);
    const nNew = files.filter((p) => p.kind === 'new').length;
    const nDirs = plan.dirs.length;
    sum.textContent = !found.length ? t('Nincs új fájl: a cél naprakész.')
      : files.length || nDirs ? [files.length ? t('{0} fájl ({1}) kerül át: {2} új, {3} módosult.', files.length, fmtSize(bytes), nNew, files.length - nNew) : '',
        nDirs ? t('{0} új mappa.', nDirs) : ''].filter(Boolean).join(' ')
        : t('Nincs kijelölt fájl.');
    all.checked = ticked.length === found.length;
    all.indeterminate = ticked.length > 0 && ticked.length < found.length;
  };
  const tick = (rel, on) => { if (on) skip.delete(rel); else skip.add(rel); };
  const update = () => {
    found = [];
    for (const f of src) {
      if (!subs.checked && f.rel.includes('/')) continue;
      const d = have.get(f.rel.toLowerCase());
      if (f.dir) { if (!d) found.push({ f, kind: 'dir' }); continue; }
      if (!d) found.push({ f, kind: 'new' });
      else if (newer.checked && !d.dir && (f.mtime || 0) > (d.mtime || 0) + 1) found.push({ f, kind: 'upd' });
      // a different size with an older (or equal) date: changed on one side, but the
      // dates cannot tell which; listed unticked, the user decides
      else if (newer.checked && !d.dir && f.size !== d.size) {
        if (!offered.has(f.rel)) { offered.add(f.rel); skip.add(f.rel); }
        found.push({ f, kind: 'chg' });
      }
    }
    boxes.clear();
    list.replaceChildren(...found.slice(0, MAX_ROWS).map((p) => {
      const rel = p.f.rel;
      const cb = h('input', { type: 'checkbox', checked: !skip.has(rel) });
      boxes.set(rel, cb);
      cb.addEventListener('change', () => {
        tick(rel, cb.checked);
        // a folder ticks or clears what is listed inside it
        if (p.kind === 'dir') for (const q of found) if (under(rel, q.f.rel)) { tick(q.f.rel, cb.checked); const b = boxes.get(q.f.rel); if (b) b.checked = cb.checked; }
        recount();
      });
      return h('label.' + (p.kind === 'dir' ? 'new.dir' : p.kind),
        p.kind === 'chg' ? { title: t('Eltérő méret, de nem újabb a célnál: lehet, hogy a célon lévő a frissebb.') } : {},
        cb, ({ upd: ' ↑ ', chg: ' ≠ ' }[p.kind] || ' + ') + rel + (p.kind === 'dir' ? '/' : ''));
    }), ...(found.length > MAX_ROWS ? [h('div', `… (+${found.length - MAX_ROWS})`)] : []));
    list.style.display = allRow.style.display = found.length ? '' : 'none';
    recount();
  };
  all.addEventListener('change', () => {
    for (const p of found) tick(p.f.rel, all.checked);
    for (const cb of boxes.values()) cb.checked = all.checked;
    recount();
  });
  subs.addEventListener('change', () => { uiSet('fs.syncSubs', subs.checked ? '1' : '0'); update(); });
  newer.addEventListener('change', () => { uiSet('fs.syncNewer', newer.checked ? '1' : '0'); update(); });
  update();
  const where = (side, path) => (side === 'local' ? path : `${tab.site.name || tab.site.host}: ${path}`);
  const ok = await modal({
    title: t('Csak az új fájlok másolása'),
    wide: true,
    body: h('div.sync-dlg',
      h('div.sync-route', h('span.k', t('Innen')), h('span.v', { title: srcDir }, where(fromSide, srcDir)),
        h('span.k', t('Ide')), h('span.v', { title: dstDir }, where(toSide, dstDir))),
      h('div.sync-opts',
        h('label.chk', subs, ' ', t('Az almappákkal együtt')),
        h('label.chk', newer, ' ', t('A megváltozott fájlok is: újabb vagy eltérő méretű (felülírja a célon lévőt)'))),
      sum, allRow, list),
    buttons: [{ label: t('Mégse'), value: null }, { label: fromSide === 'local' ? t('Feltöltés') : t('Letöltés'), value: true, primary: true }],
  });
  if (!ok || !(plan.files.length || plan.dirs.length)) return;
  // folders first, then the files into the queue
  const up = fromSide === 'local';
  setBusy(true);
  try {
    for (const d of plan.dirs) {
      const path = sideJoinRel(toSide, dstDir, d);
      await (up ? invoke('remote_mkdir', { session: tab.session, path }) : invoke('local_mkdir', { path })).catch(() => {});
    }
  } finally { setBusy(false); }
  if (!plan.files.length) { toast(t('{0} új mappa.', plan.dirs.length), 'ok'); listPane(tab, toSide); return; }
  const jobs = inBatches(tab, fromSide, plan.files.map((p) => mkJob(tab, up, sideJoinRel(fromSide, srcDir, p.f.rel), sideJoinRel(toSide, dstDir, p.f.rel), p.f.rel, p.f.size)));
  S.queue.push(...jobs);
  renderQueue();
  renderToolbar();
  pump();
  toast(t('{0} fájl a sorban.', filesOf(jobs)), 'ok');
}

// ───────────────────────── AI ─────────────────────────

/**
 * The AI panel (as in GitStar / DiffStar / NoteStar). run(question, history) -> {text, truncated};
 * presets: quick requests; actions(answer) -> buttons under each answer.
 */
function aiPanel(title, run, presets = [], actions = () => []) {
  closeAiPanel();
  if (!aiOn()) { toast(t('Az AI funkciók ki vannak kapcsolva (Beállítások → AI).'), 'err'); return null; }
  if (!aiKey()) {
    toast(t('Az AI funkciókhoz add meg az API kulcsot (vagy válaszd a Claude Code CLI-t) a Beállításokban.'), 'err');
    settingsDlg('ai');
    return null;
  }
  const history = [];
  const body = h('div.ai-body');
  const input = h('textarea.inp.ai-ask', { rows: 2, placeholder: t('Kérdezz a két mappáról… (Enter: küldés, Shift+Enter: új sor)') });
  const send = h('button.btn.sm.ai', { on: { click: () => ask(input.value.trim()) } }, icon('sparkle'), t('Küldés'));
  let busyNow = false;
  let stopped = false;
  const stopBtn = h('button.btn.sm', { style: { display: 'none' }, on: { click: () => stop() } }, icon('stop'), t('Leállítás'));
  // the request is dropped in the backend; its answer (or error) is not shown
  const stop = () => { if (!busyNow) return; stopped = true; aiStop(); };
  const ask = async (q) => {
    if (busyNow) return;
    busyNow = true;
    stopped = false;
    send.style.display = 'none';
    stopBtn.style.display = '';
    if (q) body.append(h('div.ai-q', q));
    input.value = '';
    const wait = h('div.ai-thinking', icon('sparkle', 'spin'), t('Az AI dolgozik…'));
    body.append(wait);
    wait.scrollIntoView({ block: 'end' });
    try {
      await aiStopping;
      const res = await run(q || null, history.slice());
      if (stopped) { wait.replaceWith(h('div.ai-q', t('Leállítva.'))); return; }
      wait.remove();
      history.push({ q: q || '', a: res.text });
      const out = h('div.ai-ans', { html: markdown(res.text) });
      // links open in the browser; the window itself must never navigate
      out.addEventListener('click', (e) => {
        const a = e.target.closest('a[href]');
        if (!a) return;
        e.preventDefault();
        if (/^(https?|mailto):/i.test(a.getAttribute('href'))) invoke('open_url', { url: a.getAttribute('href') }).catch((err) => toast(String(err), 'err'));
      });
      const acts = actions(res.text).filter(Boolean);
      body.append(out, acts.length ? h('div.ai-acts', acts.map((a) => h('button.btn.sm' + (a.primary ? '.primary' : ''), { on: { click: () => a.fn() } }, a.icon ? icon(a.icon) : null, a.label))) : null);
      if (res.truncated) body.append(h('div.ai-q', t('Megjegyzés: a jelentés túl nagy volt, csak az eleje került elemzésre.')));
      out.scrollIntoView({ block: 'start' });
    } catch (e) {
      wait.replaceWith(stopped ? h('div.ai-q', t('Leállítva.')) : h('div', { style: { color: 'var(--danger)' } }, friendly(e)));
    } finally { busyNow = false; send.style.display = ''; stopBtn.style.display = 'none'; input.focus(); }
  };
  input.addEventListener('keydown', (e) => {
    if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); ask(input.value.trim()); }
    if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); if (busyNow) stop(); else panel.remove(); }
  });
  const panel = h('div.ai-panel',
    h('div.pane-h', h('span.spark', icon('sparkle')), title, h('span.sub', ` · ${aiModel() || aiProviderName()}`), h('span.grow'),
      h('button.icon-btn', { title: t('Szöveg másolása'), on: { click: () => navigator.clipboard.writeText(body.innerText).then(() => toast(t('Vágólapra másolva'), 'ok', 1500)) } }, icon('copy')),
      h('button.icon-btn', { title: t('Bezárás (Esc)'), on: { click: () => { stop(); panel.remove(); } } }, icon('close'))),
    body,
    h('div.ai-foot',
      presets.length ? h('div.ai-presets', presets.map((p) => h('button.btn.sm', { on: { click: () => ask(p) } }, p))) : null,
      h('div.ai-askrow', input, send, stopBtn)));
  document.body.append(panel);
  panel.stopAi = stop;
  return { ask, input };
}

/**
 * Both folders walked with subfolders and compared file by file; the report (names, sizes,
 * dates, result — no file contents) goes to the AI. A folder that exists on one side only is
 * listed once, with what is in it.
 */
async function folderReport(tab) {
  const walk = (side, path) => invoke(side === 'local' ? 'local_walk' : 'remote_walk', side === 'local' ? { path } : { session: tab.session, path });
  const L = tab.local.path, R = tab.remote.path;
  let loc, rem;
  setBusy(true);
  try {
    [loc, rem] = await Promise.all([walk('local', L), walk('remote', R).catch(() => [])]);
  } finally { setBusy(false); }
  const hidden = (x) => x.rel.split('/').some((p) => p.startsWith('.'));
  if (!S.settings.show_hidden) { loc = loc.filter((x) => !hidden(x)); rem = rem.filter((x) => !hidden(x)); }
  const key = (rel) => rel.toLowerCase();
  const lm = new Map(loc.map((x) => [key(x.rel), x])), rm = new Map(rem.map((x) => [key(x.rel), x]));
  const TOL = 60; // seconds: FTP listings often have minute precision
  const cat = { onlyLocal: [], onlyRemote: [], newerLocal: [], newerRemote: [], sizeDiff: [], same: 0 };
  // a whole folder missing on the other side: listed once with its contents counted
  const lonely = (x, other) => { const parts = x.rel.split('/'); for (let i = 1; i < parts.length; i++) if (!other.has(key(parts.slice(0, i).join('/')))) return true; return false; };
  const folderInfo = (list, rel) => { const pre = key(rel) + '/'; const inside = list.filter((y) => !y.dir && key(y.rel).startsWith(pre)); return { n: inside.length, size: inside.reduce((a, y) => a + (y.size || 0), 0) }; };
  for (const x of loc) {
    const o = rm.get(key(x.rel));
    if (!o) { if (!lonely(x, rm)) cat.onlyLocal.push(x); continue; }
    if (x.dir || o.dir) continue;
    const dt = (x.mtime || 0) - (o.mtime || 0);
    if (dt > TOL) cat.newerLocal.push([x, o]);
    else if (dt < -TOL) cat.newerRemote.push([x, o]);
    else if (x.size !== o.size) cat.sizeDiff.push([x, o]);
    else cat.same++;
  }
  for (const x of rem) if (!lm.has(key(x.rel)) && !lonely(x, lm)) cat.onlyRemote.push(x);
  const d = (m) => (m ? new Date(m * 1000).toISOString().slice(0, 16).replace('T', ' ') : '?');
  const sz = (n) => `${n} B`;
  const totals = (list) => { const f = list.filter((x) => !x.dir); return `${f.length} files, ${list.length - f.length} folders, ${f.reduce((a, x) => a + (x.size || 0), 0)} bytes`; };
  const MAX = 400;
  const lines = [
    `Local folder: ${L}`,
    `Server: ${tab.site.name || tab.site.host} (${PROTOS[tab.site.protocol]?.label || tab.site.protocol}), folder ${R}`,
    `Compared with subfolders. Hidden (dot) files ${S.settings.show_hidden ? 'included' : 'left out'}. Times are UTC; dates within ${TOL} s count as equal.`,
    `Local: ${totals(loc)}. Server: ${totals(rem)}.`,
    `Result: ${cat.onlyLocal.length} only local, ${cat.onlyRemote.length} only on the server, ${cat.newerLocal.length} newer locally, ${cat.newerRemote.length} newer on the server, ${cat.sizeDiff.length} different size with the same date, ${cat.same} the same.`,
  ];
  const section = (title, list, fmt) => {
    lines.push('', `## ${title} (${list.length})`);
    for (const x of list.slice(0, MAX)) lines.push(fmt(x));
    if (list.length > MAX) lines.push(`… list cut: ${list.length - MAX} more`);
  };
  const one = (list) => (x) => { if (!x.dir) return `${x.rel} | ${sz(x.size || 0)} | ${d(x.mtime)}`; const f = folderInfo(list, x.rel); return `${x.rel}/ (folder: ${f.n} files, ${f.size} bytes)`; };
  const two = ([a, b]) => `${a.rel} | local ${sz(a.size || 0)} ${d(a.mtime)} | server ${sz(b.size || 0)} ${d(b.mtime)}`;
  section('Only on the local side', cat.onlyLocal, one(loc));
  section('Only on the server', cat.onlyRemote, one(rem));
  section('Newer on the local side', cat.newerLocal, two);
  section('Newer on the server', cat.newerRemote, two);
  section('Different size, same date', cat.sizeDiff, two);
  return { text: lines.join('\n'), cat };
}

async function aiFolder(tab) {
  if (!tab?.session) { toast(t('Nincs kapcsolat.'), 'err'); return; }
  if (!aiOn() || !aiKey()) { aiPanel('', async () => ({})); return; } // shows why and opens Settings
  let rep;
  try { rep = await folderReport(tab); } catch (e) { toast(friendly(e), 'err'); return; }
  const c = rep.cat;
  const presets = [
    t('Mit kell feltöltenem?'),
    t('Mit kell letöltenem?'),
    t('Van kockázatos vagy felesleges fájl a szerveren?'),
    t('Melyik oldal a frissebb?'),
    t('Foglald össze röviden'),
  ];
  const panel = aiPanel(t('AI elemzés – {0}', tab.site.name || tab.site.host),
    (q, history) => invoke('ai_folder', { report: rep.text, question: q, history }), presets,
    () => [
      c.onlyLocal.length || c.newerLocal.length ? { label: t('Csak újak feltöltése…'), icon: 'upload', fn: () => syncNewDlg(tab, 'local') } : null,
      c.onlyRemote.length || c.newerRemote.length ? { label: t('Csak újak letöltése…'), icon: 'download', fn: () => syncNewDlg(tab, 'remote') } : null,
      { label: t('Eltérők kiemelése'), icon: 'compare', fn: () => { tab.compare = true; renderAll(); } },
    ]);
  if (panel) panel.ask(null);
}

// ───────────────────────── cut / copy / paste ─────────────────────────
// Ctrl+C / Ctrl+X keep the selection in S.clip (local files also go on the system
// clipboard, so Explorer / Finder can paste them). Ctrl+V:
//   same side       → copy / move (on the server: rename; copy goes through a temp folder)
//   other side      → upload / download through the queue (cut: the source is removed after)
//   another server  → download to a temp folder, then upload
// Files copied in Explorer / Finder after that win over our own clipboard.

const normPath = (p) => String(p).replace(/[\\/]+$/, '').toLowerCase();
const parentOf = (p) => String(p).replace(/[\\/]+$/, '').replace(/[\\/][^\\/]*$/, '');
const samePaths = (a, b) => a.length === b.length && a.every((p, i) => normPath(p) === normPath(b[i]));

function isCut(tab, side, e) {
  const c = S.clip;
  return !!c?.cut && c.side === side && (side === 'local' || c.tabId === tab.id) && normPath(c.dir) === normPath(tab[side].path) && c.names.has(e.name);
}

function repaintRows() {
  const tab = cur();
  if (tab) { renderRows(tab, 'local'); renderRows(tab, 'remote'); }
}

/** Panes (in every tab) that show `dir` are listed again. */
function refreshDir(side, dir, tabId = null) {
  for (const tab of S.tabs) if ((side === 'local' || tab.id === tabId) && normPath(tab[side].path) === normPath(dir)) listPane(tab, side);
}

async function clipSel(tab, side, cut) {
  const pane = tab[side];
  const sel = selectedEntries(tab, side);
  if (!sel.length || (side === 'remote' && !tab.session)) return;
  const items = sel.map((e) => ({ name: e.name, dir: e.dir, size: e.size, mtime: e.mtime, path: sideJoin(side, pane.path, e.name) }));
  S.clip = { cut, side, tabId: tab.id, session: tab.session, dir: pane.path, items, names: new Set(items.map((i) => i.name)) };
  try {
    if (side === 'local') await invoke('clipboard_set_files', { paths: items.map((i) => i.path) });
    else await navigator.clipboard.writeText(items.map((i) => i.path).join('\n'));
  } catch { /* our own clipboard still works */ }
  // what the system clipboard holds now: other files there later mean a copy in Explorer / Finder
  try { S.clip.os = await invoke('clipboard_files'); } catch { S.clip.os = []; }
  repaintRows();
  toast(cut ? t('{0} elem kivágva – Ctrl+V a beillesztéshez', items.length) : t('{0} elem másolva – Ctrl+V a beillesztéshez', items.length));
}

async function pasteTo(tab, side) {
  const pane = tab[side];
  if (side === 'remote' && !tab.session) { toast(t('Nincs kapcsolat.'), 'err'); return; }
  if (side === 'local' && !pane.path) { toast(t('Válassz egy helyi mappát.'), 'err'); return; }
  let osFiles = [];
  try { osFiles = await invoke('clipboard_files'); } catch { /* no files */ }
  const c = S.clip;
  // ours, unless other files were copied in Explorer / Finder since
  if (c && (!osFiles.length || samePaths(osFiles, c.os || []))) return pasteClip(tab, side, c);
  if (!osFiles.length) { toast(t('A vágólapon nincsenek fájlok.')); return; }
  const items = await localItems(osFiles);
  if (side === 'remote') transfer(tab, 'local', { items, dstPath: pane.path });
  else localPaste(tab, items, false);
}

async function localItems(paths) {
  const items = [];
  for (const p of paths) {
    const st = await invoke('local_stat', { path: p });
    if (st.exists) items.push({ name: p.replace(/[\\/]+$/, '').split(/[\\/]/).pop(), dir: st.dir, size: st.size, mtime: st.mtime, path: p });
  }
  return items;
}

/** "name - copy.txt", "name - copy (2).txt"… a name not in `taken` (lower-case names). */
function copyName(name, dir, taken) {
  const dot = dir ? -1 : name.lastIndexOf('.');
  const base = dot > 0 ? name.slice(0, dot) : name, ext = dot > 0 ? name.slice(dot) : '';
  for (let n = 1; ; n++) {
    const cand = `${base} - ${t('másolat')}${n > 1 ? ` (${n})` : ''}${ext}`;
    if (!taken.has(cand.toLowerCase())) { taken.add(cand.toLowerCase()); return cand; }
  }
}

/** Waits for the queued jobs; returns the items whose every file arrived. */
async function arrived(res, items) {
  if (!res) return [];
  await Promise.all(res.jobs.map((j) => j.finished));
  return items.filter((it) => !res.skipped.some((j) => j.item === it.path) && res.jobs.every((j) => !(j.items ? j.items.has(it.path) : j.item === it.path) || j.status === 'done'));
}

async function pasteClip(tab, side, c) {
  if (c.side === 'local' && side === 'local') return localPaste(tab, c.items, c.cut);
  const srcTab = c.side === 'local' ? tab : S.tabs.find((x) => x.id === c.tabId);
  if (!srcTab?.session) { toast(t('A forrás kapcsolat már nincs meg; jelöld ki és másold újra a fájlokat.'), 'err'); return; }
  if (c.side === 'remote' && side === 'remote') return srcTab === tab && c.cut ? remoteMove(tab, c) : remoteCopy(srcTab, tab, c);
  if (c.cut) { S.clip = null; repaintRows(); }
  // between the two sides: through the queue
  const res = c.side === 'local' ? await transfer(tab, 'local', { items: c.items, dstPath: tab.remote.path })
    : await transfer(srcTab, 'remote', { items: c.items, dstPath: tab.local.path });
  const ok = await arrived(res, c.items);
  listPane(tab, side);
  if (c.cut) await removeSources(c, srcTab, ok);
}

/** After a cut: the sources that arrived are removed. */
async function removeSources(c, srcTab, ok) {
  for (const it of ok) {
    try {
      if (c.side === 'local') await invoke('local_remove', { path: it.path });
      else await invoke('remote_remove', { session: srcTab.session, path: it.path, dir: it.dir });
    } catch (er) { toast(`${it.name}: ${friendly(er)}`, 'err'); }
  }
  if (ok.length < c.items.length) toast(t('{0} elem nem került át, ezek a helyükön maradtak.', c.items.length - ok.length), 'err');
  refreshDir(c.side, c.dir, srcTab.id);
}

async function localPaste(tab, items, cut) {
  const dstDir = tab.local.path;
  const taken = new Set((await invoke('local_list', { path: dstDir, showHidden: true }).catch(() => [])).map((e) => e.name.toLowerCase()));
  const plan = [];
  for (const it of items) {
    const sameDir = normPath(parentOf(it.path)) === normPath(dstDir);
    if (sameDir && cut) continue; // moved onto itself: nothing to do
    if (it.dir && (normPath(dstDir) + '/').replace(/\\/g, '/').startsWith((normPath(it.path) + '/').replace(/\\/g, '/'))) {
      toast(t('Egy mappa nem másolható önmagába'), 'err');
      continue;
    }
    plan.push({ it, name: sameDir ? copyName(it.name, it.dir, taken) : it.name, exists: !sameDir && taken.has(it.name.toLowerCase()) });
  }
  const clash = plan.filter((p) => p.exists);
  if (clash.length) {
    const names = clash.slice(0, 6).map((p) => (p.it.dir ? '📁 ' : '') + p.name).join('\n') + (clash.length > 6 ? `\n… (+${clash.length - 6})` : '');
    const choice = await modal({
      title: t('A fájl már létezik'),
      body: h('div.desc', t('{0} elem már létezik a célmappában:\n\n{1}', clash.length, names)),
      buttons: [{ label: t('Mégse'), value: null }, { label: t('Kihagyás'), value: 'skip' }, { label: t('Felülírás'), value: 'overwrite', primary: true }],
    });
    if (!choice) return;
    if (choice === 'skip') plan.splice(0, plan.length, ...plan.filter((p) => !p.exists));
  }
  if (cut) { S.clip = null; repaintRows(); }
  if (!plan.length) return;
  setBusy(true);
  const done = [];
  for (const p of plan) {
    try {
      await invoke(cut ? 'local_move' : 'local_copy', { from: p.it.path, to: sideJoin('local', dstDir, p.name) });
      done.push(p.name);
    } catch (er) { toast(`${p.it.name}: ${friendly(er)}`, 'err'); }
  }
  setBusy(false);
  if (done.length) toast(cut ? t('{0} elem áthelyezve', done.length) : t('{0} elem beillesztve', done.length), 'ok');
  tab.local.sel = new Set(done);
  if (done.length) tab.local.cursor = done[0];
  refreshDir('local', dstDir);
  if (cut) for (const d of new Set(plan.map((p) => parentOf(p.it.path)))) refreshDir('local', d);
}

/** Cut and paste on the same server: a rename. */
async function remoteMove(tab, c, dstDir = tab.remote.path) {
  if (S.clip === c) S.clip = null;
  if (normPath(c.dir) === normPath(dstDir)) { repaintRows(); return; }
  setBusy(true);
  const done = [];
  for (const it of c.items) {
    if (it.dir && (dstDir + '/').startsWith(it.path.replace(/\/+$/, '') + '/')) { toast(t('Egy mappa nem helyezhető át önmagába.'), 'err'); continue; }
    try {
      await invoke('remote_rename', { session: tab.session, from: it.path, to: sideJoin('remote', dstDir, it.name), dir: it.dir });
      done.push(it.name);
    } catch (er) { toast(`${it.name}: ${friendly(er)}`, 'err'); }
  }
  setBusy(false);
  if (done.length) toast(t('{0} elem áthelyezve', done.length), 'ok');
  tab.remote.sel = new Set(done);
  await listPane(tab, 'remote');
}

/** Copy on a server, or from one server to another: through a temporary local folder. */
async function remoteCopy(srcTab, dstTab, c) {
  if (srcTab === dstTab && isAgon(srcTab) && !c.cut && c.items.every((it) => !it.dir)) return agonCopy(srcTab, c);
  if (c.cut) { S.clip = null; repaintRows(); }
  const tmp = await invoke('temp_dir');
  const got = await arrived(await transfer(srcTab, 'remote', { items: c.items, dstPath: tmp }), c.items);
  if (!got.length) { invoke('local_remove', { path: tmp }).catch(() => {}); return; }
  const dstDir = dstTab.remote.path;
  const sameDir = srcTab === dstTab && normPath(c.dir) === normPath(dstDir);
  const taken = new Set(dstTab.remote.entries.map((e) => e.name.toLowerCase()));
  const items = got.map((it) => ({ ...it, src: it, name: sameDir ? copyName(it.name, it.dir, taken) : it.name, path: sideJoin('local', tmp, it.name) }));
  const sent = await arrived(await transfer(dstTab, 'local', { items, dstPath: dstDir }), items);
  invoke('local_remove', { path: tmp }).catch(() => {});
  listPane(dstTab, 'remote');
  if (c.cut) await removeSources(c, srcTab, sent.map((i) => i.src));
}

/** Copy on the same Agon: MOS copy, nothing passes through this computer. */
async function agonCopy(tab, c) {
  const dstDir = tab.remote.path;
  const sameDir = normPath(c.dir) === normPath(dstDir);
  const taken = new Set(tab.remote.entries.map((e) => e.name.toLowerCase()));
  setBusy(true);
  const done = [];
  for (const it of c.items) {
    // (MOS takes only ASCII without spaces in a name: name_copy.bin, name_copy2.bin…)
    let name = it.name;
    if (sameDir) {
      const dot = it.name.lastIndexOf('.');
      const base = dot > 0 ? it.name.slice(0, dot) : it.name, ext = dot > 0 ? it.name.slice(dot) : '';
      for (let n = 1; ; n++) { name = `${base}_copy${n > 1 ? n : ''}${ext}`; if (!taken.has(name.toLowerCase())) break; }
      taken.add(name.toLowerCase());
    }
    try {
      await invoke('agon_copy', { session: tab.session, from: it.path, to: sideJoin('remote', dstDir, name) });
      done.push(name);
    } catch (er) { toast(`${it.name}: ${friendly(er)}`, 'err'); }
  }
  setBusy(false);
  if (done.length) toast(t('{0} elem beillesztve', done.length), 'ok');
  tab.remote.sel = new Set(done);
  await listPane(tab, 'remote');
}

listen('tauri://drag-drop', async (ev) => {
  const tab = cur();
  const { paths, position } = ev.payload || {};
  if (!tab || !paths?.length) return;
  const el = document.elementFromPoint(position.x / devicePixelRatio, position.y / devicePixelRatio);
  if (!el?.closest('.fpane.remote')) { toast(t('Fájlok feltöltéséhez a jobb oldali (távoli) panelre húzd őket.')); return; }
  const row = el.closest('.frow.dir');
  const folder = row && row.dataset.name !== '..' ? sideJoin('remote', tab.remote.path, row.dataset.name) : null;
  uploadPaths(tab, paths, folder);
});

// ───────────────────────── queue panel ─────────────────────────

function renderQueue() {
  const el = document.getElementById('queue');
  const split = document.getElementById('queue-split');
  el.style.display = split.style.display = S.queueOpen ? '' : 'none';
  if (!S.queueOpen) return;
  const body = h('div.q-body');
  const shown = S.queue.slice(-400);
  for (const j of shown) { j.el = null; body.append(jobRow(j)); }
  if (!shown.length) body.append(h('div.empty.small', t('Nincs átvitel. Húzz fájlokat az egyik panelről a másikra, vagy nyomd meg az F5-öt.')));
  el.replaceChildren(h('div.q-head'), body);
  renderQueueHead();
}

let headTimer = null;
function renderQueueHeadSoon() { if (!headTimer) headTimer = setTimeout(() => { headTimer = null; renderQueueHead(); }, 300); }

/** While the queue panel is hidden, the status bar shows how the transfers are going. */
function renderXferStatus() {
  const el = document.getElementById('xfer-status');
  if (!el) return;
  // the current batch: everything since the queue was last empty
  const batch = S.queue.filter((j) => !j.finishedShown && j.status !== 'cancelled' && j.status !== 'skipped');
  const active = batch.filter((j) => j.status === 'running' || j.status === 'queued');
  if (S.queueOpen || !active.length) { el.replaceChildren(); el.title = ''; return; }
  const total = batch.reduce((a, j) => a + (j.size || 0), 0);
  const done = batch.reduce((a, j) => a + (j.status === 'done' ? j.size || 0 : Math.min(j.done || 0, j.size || 0)), 0);
  const all = filesOf(batch), files = filesOf(batch.filter((j) => j.status === 'done'));
  const errs = filesOf(batch.filter((j) => j.status === 'error'));
  const speed = batch.filter((j) => j.status === 'running').reduce((a, j) => a + (j.speed || 0), 0);
  const pct = total ? Math.min(100, Math.floor((done * 100) / total)) : Math.floor((files * 100) / all);
  const up = active.some((j) => j.dir === 'up'), down = active.some((j) => j.dir === 'down');
  el.replaceChildren(icon(up && !down ? 'upload' : down && !up ? 'download' : 'queue'),
    h('span', t('{0} / {1} fájl', files, all)),
    h('span.xb', h('i', { style: { width: pct + '%' } })),
    h('span', pct + '%'),
    speed ? h('span', fmtSpeed(speed) + (total > done ? ' · ' + t('hátra: {0}', fmtEta((total - done) / speed)) : '')) : null,
    errs ? h('span.xe', t('{0} hiba', errs)) : null);
  el.title = t('Átvitelek – kattints a lista megnyitásához');
}

function renderQueueHead() {
  renderXferStatus();
  const head = document.querySelector('#queue .q-head');
  if (!head) return;
  const by = (s) => S.queue.filter((j) => j.status === s);
  const running = by('running'), queued = by('queued'), errs = by('error');
  const speed = running.reduce((a, j) => a + (j.speed || 0), 0);
  const leftBytes = [...running, ...queued].reduce((a, j) => a + Math.max(0, j.size - j.done), 0);
  head.replaceChildren(
    h('span.q-title', icon('queue'), t('Átvitelek')),
    h('span.q-stat', t('{0} fut, {1} vár, {2} kész', running.length, queued.length, by('done').length)),
    errs.length ? h('span.q-err', t('{0} hiba', errs.length)) : null,
    speed ? h('span.q-speed', fmtSpeed(speed) + (leftBytes ? ' · ' + t('hátra: {0}', fmtEta(leftBytes / speed)) : '')) : null,
    h('span.grow'),
    errs.length ? h('button.btn.sm', { on: { click: () => { errs.filter((j) => S.tabs.some((x) => x.id === j.tabId)).forEach((j) => { j.status = 'queued'; j.error = null; j.done = 0; }); renderQueue(); pump(); } } }, icon('refresh'), t('Hibásak újra')) : null,
    running.length || queued.length ? h('button.btn.sm', { on: { click: () => [...queued, ...running].forEach(cancelJob) } }, icon('stop'), t('Összes leállítása')) : null,
    h('button.btn.sm', { disabled: !S.queue.some((j) => ['done', 'cancelled', 'skipped'].includes(j.status)) || null, on: { click: () => { S.queue = S.queue.filter((j) => !['done', 'cancelled', 'skipped'].includes(j.status)); renderQueue(); } } }, t('Befejezettek törlése')),
    h('button.icon-btn', { title: t('Elrejtés'), on: { click: () => { S.queueOpen = false; uiSet('fs.queueOpen', '0'); renderQueue(); renderToolbar(); renderXferStatus(); } } }, icon('down')));
}

function jobRow(j) {
  const tab = S.tabs.find((x) => x.id === j.tabId);
  const bar = h('div.q-bar', h('i'));
  const row = h('div.q-row.' + j.status, { title: `${j.local}\n${j.dir === 'up' ? '→' : '←'} ${j.remote}${j.error ? '\n' + j.error : ''}` },
    icon(j.dir === 'up' ? 'upload' : 'download'),
    h('span.q-name', j.name),
    h('span.q-site', tab ? tab.site.name || tab.site.host : ''),
    bar,
    h('span.q-size'),
    h('span.q-info'),
    h('button.icon-btn.q-x', { title: t('Leállítás'), on: { click: () => cancelJob(j) } }, icon('close')));
  j.el = row;
  updateJobRow(j);
  return row;
}

function updateJobRow(j) {
  const row = j.el;
  if (!row) { if (S.queueOpen && document.querySelector('#queue .q-body') && !S.queue.includes(j)) return; return; }
  row.className = 'q-row ' + j.status;
  const pct = j.size ? Math.min(100, (j.done / j.size) * 100) : j.status === 'done' ? 100 : 0;
  row.querySelector('.q-bar i').style.width = pct + '%';
  row.querySelector('.q-size').textContent = j.size ? `${fmtSize(j.done)} / ${fmtSize(j.size)}` : fmtSize(j.done);
  const info = row.querySelector('.q-info');
  info.textContent = {
    queued: t('vár'),
    running: [fmtSpeed(j.speed), j.speed && j.size ? fmtEta((j.size - j.done) / j.speed) : ''].filter(Boolean).join(' · ') || t('indul…'),
    done: t('kész') + (j.speed ? ' · ' + fmtSpeed(j.speed) : ''),
    error: j.error || t('hiba'),
    cancelled: t('megszakítva'),
    skipped: t('kihagyva'),
  }[j.status] || '';
  row.querySelector('.q-x').style.visibility = j.status === 'queued' || j.status === 'running' ? '' : 'hidden';
  if (j.status === 'running') {
    // the running rows stay in view
    const body = row.parentElement;
    if (body && (row.offsetTop < body.scrollTop || row.offsetTop > body.scrollTop + body.clientHeight - 20) && !body.matches(':hover')) row.scrollIntoView({ block: 'nearest' });
  }
}

// ───────────────────────── edit a remote file ─────────────────────────

/** The name of an archive without its extension: the folder it is unpacked into. */
const archiveStem = (name) => name.replace(/\.(zip|jar|7z|tar|tgz|tar\.gz|lha|lzh|iso|img)$/i, '') || 'archive';
/** The folder that holds the archive a path is in. */
const archiveOuter = (p) => { const o = p.replace(/[\\/][^\\/]*\.(zip|jar|7z|tar|tgz|tar\.gz|lha|lzh|iso|img)([\\/].*)?$/i, '') || '/'; return /^[A-Za-z]:$/.test(o) ? o + '\\' : o; };

/** Unpacks an archive of a local pane: into a folder named after it, or into the current folder. */
async function extractArchive(tab, side, full, here) {
  const pane = tab[side];
  const name = baseName(full);
  const to = here ? fsPath(side, pane.path) : '';
  if (!here) {
    const target = sideJoin(side, pane.path, archiveStem(name));
    const st = await invoke('local_stat', { path: fsPath(side, target) }).catch(() => null);
    if (st?.exists && !(await confirmDlg(t('Kicsomagolás'), t('A(z) „{0}” mappa már létezik. A kicsomagolt fájlok felülírják a benne lévő azonos nevűeket. Folytatod?', archiveStem(name)), t('Kicsomagolás')))) return;
  }
  try {
    await busy(() => invoke('archive_extract', { path: fsPath(side, full), to }));
    toast(t('Kicsomagolva: {0}', name), 'ok');
  } catch (e) { toast(String(e), 'err'); }
  await listPane(tab, side);
  if (!here) { pane.sel = new Set([archiveStem(name)]); pane.cursor = archiveStem(name); renderRows(tab, side); }
}

/** The PETSCII directory editor of a disk image tab. */
function editDir(tab, side = dirSide(tab)) {
  if (inImage(tab, side)) {
    const path = fsPath(side, tab[side].path);
    return dirEditor(dirIo.path(path), baseName(path), () => listPane(tab, side));
  }
  if (side === 'remote' && tab?.session) dirEditor(dirIo.session(tab.session), tab.site.name || baseName(tab.site.disk_image), () => listPane(tab, 'remote'));
}

/** The directory editor of a local disk image file (without opening it). */
function editImageFile(tab, path) {
  dirEditor(dirIo.path(path), baseName(path), () => { if (tab && isDiskImage(tab.local.path)) listPane(tab, 'local'); });
}

async function editRemote(tab) {
  const sel = selectedEntries(tab, 'remote');
  if (sel.length !== 1 || sel[0].dir || !tab.session) return;
  const e = sel[0];
  const remote = sideJoin('remote', tab.remote.path, e.name);
  try {
    const dir = await invoke('temp_dir');
    const local = localJoin(dir, e.name);
    const job = mkJob(tab, false, remote, local, e.name, e.size);
    S.queue.push(job);
    renderQueue();
    await runJobDirect(tab, job);
    if (job.status === 'error') { toast(t('{0} nem nyitható meg: {1}', e.name, job.error), 'err', 12000); return; }
    if (job.status !== 'done') return;
    const st = await invoke('local_stat', { path: local });
    S.watches.push({ id: uid(), tabId: tab.id, local, remote, name: e.name, mtime: st.mtime, size: st.size });
    await invoke('open_path', { path: local });
    toast(t('{0} megnyitva. Mentéskor a FileStar automatikusan visszatölti a szerverre.', e.name), 'ok', 6000);
    renderStatus();
  } catch (er) { toast(friendly(er), 'err'); }
}

function runJobDirect(tab, job) {
  return runJob(tab, job);
}

setInterval(async () => {
  for (const w of S.watches) {
    const tab = S.tabs.find((x) => x.id === w.tabId);
    if (!tab?.session || w.busy) continue;
    const st = await invoke('local_stat', { path: w.local }).catch(() => null);
    if (!st?.exists || (st.mtime === w.mtime && st.size === w.size)) continue;
    w.mtime = st.mtime; w.size = st.size; w.busy = true;
    const job = mkJob(tab, true, w.local, w.remote, w.name, st.size);
    S.queue.push(job);
    renderQueue();
    await runJob(tab, job);
    w.busy = false;
    toast(job.status === 'done' ? t('{0} visszatöltve a szerverre.', w.name) : t('{0} visszatöltése sikertelen: {1}', w.name, job.error), job.status === 'done' ? 'ok' : 'err');
  }
}, 2000);

// ───────────────────────── status bar ─────────────────────────

function renderStatus() {
  const tab = cur();
  const sb = document.getElementById('statusbar');
  const watches = S.watches.filter((w) => S.tabs.some((x) => x.id === w.tabId));
  sb.replaceChildren(
    tab ? h('span', statusDot(tab), ' ', tab.status === 'connected' ? t('Kapcsolódva: {0}', siteSubtitle(tab.site)) : tab.status === 'connecting' ? t('Kapcsolódás…') : t('Nincs kapcsolat')) : h('span', t('Nincs megnyitott kapcsolat')),
    tab ? h('span', PROTOS[tab.site.protocol]?.label || '') : null,
    h('span.grow'),
    h('span#xfer-status.xfer-status', { on: { click: () => { S.queueOpen = true; uiSet('fs.queueOpen', '1'); renderQueue(); renderToolbar(); renderXferStatus(); } } }),
    watches.length ? h('a', { title: t('Kattints a figyelés leállításához'), on: { click: (e) => contextMenu(e, watches.map((w) => ({ label: t('Figyelés leállítása: {0}', w.name), icon: 'close', action: () => { S.watches = S.watches.filter((x) => x !== w); renderStatus(); } }))) } }, icon('edit'), ' ', t('{0} fájl szerkesztés alatt', watches.length)) : null,
    S.update?.updateAvailable ? h('span.update-status', { title: t('Kattints a telepítéshez'), on: { click: () => updateShowAvailable() } }, icon('download'), t('Frissítés elérhető: v{0}', S.update.latestVersion)) : null,
    aiOn() ? aiUsageItem(aiKey() ? aiModel() : t('nincs beállítva')) : null,
    h('span.zoom-status', { title: t('Nagyítás (Ctrl + / Ctrl − / Ctrl 0)'), on: { click: () => stepZoom(0) } }, Math.round((S.settings.zoom || 1) * 100) + '%'),
    h('span', 'v' + S.info.version));
  renderXferStatus();
}

// ───────────────────────── site manager ─────────────────────────

function blankSite(protocol = 'ftp') {
  return { id: uid(), name: '', protocol, host: '', port: 0, user: '', password: '', key_path: '', passphrase: '', active: false,
    remote_dir: '', local_dir: '', color: '', folder: '', notes: '', s3_region: '', s3_endpoint: '', s3_bucket: '', s3_path_style: false,
    onedrive_client_id: protocol === 'onedrive' ? knownClientId() : '', onedrive_refresh_token: '', onedrive_account: '',
    gdrive_client_id: protocol === 'gdrive' ? knownGoogleClient().id : '', gdrive_client_secret: protocol === 'gdrive' ? knownGoogleClient().secret : '',
    gdrive_refresh_token: '', gdrive_account: '', sd_image: '', disk_image: '', agon_port: '', agon_receiver: 'recv', agon_console: false, agon_ymodem_send: false };
}

/** The OAuth client of another Google Drive site, to start a new one with. */
function knownGoogleClient() {
  const o = S.sites.find((x) => x.protocol === 'gdrive' && x.gdrive_client_id);
  return { id: o?.gdrive_client_id || '', secret: o?.gdrive_client_secret || '' };
}

/** A client id to start a new OneDrive site with: another site's, else the old global one. */
function knownClientId() {
  return S.sites.find((x) => x.protocol === 'onedrive' && x.onedrive_client_id)?.onedrive_client_id || S.settings.onedrive_client_id || '';
}

/** The connection test makes sense here: not for a Next (it calls this computer) and local folders. */
const canTest = (p) => p !== 'next' && p !== 'local';
/** Nothing listens on the port, on any system ("os error 61" on macOS, 111 on Linux, 10061 on Windows). */
const isRefused = (e) => /refused|os error (61|111|10061)\b/i.test(String(e));

/**
 * Tries a site as it is in the form, saved or not: connects, lists the start
 * folder and disconnects. Gives the lines to show ({ok, text}), or null when
 * the user cancelled a question. `alive` tells whether the form is still there.
 */
async function testSite(draft, alive) {
  // an id of its own: nothing of the test may be written to the saved site
  const site = { ...draft, id: 'test', host: draft.host.trim() };
  const problem = siteProblem(site);
  if (problem) return [{ ok: false, text: problem }];
  const p = site.protocol;
  const user = site.user.trim().toLowerCase();
  const askPw = async () => {
    const r = await formDlg(t('Jelszó – {0}', site.name || site.host), [
      { name: 'password', label: p === 's3' ? t('Titkos kulcs (secret access key)') : t('Jelszó ({0}@{1})', site.user || 'anonymous', site.host), type: 'password' },
    ], t('Teszt'), t('Csak ehhez a teszthez kell, a FileStar nem menti el.'));
    return r ? r.password : null;
  };
  let password = '';
  let asked = !!site.password;
  const needsPw = p === 's3' || (p.startsWith('ftp') && user && user !== 'anonymous') || (p === 'smb' && user && user !== 'guest');
  if (!asked && needsPw) {
    password = await askPw();
    if (password == null) return null;
    asked = true;
  }

  const files = async () => {
    let accept = null;
    for (;;) {
      let r;
      try {
        r = await invoke('connect', { site, password, acceptFingerprint: accept });
      } catch (e) {
        const s = String(e);
        if (!alive()) return null;
        if (s.startsWith('HOSTKEY_UNKNOWN:') && !accept) {
          const fp = s.slice('HOSTKEY_UNKNOWN:'.length);
          if (!await confirmDlg(t('Ismeretlen szerver'),
            t('Először kapcsolódsz ehhez a szerverhez: {0}\n\nA szerver kulcsának ujjlenyomata:\n{1}\n\nHa ez megegyezik a szerver valódi kulcsával, fogadd el. A FileStar megjegyzi, és legközelebb nem kérdez.', `${site.host}:${site.port || 22}`, fp),
            t('Elfogadás és kapcsolódás'))) return null;
          accept = fp;
          continue;
        }
        if (s.startsWith('HOSTKEY_CHANGED:')) return { ok: false, text: t('A szerver kulcsa megváltozott, ezért a FileStar nem kapcsolódik. Új ujjlenyomat: {0}', s.slice('HOSTKEY_CHANGED:'.length)) };
        if (s === 'AUTH_FAILED' && p === 'sftp' && !asked) { // the keys did not work: try a password
          password = await askPw();
          if (password == null) return null;
          asked = true;
          continue;
        }
        return { ok: false, refused: isRefused(e), text: friendly(e) };
      }
      const dir = r.home || '/';
      try {
        const list = await invoke('remote_list', { session: r.session, path: dir });
        return { ok: true, text: t('A kapcsolat működik. {0}: {1} elem', dir, list.length) };
      } catch (e) {
        return { ok: false, text: t('A kapcsolat létrejött, de a kezdőmappa nem olvasható ({0}): {1}', dir, friendly(e)) };
      } finally {
        await invoke('disconnect', { session: r.session }).catch(() => {});
      }
    }
  };

  const f = await files();
  if (!f) return null;
  if (p !== 'ultimate') {
    if (f.refused) f.text = t('A szerver elérhető, de ezen a porton semmi sem fogadja a kapcsolatot. Ellenőrizd a portot, és hogy fut-e a szolgáltatás.') + '\n' + f.text;
    return [f];
  }
  // the Ultimate has two services: files over FTP, run / mount / reset over REST
  if (f.refused) f.text = t('az Ultimate visszautasította a kapcsolatot. Kapcsold be a menüjében: Network services → FTP File Service: Enabled, és mentsd el.') + '\n' + f.text;
  let rest;
  try {
    const { info } = await invoke('ultimate', { site, req: { op: 'status' } });
    rest = { ok: true, text: [info?.product, info?.firmware_version].filter(Boolean).join(', ') || t('A kapcsolat működik.') };
  } catch (e) {
    rest = { ok: false, text: friendly(e) + '\n' + t('A futtatáshoz, a csatoláshoz és a resethez kell: Web Remote Control Service: Enabled.') };
  }
  return [{ ok: f.ok, text: 'FTP: ' + f.text }, { ok: rest.ok, text: 'REST API: ' + rest.text }];
}

/** The Test button of the site form with its result under it. */
function testRow(s, formEl) {
  const out = h('div.sm-test-out');
  let run = 0;
  const btn = h('button.btn', { type: 'button', on: { click: async () => {
    const my = ++run;
    btn.disabled = true;
    out.replaceChildren(h('div.line', icon('refresh', 'spin'), h('span', t('Tesztelés…'))));
    let lines = null;
    try { lines = await testSite(s, () => btn.isConnected); } catch (e) { lines = [{ ok: false, text: friendly(e) }]; }
    btn.disabled = false;
    if (my !== run) return; // edited meanwhile: the result is about the old data
    out.replaceChildren(...(lines || []).map((l) => h('div.line' + (l.ok ? '.ok' : '.err'), icon(l.ok ? 'check' : 'close'), h('span', l.text))));
  } } }, icon('check'), t('Kapcsolat tesztelése'));
  // a result does not stay beside changed data
  formEl.oninput = () => { run++; out.replaceChildren(); };
  return h('div.sm-test', btn, out);
}

async function siteManager(selectId = null, mode = null) {
  const sites = S.sites.map((s) => ({ ...s }));
  let selId = selectId || sites[0]?.id || null;
  if (mode === 'new' || !sites.length) { const s = blankSite(); s.name = t('Új oldal'); sites.push(s); selId = s.id; }
  const listEl = h('div.sm-list');
  const formEl = h('div.sm-form');
  const search = h('input.inp', { placeholder: t('Keresés…'), spellcheck: 'false', on: { input: () => drawList() } });
  const get = () => sites.find((s) => s.id === selId);

  function drawList() {
    const q = search.value.trim().toLowerCase();
    const groups = new Map();
    for (const s of sites) {
      if (q && !`${s.name} ${s.host} ${s.user} ${s.s3_bucket} ${s.sd_image || ''} ${s.disk_image || ''} ${s.folder}`.toLowerCase().includes(q)) continue;
      const g = s.folder || '';
      if (!groups.has(g)) groups.set(g, []);
      groups.get(g).push(s);
    }
    const kids = [];
    for (const [g, list] of [...groups].sort((a, b) => a[0].localeCompare(b[0]))) {
      if (g) kids.push(h('div.sm-group', icon('folder'), g));
      for (const s of list.sort((a, b) => (a.name || '').localeCompare(b.name || ''))) {
        kids.push(h('div.sm-item' + (s.id === selId ? '.sel' : '') + (g ? '.in' : ''), {
          on: { click: () => { selId = s.id; drawList(); drawForm(); }, dblclick: () => { selId = s.id; finish('connect'); } },
        }, s.color ? h('span.sdot', { style: { background: s.color } }) : icon(PROTOS[s.protocol]?.icon || 'server'),
        h('div.sm-txt', h('div', s.name || t('(névtelen)')), h('div.p', siteSubtitle(s)))));
      }
    }
    if (!kids.length) kids.push(h('div.empty.small', t('Nincs oldal')));
    listEl.replaceChildren(...kids);
  }

  function field(label, el, note, cls = '') {
    return h('label.field' + cls, h('span', label), el, note ? h('span.note', note) : null);
  }
  function inp(s, key, attrs = {}) {
    const el = h('input.inp', { value: s[key] ?? '', spellcheck: 'false', ...attrs, on: { input: (e) => { s[key] = attrs.type === 'number' ? (+e.target.value || 0) : e.target.value; if (key === 'name' || key === 'host' || key === 'folder' || key === 'user' || key === 's3_bucket' || key === 'sd_image' || key === 'disk_image') drawList(); } } });
    return el;
  }
  function chk(s, key, label) {
    return h('label.chk', h('input', { type: 'checkbox', checked: !!s[key], on: { change: (e) => { s[key] = e.target.checked; } } }), label);
  }

  function drawForm() {
    const s = get();
    if (!s) { formEl.replaceChildren(h('div.empty', icon('server'), t('Válassz egy oldalt, vagy hozz létre újat.'))); return; }
    const proto = h('select.inp', { on: { change: (e) => { s.protocol = e.target.value; drawForm(); drawList(); } } },
      ...Object.entries(PROTOS).map(([k, v]) => h('option', { value: k }, v.label)));
    proto.value = s.protocol;
    const colors = h('div.sm-colors', ...TAB_COLORS.map((c) => h('button.sm-color' + (s.color === c ? '.on' : ''), {
      type: 'button', title: c || t('nincs'), style: { background: c || 'transparent' }, on: { click: () => { s.color = c; drawForm(); drawList(); } },
    }, c ? null : icon('close'))));
    const browseKey = async () => {
      try { const p = await invoke('plugin:dialog|open', { options: { multiple: false, title: t('Privát SSH kulcs') } }); if (p) { s.key_path = Array.isArray(p) ? p[0] : p; drawForm(); } } catch (e) { toast(e, 'err'); }
    };
    const browseLocal = async () => {
      try { const p = await invoke('plugin:dialog|open', { options: { directory: true, multiple: false, title: t('Helyi kezdőmappa') } }); if (p) { s.local_dir = Array.isArray(p) ? p[0] : p; drawForm(); } } catch (e) { toast(e, 'err'); }
    };
    const p = s.protocol;
    const isFtp = p.startsWith('ftp');
    const rows = [
      h('div.sm-grid',
        field(t('Név'), inp(s, 'name', { placeholder: t('pl. Saját weboldal') }), null, '.full'),
        field(t('Protokoll'), proto),
        field(t('Mappa (csoport)'), inp(s, 'folder', { placeholder: t('pl. Ügyfelek'), list: 'sm-folders' })),
      ),
    ];
    if (isFtp || p === 'sftp') {
      rows.push(h('div.sm-grid',
        field(t('Szerver'), inp(s, 'host', { placeholder: 'ftp.example.com' }), null, '.wide'),
        field(t('Port'), inp(s, 'port', { type: 'number', min: 0, max: 65535, placeholder: String(PROTOS[p].port), value: s.port || '' })),
        field(t('Felhasználónév'), inp(s, 'user', { placeholder: isFtp ? 'anonymous' : 'root' })),
        field(t('Jelszó'), inp(s, 'password', { type: 'password', placeholder: t('üres = kapcsolódáskor kérdezi') })),
      ));
    }
    if (p === 'smb') {
      rows.push(h('div.sm-grid',
        field(t('Szerver'), h('div.row', inp(s, 'host', { placeholder: 'nas.local / 192.168.0.10' }),
          h('button.btn', { type: 'button', on: { click: async () => { const f = await smbBrowse(); if (f) { s.host = f.host; s.port = f.port && f.port !== 445 ? f.port : 0; if (!s.name || s.name === t('Új oldal')) s.name = 'SMB – ' + f.name; drawForm(); drawList(); } } } }, icon('search'), t('Keresés a hálózaton…'))), null, '.wide'),
        field(t('Port'), inp(s, 'port', { type: 'number', min: 0, max: 65535, placeholder: '445', value: s.port || '' })),
        field(t('Felhasználónév'), inp(s, 'user', { placeholder: t('üres = vendég; tartománnyal: TARTOMÁNY\\név') })),
        field(t('Jelszó'), inp(s, 'password', { type: 'password', placeholder: t('üres = kapcsolódáskor kérdezi') })),
      ), h('div.note', icon('info'), t('SMB 2 / 3 (Windows-megosztás, Samba, NAS). A gyökérmappa a szerver megosztásait listázza; a távoli kezdőmappa lehet egy megosztás, pl. /Public vagy /Public/Fotók. Az SMB 1 nem támogatott.')));
    }
    if (p === 'sftp') {
      rows.push(h('div.sm-grid',
        field(t('Privát kulcs'), h('div.row', inp(s, 'key_path', { placeholder: t('üres = ~/.ssh alapkulcsai (id_ed25519, id_rsa…)') }), h('button.btn', { type: 'button', on: { click: browseKey } }, t('Tallózás…'))), null, '.full'),
        field(t('Kulcs jelmondata'), inp(s, 'passphrase', { type: 'password', placeholder: t('ha a kulcs védett') })),
      ));
    }
    if (isFtp) rows.push(chk(s, 'active', t('Aktív mód (passzív helyett; tűzfal mögött ritkán működik)')));
    if (p === 's3') {
      rows.push(h('div.sm-grid',
        field(t('Bucket'), inp(s, 's3_bucket', { placeholder: 'my-bucket' })),
        field(t('Régió'), inp(s, 's3_region', { placeholder: 'eu-central-1' })),
        field(t('Hozzáférési kulcs (Access key ID)'), inp(s, 'user', { placeholder: 'AKIA…' })),
        field(t('Titkos kulcs (Secret access key)'), inp(s, 'password', { type: 'password', placeholder: t('üres = kapcsolódáskor kérdezi') })),
        field(t('Egyedi végpont (S3-kompatibilis)'), inp(s, 's3_endpoint', { placeholder: t('üres = AWS; pl. https://<id>.r2.cloudflarestorage.com') }),
          t('Cloudflare R2, MinIO, Wasabi, Backblaze B2, DigitalOcean Spaces…'), '.full'),
      ), chk(s, 's3_path_style', t('Path-style címzés (MinIO és sok saját szerver igényli)')));
    }
    if (p === 'onedrive') {
      if (!s.onedrive_client_id) s.onedrive_client_id = knownClientId();
      rows.push(h('div.sm-grid',
        field(t('Azure alkalmazás (client) azonosító'), inp(s, 'onedrive_client_id', { placeholder: '00000000-0000-0000-0000-000000000000' }),
          t('Egyszer kell beállítani: portal.azure.com → App registrations → New registration (személyes Microsoft-fiókok is), Authentication → „Allow public client flows” = Yes, API permissions: Files.ReadWrite.All, offline_access, User.Read. Az Application (client) ID-t másold ide.'), '.full')));
      const status = h('div.od-status', s.onedrive_refresh_token ? h('span.ok', icon('check'), t('Bejelentkezve: {0}', s.onedrive_account || 'OneDrive')) : h('span', t('Még nincs bejelentkezve.')));
      rows.push(h('div.od-box', status,
        h('div.row',
          h('button.btn.primary', { type: 'button', on: { click: async () => { const r = await oneDriveSignIn(s.onedrive_client_id); if (r) { s.onedrive_refresh_token = r.refresh_token; s.onedrive_account = r.account; if (!s.name || s.name === t('Új oldal')) s.name = 'OneDrive – ' + r.account; drawForm(); drawList(); } } } }, icon('user'), s.onedrive_refresh_token ? t('Újra bejelentkezés') : t('Bejelentkezés Microsoft-fiókkal')),
          s.onedrive_refresh_token ? h('button.btn', { type: 'button', on: { click: () => { s.onedrive_refresh_token = ''; s.onedrive_account = ''; drawForm(); drawList(); } } }, t('Kijelentkezés')) : null),
        !s.onedrive_client_id.trim() ? h('div.note.err', t('Előbb add meg fent az Azure alkalmazás (client) azonosítóját.')) : null));
    }
    if (p === 'gdrive') {
      if (!s.gdrive_client_id) { const k = knownGoogleClient(); s.gdrive_client_id = k.id; s.gdrive_client_secret = k.secret; }
      rows.push(h('div.sm-grid',
        field(t('OAuth kliens azonosító (Client ID)'), inp(s, 'gdrive_client_id', { placeholder: '…apps.googleusercontent.com' }), null, '.full'),
        field(t('OAuth kliens titok (Client secret)'), inp(s, 'gdrive_client_secret', { type: 'password', placeholder: 'GOCSPX-…' }),
          t('Egyszer kell beállítani: console.cloud.google.com → új projekt → APIs & Services: Google Drive API engedélyezése; OAuth consent screen (External, a saját fiókod Test usernek); Credentials → Create credentials → OAuth client ID, típusa „Desktop app”. A Client ID-t és a Client secretet másold ide.'), '.full')));
      const status = h('div.od-status', s.gdrive_refresh_token ? h('span.ok', icon('check'), t('Bejelentkezve: {0}', s.gdrive_account || 'Google Drive')) : h('span', t('Még nincs bejelentkezve.')));
      const ready = (s.gdrive_client_id || '').trim() && (s.gdrive_client_secret || '').trim();
      rows.push(h('div.od-box', status,
        h('div.row',
          h('button.btn.primary', { type: 'button', disabled: !ready, on: { click: async () => { const r = await googleSignIn(s.gdrive_client_id, s.gdrive_client_secret); if (r) { s.gdrive_refresh_token = r.refresh_token; s.gdrive_account = r.account; if (!s.name || s.name === t('Új oldal')) s.name = 'Google Drive – ' + r.account; drawForm(); drawList(); } } } }, icon('user'), s.gdrive_refresh_token ? t('Újra bejelentkezés') : t('Bejelentkezés Google-fiókkal')),
          s.gdrive_refresh_token ? h('button.btn', { type: 'button', on: { click: () => { s.gdrive_refresh_token = ''; s.gdrive_account = ''; drawForm(); drawList(); } } }, t('Kijelentkezés')) : null),
        !ready ? h('div.note.err', t('Előbb add meg fent az OAuth kliens azonosítóját és titkát.')) : null),
        h('div.note', icon('info'), t('A „Saját meghajtó” látszik. A Google Dokumentumok, Táblázatok, Diák és Rajzok .docx, .xlsx, .pptx, illetve .png fájlként tölthetők le. A törölt elemek a Google Drive kukájába kerülnek. Ha az OAuth alkalmazás „Testing” állapotú, a Google 7 nap után lejárttá teszi a bejelentkezést; „In production” állapotban nem.')));
    }
    if (p === 'nextsd') {
      const browseFile = async (key, title, filters) => {
        try {
          const f = await invoke('plugin:dialog|open', { options: { multiple: false, title, filters } });
          if (!f) return;
          s[key] = Array.isArray(f) ? f[0] : f;
          if (key === 'sd_image' && (!s.name || s.name === t('Új oldal'))) s.name = 'ZX Next – ' + baseName(s[key]);
          drawForm(); drawList();
        } catch (e) { toast(e, 'err'); }
      };
      rows.push(h('div.sm-grid',
        field(t('SD kártya képfájl'), h('div.row', inp(s, 'sd_image', { placeholder: 'D:\CSpect\zxnext.sd' }),
          h('button.btn', { type: 'button', on: { click: () => browseFile('sd_image', t('SD kártya képfájl'), [{ name: t('SD kártya kép'), extensions: ['sd', 'img', 'hdf', 'mmc', 'vhd'] }, { name: t('Minden fájl'), extensions: ['*'] }]) } }, t('Tallózás…'))),
          t('A CSpect (vagy ZEsarUX) által használt FAT kép, pl. a CSpect mappájában a zxnext.sd.'), '.full'),
      ), h('div.note', icon('info'), t('Íráskor zárd be a CSpectet: ha közben fut, nem látja a változást, vagy a saját írásával felülírhatja azt. Az átnevezés másolás + törlés, mert a hdfmonkey nem tud átnevezni. A fájlok dátumát a hdfmonkey nem mutatja.')));
    }
    if (p === 'next') {
      const saveDot = async () => {
        let d;
        try { d = await invoke('plugin:dialog|open', { options: { directory: true, multiple: false, title: t('A Next SD kártyája (a gyökere)') } }); } catch (e) { toast(e, 'err'); return; }
        if (!d) return;
        try { toast(t('Kiírva: {0}', await invoke('next_save_kit', { dir: Array.isArray(d) ? d[0] : d })), 'ok'); } catch (e) { toast(friendly(e), 'err'); }
      };
      const addr = h('code', '.sync5 …');
      invoke('next_addresses').then((a) => { if (a.length) addr.textContent = `.sync5 ${a[0]}`; }).catch(() => {});
      rows.push(h('div.agon-steps', h('b', t('Első lépések a Nexttel')), h('ol',
        h('li', t('A Nextben legyen Wi-Fi modul (ESP), és csatlakozzon a hálózathoz: a NextZXOS-ben ezt a Wi-Fi beállító program végzi.')),
        h('li', t('Egyszer tedd a Next SD kártyáját a gépbe, és írd rá a .sync5 parancsot (a dot mappába kerül).'),
          h('div.row.agon-kit', h('button.btn', { type: 'button', on: { click: saveDot } }, icon('download'), t('A .sync5 mentése az SD kártyára…')))),
        h('li', t('Nyomd meg itt a Kapcsolódás gombot: a FileStar a Next hívására vár.')),
        h('li', t('A Nexten írd be ezt (később elég a .sync5 cím nélkül):'), ' ', addr))),
      h('div.agon-steps', h('b', t('Jó tudni')), h('ul',
        h('li', t('Tűzfal: a Next hívja ezt a gépet, ezért a tűzfal engedje be a FileStart (TCP 2048-as port). Egyszerre csak egy program várhat a Nextre.')),
        h('li', t('Megszakadt kapcsolat: ha a Nexten kilépsz (BREAK), vagy elmegy a Wi-Fi, a fül tovább vár; írd be újra: .sync5. Bontáskor a FileStar visszaküldi a Nextet a BASIC-be.')),
        h('li', t('Biztonság: a kapcsolat nincs titkosítva és nincs jelszava, ezért csak a saját hálózatodon használd.')),
        h('li', t('Dátumok: a .sync5 nem küldi át a fájlok dátumát, ezért a „Csak az újabbak” itt nem tud dönteni.')),
        h('li', t('A .sync5 a ZX-Next-Unite része (Julien Clauzel, Jari Komppa), MIT-licencű.')))));
    }
    if (p === 'ultimate') {
      rows.push(h('div.sm-grid',
        field(t('Az Ultimate címe'), inp(s, 'host', { placeholder: '192.168.0.64' }), t('Az Ultimate menüjében: F2 → Network settings, vagy a C64 képernyőjén a menü fejlécében.'), '.wide'),
        field(t('FTP port'), inp(s, 'port', { type: 'number', min: 0, max: 65535, placeholder: '21', value: s.port || '' })),
        field(t('Hálózati jelszó'), inp(s, 'password', { type: 'password', placeholder: t('üres = nincs beállítva') }), null, '.full'),
      ), h('div.note', icon('info'), t('A fájlok az Ultimate FTP szerverén mennek (Network services → FTP File Service: Enabled), a futtatás, a lemezkép csatolása és a reset a REST API-n (Web Remote Control Service: Enabled, firmware 3.11 vagy újabb). A jobb oldali panel helyi menüjében: PRG futtatása, CRT indítása, SID/MOD lejátszása, D64/D71/D81 csatolása; a bal oldaliban ugyanez egy helyi fájllal, feltöltés nélkül.')));
    }
    if (p === 'cbm' || p === 'adf') {
      const amiga = p === 'adf';
      const title = amiga ? t('Amiga lemezkép') : t('Commodore lemezkép');
      const setImage = (f) => { s.disk_image = f; if (!s.name || s.name === t('Új oldal')) s.name = (amiga ? 'Amiga – ' : 'C64 – ') + baseName(f); drawForm(); drawList(); };
      const browseImage = async () => {
        try {
          const f = await invoke('plugin:dialog|open', { options: { multiple: false, title, filters: [{ name: title, extensions: amiga ? ['adf', 'hdf', 'vhd'] : ['d64', 'd71', 'd81'] }, { name: t('Minden fájl'), extensions: ['*'] }] } });
          if (f) setImage(Array.isArray(f) ? f[0] : f);
        } catch (e) { toast(e, 'err'); }
      };
      const newImage = (dlg) => async () => {
        try {
          const dir = await invoke('plugin:dialog|open', { options: { directory: true, multiple: false, title: t('Hová kerüljön az új lemezkép?') } });
          if (!dir) return;
          const f = await dlg(Array.isArray(dir) ? dir[0] : dir, localJoin);
          if (f) setImage(f);
        } catch (e) { toast(e, 'err'); }
      };
      rows.push(h('div.sm-grid',
        field(t('Lemezkép fájl'), h('div.row', inp(s, 'disk_image', { placeholder: amiga ? (isWin() ? 'C:\\Amiga\\work.adf' : '~/Amiga/work.adf') : isWin() ? 'C:\\C64\\games.d64' : '~/C64/games.d64' }),
          h('button.btn', { type: 'button', on: { click: browseImage } }, t('Tallózás…')),
          ...(amiga ? [[t('Új ADF…'), newAdfDlg], [t('Új HDF…'), newHdfDlg]] : [[t('Új…'), newImageDlg]]).map(([label, dlg]) => h('button.btn', { type: 'button', on: { click: newImage(dlg) } }, label))),
          amiga ? t('.adf lemezkép (880 KB DD vagy 1,76 MB HD) vagy .hdf / .vhd merevlemez-kép, pl. a WinUAE-ben vagy FS-UAE-ben használt.') : t('.d64 (1541), .d71 (1571) vagy .d81 (1581) lemezkép, pl. a VICE-ban használt.'), '.full'),
      ), h('div.note', icon('info'), amiga ? t('Íráskor vedd ki a lemezt az emulátorból, különben az felülírhatja a változást. AmigaDOS lemezek (OFS, FFS) nyithatók meg, a mappáikkal együtt; a saját betöltős játékok és demók lemezei nem. Egy név legfeljebb 30 karakter. A merevlemez-képek partíciói mappaként látszanak (DH0, DH1…); a PFS3 és SFS partíciók csak olvashatók.') : t('Íráskor vedd ki a lemezt az emulátorból (VICE: Detach), különben az felülírhatja a változást. A lemezképeken nincsenek mappák; a fájltípus a kiterjesztés (.prg, .seq, .usr, .del). A könyvtár a jobb oldali panel helyi menüjéből szerkeszthető PETSCII-szerkesztővel.')));
    }
    if (p === 'agon') {
      if (s.agon_receiver == null) s.agon_receiver = 'recv';
      const portSel = h('select.inp', { on: { change: (e) => { s.agon_port = e.target.value; drawList(); } } }, h('option', { value: '' }, t('Automatikus (az egyetlen CH340 / usbserial port)')));
      const fillPorts = async () => {
        let ports = [];
        try { ports = await invoke('agon_ports'); } catch (e) { toast(friendly(e), 'err'); }
        const names = ports.map((x) => x.name);
        if (s.agon_port && !names.includes(s.agon_port)) ports.push({ name: s.agon_port, label: t('nincs csatlakoztatva'), likely: false });
        portSel.replaceChildren(h('option', { value: '' }, t('Automatikus (az egyetlen CH340 / usbserial port)')),
          ...ports.map((x) => h('option', { value: x.name }, x.name + (x.label ? ` – ${x.label}` : '') + (x.likely ? ' ★' : ''))));
        portSel.value = s.agon_port || '';
      };
      fillPorts();
      rows.push(h('div.sm-grid',
        field(t('Soros port'), h('div.row', portSel, h('button.btn', { type: 'button', title: t('Frissítés'), on: { click: fillPorts } }, icon('refresh'))),
          t('Az Agon VDP-jének USB-C aljzata (CH340, 115200 baud). A ★ jelű portok hasonlítanak az Agonéra.'), '.full'),
        field(t('Fogadó program az Agonon'), inp(s, 'agon_receiver', { placeholder: 'recv', list: 'agon-receivers' }),
          t('recv (a fájlokat az aktuális mappába írja), vagy envenomator ymodem programja: ymodem -r')),
      ), h('datalist#agon-receivers', h('option', { value: 'recv' }), h('option', { value: 'ymodem -r' })),
      chk(s, 'agon_console', t('Konzol mód: mappanézet a MOS parancsaival (dir -l, cd, mkdir, delete, rename); a fogadót is a FileStar indítja')),
      chk(s, 'agon_ymodem_send', t('Letöltés envenomator ymodem programjával (/bin/ymodem.bin, ymodem -s) a sendhex helyett')));
      const kitAuto = h('input', { type: 'checkbox', checked: true });
      const saveKit = async () => {
        let d;
        try { d = await invoke('plugin:dialog|open', { options: { directory: true, multiple: false, title: t('Az Agon SD kártyája (a gyökere)') } }); } catch (e) { toast(e, 'err'); return; }
        if (!d) return;
        try {
          const done = await invoke('agon_save_kit', { dir: Array.isArray(d) ? d[0] : d, autoexec: kitAuto.checked });
          toast(t('Kiírva: {0}', done.join(', ')));
        } catch (e) { toast(friendly(e), 'err'); }
      };
      rows.push(h('div.agon-steps', h('b', t('Első lépések az Agonnal')), h('ol',
          h('li', t('Az Agonon VDP 2.16 vagy újabb firmware kell (a YMODEM-fogadás miatt).')),
          h('li', t('Tedd az Agon SD kártyáját a gépbe, és mentsd rá a programokat: a recv.bin (feltöltéshez) és a sendhex.bin (letöltéshez) a /bin mappába kerül. Helyettük envenomator ymodem.bin-je is jó (ymodem -r, ymodem -s).'),
            h('div.row.agon-kit', h('button.btn', { type: 'button', on: { click: saveKit } }, icon('download'), t('Programok mentése az SD kártyára…')),
              h('label.chk', kitAuto, t('az autoexec.txt-be is: VDU 23 0 254 1')))),
          h('li', t('Kösd össze USB-kábellel az Agon VDP-jének USB-C aljzatát (CH340) a géppel.')),
          h('li', t('Kapcsold be a konzol módot az Agon parancssorán: VDU 23 0 254 1 (MOS 3-on: SET Console 1). A VDP újraindulásakor kikapcsol, ezért érdemes az autoexec.txt-be is beírni (a fenti gomb megteszi).')),
          h('li', t('Itt válaszd ki a portot (üresen az egyetlen CH340 port), a fogadó legyen recv, és pipáld be a „Konzol mód” lehetőséget.')),
          h('li', t('Kapcsolódj, amikor az Agon a parancssornál vár (nem fut rajta program). A jobb oldali panel az SD kártya mappáit mutatja; a fájlokat húzd át, a Konzol gomb az Agon szövegét mutatja.')))));
      rows.push(h('div.note', icon('info'), t('Konzol mód nélkül az Agon csak fogad: indítsd el a fogadót a célmappában, mielőtt küldesz. A port megnyitása újraindíthatja a VDP-t, ezért a FileStar a kapcsolat végéig nyitva tartja, és nem nyitja meg, ha más program használja. A köteg a VDP memóriájába fér (néhány MB). Szóközt tartalmazó név nem adható át a MOS parancsainak.')));
    }
    if (canTest(p)) rows.push(testRow(s, formEl));
    const browseRight = async () => {
      try { const d = await invoke('plugin:dialog|open', { options: { directory: true, multiple: false, title: t('Jobb oldali kezdőmappa') } }); if (d) { s.remote_dir = Array.isArray(d) ? d[0] : d; drawForm(); } } catch (e) { toast(e, 'err'); }
    };
    if (p === 'local') rows.push(h('div.note', icon('info'), t('Ezen a fülön mindkét panel a helyi gép fájljait mutatja: a fájlok másolása, áthelyezése és összevetése két helyi mappa között.')));
    rows.push(h('div.sm-grid',
      p === 'local' ? field(t('Jobb oldali kezdőmappa'), h('div.row', inp(s, 'remote_dir', { placeholder: t('üres = a saját mappa') }), h('button.btn', { type: 'button', on: { click: browseRight } }, t('Tallózás…'))))
      : p === 'agon' ? field(t('Célmappa az Agonon'), inp(s, 'remote_dir', { placeholder: t('üres = a gyökér (/)') }), t('A jobb oldali panel kezdőmappája; konzol mód nélkül a fogadónak is itt kell futnia. Üresen a gyökér (/).'))
      : field(t('Távoli kezdőmappa'), inp(s, 'remote_dir', { placeholder: p === 's3' || p === 'onedrive' || p === 'gdrive' || p === 'next' || p === 'nextsd' || p === 'cbm' || p === 'adf' ? '/' : p === 'smb' ? t('üres = a megosztások listája') : t('üres = a bejelentkezési mappa') })),
      field(t('Helyi kezdőmappa'), h('div.row', inp(s, 'local_dir', { placeholder: t('üres = az utoljára használt') }), h('button.btn', { type: 'button', on: { click: browseLocal } }, t('Tallózás…')))),
      field(t('Fül színe'), colors, null, '.full'),
      field(t('Megjegyzés'), h('textarea.inp', { rows: 2, value: s.notes, on: { input: (e) => { s.notes = e.target.value; } } }), null, '.full'),
    ));
    if (s.password && (isServer(p) || p === 's3')) rows.push(h('div.note', icon('lock'), t('A jelszó a beállítások mappájában, a sites.json fájlban tárolódik ezen a gépen. Hagyd üresen, ha inkább kapcsolódáskor adnád meg.')));
    formEl.replaceChildren(...rows, h('datalist#sm-folders', ...[...new Set(sites.map((x) => x.folder).filter(Boolean))].map((f) => h('option', { value: f }))));
  }

  const addSite = (proto) => { const s = blankSite(proto); s.name = t('Új oldal'); sites.push(s); selId = s.id; search.value = ''; drawList(); drawForm(); formEl.querySelector('input')?.select(); };
  const tools = h('div.sm-tools',
    h('button.btn.sm', { type: 'button', on: { click: (e) => contextMenu(e, Object.entries(PROTOS).map(([k, v]) => ({ label: v.label, icon: v.icon, action: () => addSite(k) }))) } }, icon('plus'), t('Új')),
    h('button.btn.sm', { type: 'button', on: { click: () => { const s0 = get(); if (!s0) return; const s = { ...s0, id: uid(), name: s0.name + ' ' + t('(másolat)') }; sites.push(s); selId = s.id; drawList(); drawForm(); } } }, icon('copy'), t('Másolat')),
    h('button.btn.sm', { type: 'button', on: { click: async () => { const s0 = get(); if (!s0) return; if (!(await confirmDlg(t('Oldal törlése'), t('Törlöd ezt az oldalt: {0}?', s0.name || s0.host), t('Törlés'), true))) return; sites.splice(sites.indexOf(s0), 1); selId = sites[0]?.id || null; drawList(); drawForm(); } } }, icon('trash')));

  let finish;
  const body = h('div.sitemgr', h('div.sm-left', search, listEl, tools), formEl);
  drawList(); drawForm();
  const res = await new Promise((resolve) => {
    finish = (v) => { document.querySelector('.overlay:last-of-type .modal-x')?.click(); resolve(v); };
    modal({ title: t('Oldalkezelő'), body, wide: true, buttons: [
      { label: t('Mégse'), value: 'cancel' },
      { label: t('Mentés'), value: 'save' },
      { label: t('Kapcsolódás'), value: 'connect', primary: true },
    ] }).then((v) => resolve(v));
  });
  if (!res || res === 'cancel') return;
  for (const s of sites) { s.name = s.name.trim(); s.host = s.host.trim(); }
  S.sites = sites;
  await saveSites();
  // open tabs follow the edited sites
  for (const tab of S.tabs) { const s = sites.find((x) => x.id === tab.site.id); if (s) siteChanged(tab, s); }
  if (res === 'connect' && get()) {
    const problem = siteProblem(get());
    if (problem) { toast(problem, 'err'); renderAll(); return siteManager(get().id); }
    openTab(get());
  }
  else renderAll();
}

/** Looks for SMB servers on the local network; gives the one picked, or null. */
async function smbBrowse() {
  const list = h('div.smb-found');
  const status = h('div.desc');
  let pick = null;
  const search = async () => {
    list.replaceChildren();
    status.replaceChildren(icon('refresh', 'spin'), ' ', t('Keresés a hálózaton…'));
    let found = [];
    try { found = await invoke('smb_discover'); } catch (e) { status.textContent = friendly(e); return; }
    status.textContent = found.length ? t('{0} szerver található. Válassz egyet:', found.length)
      : t('Nem található SMB szerver. Lehet, hogy a gép nem hirdeti magát (a Windowson a hálózati felderítés legyen bekapcsolva), vagy a FileStar nem kapott engedélyt a helyi hálózathoz (macOS: Rendszerbeállítások → Adatvédelem és biztonság → Helyi hálózat). A cím kézzel is megadható.');
    list.replaceChildren(...found.map((f) => h('button.smb-item', { type: 'button', on: { click: () => { pick = f; [...document.querySelectorAll('.overlay')].pop()?.querySelector('.modal-x')?.click(); } } },
      icon(f.via === 'windows' ? 'server' : 'folder'),
      h('span.n', f.name),
      h('span.p', `${f.host !== f.name ? f.host + ' · ' : ''}${f.ip}${f.port && f.port !== 445 ? ':' + f.port : ''} · ${f.via === 'windows' ? 'Windows' : 'Bonjour'}`))));
  };
  const again = h('button.btn', { type: 'button', on: { click: search } }, icon('refresh'), t('Újrakeresés'));
  const done = modal({
    title: t('SMB szerverek a hálózaton'),
    body: h('div', status, list, h('div.row', { style: { marginTop: '10px' } }, again)),
    buttons: [{ label: t('Mégse'), value: null }],
  });
  search();
  await done;
  return pick;
}

/** Google sign-in in the browser; the backend waits for it to come back. */
async function googleSignIn(clientId, clientSecret) {
  let done = false;
  const wait = modal({
    title: t('Bejelentkezés: Google Drive'),
    body: h('div.od-device',
      h('p', t('A böngészőben megnyílt a Google bejelentkezési oldala. Jelentkezz be, és engedélyezd a hozzáférést; utána a FileStar magától folytatja.')),
      h('div.od-wait', icon('refresh', 'spin'), t('Várakozás a bejelentkezésre…'))),
    buttons: [{ label: t('Mégse'), value: null }],
  }).then(() => { if (!done) invoke('gdrive_sign_in_cancel').catch(() => {}); });
  try {
    const r = await invoke('gdrive_sign_in', { clientId, clientSecret });
    done = true;
    [...document.querySelectorAll('.overlay')].pop()?.querySelector('.modal-x')?.click();
    await wait;
    toast(t('Bejelentkezve: {0}', r.account), 'ok');
    return r;
  } catch (e) {
    done = true;
    [...document.querySelectorAll('.overlay')].pop()?.querySelector('.modal-x')?.click();
    if (String(e) !== 'CANCELLED') toast(friendly(e), 'err');
    return null;
  }
}

async function oneDriveSignIn(clientId) {
  clientId = (clientId || '').trim();
  if (!clientId) { toast(t('Előbb add meg fent az Azure alkalmazás (client) azonosítóját.'), 'err'); return null; }
  let dc;
  try { dc = await busy(() => invoke('onedrive_device_start', { clientId })); }
  catch (e) { toast(friendly(e), 'err'); return null; }
  let stop = false;
  const msg = h('div.od-wait', icon('refresh', 'spin'), t('Várakozás a bejelentkezésre…'));
  const p = modal({
    title: t('Bejelentkezés: Microsoft OneDrive'),
    body: h('div.od-device',
      h('p', t('Nyisd meg a Microsoft bejelentkezési oldalát, és add meg ezt a kódot:')),
      h('div.od-code', dc.user_code),
      h('div.row',
        h('button.btn.primary', { type: 'button', on: { click: () => { navigator.clipboard.writeText(dc.user_code).catch(() => {}); invoke('open_url', { url: dc.verification_uri }); } } }, icon('globe'), t('Kód másolása és az oldal megnyitása')),
        h('span.p', dc.verification_uri)),
      msg),
    buttons: [{ label: t('Mégse'), value: null }],
  }).then(() => { stop = true; return null; });
  const started = Date.now();
  const poll = (async () => {
    while (!stop && Date.now() - started < dc.expires_in * 1000) {
      await new Promise((r) => setTimeout(r, Math.max(2, dc.interval) * 1000));
      if (stop) return null;
      try {
        const r = await invoke('onedrive_device_poll', { clientId, deviceCode: dc.device_code });
        if (r.status === 'ok') { stop = true; return r; }
      } catch (e) { msg.replaceChildren(icon('info'), friendly(e)); return null; }
    }
    return null;
  })();
  const r = await Promise.race([p, poll]);
  if (r) { [...document.querySelectorAll('.overlay')].pop()?.querySelector('.modal-x')?.click(); toast(t('Bejelentkezve: {0}', r.account), 'ok'); }
  return r;
}

async function quickConnect() {
  const v = await formDlg(t('Gyors kapcsolódás'), [
    { name: 'protocol', label: t('Protokoll'), type: 'select', value: uiGet('fs.quickProto') || 'sftp', options: Object.entries(PROTOS).filter(([k]) => isServer(k)).map(([k, x]) => ({ value: k, label: x.label })) },
    { name: 'host', label: t('Szerver'), placeholder: 'example.com', value: uiGet('fs.quickHost') || '' },
    { name: 'port', label: t('Port (üres = alapértelmezett)'), type: 'number', value: '' },
    { name: 'user', label: t('Felhasználónév'), value: uiGet('fs.quickUser') || '' },
    { name: 'password', label: t('Jelszó'), type: 'password' },
    { name: 'save', label: t('Mentés az Oldalkezelőbe'), type: 'checkbox', value: false },
  ], t('Kapcsolódás'));
  if (!v || !v.host.trim()) return;
  uiSet('fs.quickProto', v.protocol); uiSet('fs.quickHost', v.host.trim()); uiSet('fs.quickUser', v.user.trim());
  const s = { ...blankSite(v.protocol), name: v.host.trim(), host: v.host.trim(), port: +v.port || 0, user: v.user.trim(), password: v.save ? v.password : '' };
  if (v.save) { S.sites.push(s); await saveSites(); }
  const tab = openTab({ ...s }, { connect: false });
  connectTab(tab, null, v.password);
}

// ───────────────────────── settings ─────────────────────────

async function settingsDlg(startTab) {
  const s = S.settings;
  const els = {};
  const fld = (name, label, el, note, full) => { els[name] = el; return h('label.field' + (full ? '.full' : ''), h('span', label), el, note ? h('span.note', note) : null); };
  const sel = (opts, val) => { const e = h('select.inp', opts.map(([v, l]) => h('option', { value: v }, l))); e.value = val; return e; };
  const chk = (name, label, val) => { const e = h('input', { type: 'checkbox', checked: !!val }); els[name] = e; return h('label.chk.full', e, label); };
  const updCheck = h('input', { type: 'checkbox', checked: s.update_check !== false });
  const updServer = h('input.inp', { value: s.update_server || '', placeholder: 'https://www.c64va.pro/', spellcheck: 'false' });
  // checks the address, saves it, then looks for a new version there
  const saveUpdServer = async () => {
    try { await invoke('update_server_check', { url: updServer.value }); }
    catch (e) { toast(String(e), 'err'); return; }
    S.settings.update_server = updServer.value.trim();
    await saveSettings();
    checkForAppUpdate();
  };
  // ── AI (same as GitStar / DiffStar / NoteStar) + on/off switch ──
  const aiEnabled = h('input', { type: 'checkbox', checked: !!s.ai_enabled });
  const models = ['claude-opus-5-5', 'claude-sonnet-5-5', 'claude-haiku-5-5', 'claude-fable-5-2'];
  const modelSel = sel([...models.map((m) => [m, m]), ['custom', t('Egyéb…')]], models.includes(s.ai_model) ? s.ai_model : 'custom');
  const customModel = h('input.inp', { value: models.includes(s.ai_model) ? '' : s.ai_model, placeholder: 'model id', style: { display: models.includes(s.ai_model) ? 'none' : '' } });
  modelSel.addEventListener('change', () => (customModel.style.display = modelSel.value === 'custom' ? '' : 'none'));
  const key = h('input.inp', { type: 'password', value: s.anthropic_api_key || '', placeholder: 'sk-ant-…', spellcheck: 'false' });
  const dsModels = ['deepseek-flash', 'deepseek-v4-pro'];
  const dsModel = s.deepseek_model || 'deepseek-flash';
  const dsKey = h('input.inp', { type: 'password', value: s.deepseek_api_key || '', placeholder: 'sk-…', spellcheck: 'false' });
  const dsModelSel = sel([...dsModels.map((m) => [m, m]), ['custom', t('Egyéb…')]], dsModels.includes(dsModel) ? dsModel : 'custom');
  const dsCustom = h('input.inp', { value: dsModels.includes(dsModel) ? '' : dsModel, placeholder: 'model id', style: { display: dsModels.includes(dsModel) ? 'none' : '' } });
  dsModelSel.addEventListener('change', () => (dsCustom.style.display = dsModelSel.value === 'custom' ? '' : 'none'));
  const providerSel = sel([['anthropic', 'Anthropic Claude (API key)'], ['claude-cli', t('Claude Code CLI (saját bejelentkezés)')], ['deepseek', 'DeepSeek'], ['ollama', t('Ollama (helyi modell)')]], s.ai_provider || 'anthropic');
  const cliPath = h('input.inp', { value: s.claude_cli_path || '', placeholder: t('üres = megkeresi (PATH, ~/.local/bin, Homebrew, npm)'), spellcheck: 'false' });
  const cliField = h('label.field.full', h('span', t('Claude CLI útvonala')), cliPath,
    h('span.note', t('A telepített Claude Code CLI-t (claude) futtatja a saját bejelentkezéseddel, így itt nem kell API kulcs. Bejelentkezés: futtasd egyszer a „claude” parancsot egy terminálban.')));
  const keyField = h('label.field.full', h('span', t('Anthropic API kulcs')), key, h('span.note', t('A kulcs a FileStar beállításfájljában tárolódik ezen a gépen. Kulcs: console.anthropic.com')));
  const claudeBox = h('div.settings-sub.full', keyField, cliField,
    h('label.field', h('span', t('Modell')), modelSel, customModel, h('span.note', t('Alapértelmezés: claude-opus-5-5. Gyorsabb/olcsóbb: claude-haiku-5-5.'))));
  const dsBox = h('div.settings-sub.full',
    h('label.field.full', h('span', t('DeepSeek API kulcs')), dsKey, h('span.note', t('A kulcs a FileStar beállításfájljában tárolódik ezen a gépen. Kulcs: platform.deepseek.com'))),
    h('label.field', h('span', t('Modell')), dsModelSel, dsCustom, h('span.note', t('Alapértelmezés: deepseek-flash. Erősebb: deepseek-v4-pro.'))));
  const syncProvider = () => {
    const ds = providerSel.value === 'deepseek', cli = providerSel.value === 'claude-cli';
    claudeBox.style.display = ds ? 'none' : ''; dsBox.style.display = ds ? '' : 'none';
    keyField.style.display = cli ? 'none' : ''; cliField.style.display = cli ? '' : 'none';
  };
  providerSel.addEventListener('change', syncProvider);
  syncProvider();
  // ── Ollama (local model) ──
  const olUrl = h('input.inp', { value: s.ollama_url || '', placeholder: 'http://localhost:11434', spellcheck: 'false' });
  const olSaved = s.ollama_model || '';
  const olModelSel = h('select.inp', h('option', { value: 'custom' }, t('Egyéb…')));
  const olCustom = h('input.inp', { value: olSaved, placeholder: 'qwen3:30b-a3b', spellcheck: 'false' });
  olModelSel.value = 'custom';
  olModelSel.addEventListener('change', () => (olCustom.style.display = olModelSel.value === 'custom' ? '' : 'none'));
  const olModel = () => (olModelSel.value === 'custom' ? olCustom.value.trim() : olModelSel.value);
  const olCtxs = [[8192, '8K'], [16384, '16K'], [32768, '32K'], [65536, '64K'], [131072, '128K']];
  const olCtxVal = String(s.ollama_ctx || 32768);
  const olCtx = sel([...olCtxs.map(([v, l]) => [String(v), l + ' token']), ...(olCtxs.some(([v]) => String(v) === olCtxVal) ? [] : [[olCtxVal, olCtxVal + ' token']])], olCtxVal);
  const olInfo = h('span.note', '');
  let olLoaded = false;
  const olLoad = async () => {
    olLoaded = true;
    const want = olModel() || olSaved;
    olInfo.className = 'note';
    olInfo.textContent = t('Modellek lekérdezése…');
    try {
      const list = await invoke('ollama_models', { url: olUrl.value.trim() });
      olModelSel.replaceChildren(...list.map((m) => h('option', { value: m }, m)), h('option', { value: 'custom' }, t('Egyéb…')));
      olModelSel.value = list.includes(want) ? want : (!want && list.length ? list[0] : 'custom');
      if (olModelSel.value === 'custom') olCustom.value = want;
      olCustom.style.display = olModelSel.value === 'custom' ? '' : 'none';
      olInfo.textContent = list.length ? t('{0} telepített modell.', list.length) : t('Nincs telepített modell. Telepítés terminálból, pl.: ollama pull qwen3');
      olInfo.className = 'note' + (list.length ? ' ok' : ' err');
    } catch (e) {
      olInfo.textContent = '✗ ' + e;
      olInfo.className = 'note err';
    }
  };
  const olRefresh = h('button.btn', { type: 'button', on: { click: (e) => { e.preventDefault(); olLoad(); } } }, t('Frissítés'));
  olUrl.addEventListener('change', olLoad);
  const olBox = h('div.settings-sub.full',
    h('label.field.full', h('span', t('Ollama szerver')), olUrl,
      h('span.note', t('Az Ollama ezen a gépen (vagy a helyi hálózaton) futtatja a modellt: nem kell API kulcs, nincs költség, és a szöveg nem hagyja el a gépet. Letöltés: ollama.com'))),
    h('label.field', h('span', t('Modell')), h('div', { style: { display: 'flex', gap: '6px' } }, olModelSel, olRefresh), olCustom, olInfo),
    h('label.field', h('span', t('Kontextus ablak')), olCtx,
      h('span.note', t('Ennyi szöveget lát egyszerre a modell. Nagyobb = hosszabb diff / dokumentum, de több memória és lassabb.'))));
  const syncOllama = () => {
    const ol = providerSel.value === 'ollama';
    olBox.style.display = ol ? '' : 'none';
    if (ol) { claudeBox.style.display = 'none'; dsBox.style.display = 'none'; if (!olLoaded) olLoad(); }
  };
  providerSel.addEventListener('change', syncOllama);
  syncOllama();
  // ai_test arguments when Ollama is chosen (the server address goes as apiKey)
  const olTestArgs = () => (providerSel.value === 'ollama' ? { provider: 'ollama', apiKey: olUrl.value.trim(), model: olModel() } : null);
  const aiTestOut = h('span.note', '');
  const aiTestBtn = h('button.btn', { type: 'button', on: { click: async () => {
    const ds = providerSel.value === 'deepseek', cli = providerSel.value === 'claude-cli';
    const apiKey = (ds ? dsKey.value : cli ? cliPath.value : key.value).trim();
    const model = ds ? (dsModelSel.value === 'custom' ? dsCustom.value.trim() || 'deepseek-flash' : dsModelSel.value)
      : (modelSel.value === 'custom' ? customModel.value.trim() || 'claude-opus-5-5' : modelSel.value);
    if (!apiKey && !cli && !olTestArgs()) { aiTestOut.className = 'note err'; aiTestOut.textContent = '✗ ' + t('Nincs megadva API kulcs.'); return; }
    aiTestBtn.disabled = true;
    aiTestOut.className = 'note';
    aiTestOut.textContent = t('Tesztelés…');
    try { aiTestOut.textContent = '✓ ' + (await invoke('ai_test', olTestArgs() || { provider: providerSel.value, apiKey, model })); aiTestOut.className = 'note ok'; }
    catch (e) { aiTestOut.textContent = '✗ ' + e; aiTestOut.className = 'note err'; }
    finally { aiTestBtn.disabled = false; }
  } } }, t('Teszt'));
  const aiBox = h('div.settings-grid.full.ai-box',
    h('label.field.full', h('span', t('AI szolgáltató')), h('div', { style: { display: 'flex', gap: '6px' } }, providerSel, aiTestBtn), aiTestOut),
    claudeBox, dsBox, olBox,
    fld('ai_language', t('AI válaszok nyelve'), sel([['hu', t('Magyar')], ['en', 'English']], s.ai_language || 'hu')),
    h('div.note.full', t('Az AI csak akkor kap adatot, ha te kéred (AI elemzés gomb): a két összevetett mappa fájllistáját küldi el a választott szolgáltatónak – neveket, méreteket, dátumokat, a fájlok tartalmát nem. Összefoglalja, mi változott, melyik oldal újabb, mire figyelj, és mit érdemes fel- vagy letölteni.')));
  const syncAi = () => aiBox.classList.toggle('off', !aiEnabled.checked);
  aiEnabled.addEventListener('change', syncAi);
  syncAi();

  const hdfPath = h('input.inp', { value: s.hdfmonkey || '', placeholder: t('üres = a FileStarral telepített'), spellcheck: 'false' });
  const browseHdf = async () => {
    try { const p = await invoke('plugin:dialog|open', { options: { multiple: false, title: t('hdfmonkey program') } }); if (p) hdfPath.value = Array.isArray(p) ? p[0] : p; } catch (e) { toast(e, 'err'); }
  };

  const tabs = [
    ['general', t('Általános'), h('div.settings-grid',
      fld('ui_language', t('Felület nyelve'), sel([['auto', t('Automatikus (rendszer)')], ['hu', 'Magyar'], ['en', 'English']], s.ui_language || 'auto')),
      fld('overwrite', t('Ha a célfájl már létezik'), sel([['ask', t('Kérdezzen')], ['overwrite', t('Felülírás')], ['newer', t('Csak ha újabb')], ['skip', t('Kihagyás')]], s.overwrite || 'ask')),
      fld('parallel', t('Párhuzamos átvitelek kapcsolatonként'), sel([1, 2, 3, 4, 6, 8].map((n) => [String(n), String(n)]), String(s.parallel || 2)), t('FTP-nél mindegyik saját kapcsolatot nyit.')),
      fld('timeout', t('Hálózati időkorlát (másodperc)'), h('input.inp', { type: 'number', min: 5, max: 600, value: s.timeout || 30 }), t('Ennyi ideig vár a kapcsolódásra, illetve egy elakadt átvitelre (5–600). Lassú szervernél növeld.')),
      h('div.field.full', h('span', t('hdfmonkey program')), h('div', { style: { display: 'flex', gap: '6px' } }, hdfPath,
        h('button.btn', { type: 'button', on: { click: browseHdf } }, t('Tallózás…'))),
        h('span.note', t('A ZX Spectrum Next SD képfájlokhoz. A változás a következő kapcsolódáskor lép életbe.'))),
      chk('show_hidden', t('Rejtett fájlok megjelenítése (.pont kezdetű nevek)'), s.show_hidden),
      chk('confirm_delete', t('Megerősítés törlés előtt'), s.confirm_delete !== false))],
    ['look', t('Megjelenés'), h('div.settings-grid',
      fld('theme', t('Téma'), sel([['dark', t('Sötét')], ['light', t('Világos')], ['ai', 'Neon'], ['retro', t('Retró (8 bites)')], ['modern', t('Modern (üveg)')], ['modern-dark', t('Modern sötét (üveg)')], ['system', t('Rendszer szerint')]], s.theme || 'dark')),
      fld('font_size', t('Betűméret'), h('input.inp', { type: 'number', min: 10, max: 20, value: s.font_size || 13 })),
      fld('zoom', t('Nagyítás'), sel(ZOOMS.map((z) => [String(z), Math.round(z * 100) + '%']), String(ZOOMS.includes(s.zoom) ? s.zoom : 1)), t('Gyorsan: Ctrl + / Ctrl − / Ctrl 0, vagy Ctrl + egérgörgő.')))],
    ['ai', 'AI', h('div.settings-grid',
      h('label.chk.full.ai-switch', aiEnabled, h('b', t('AI funkciók bekapcsolása'))),
      h('div.note.full', t('Kikapcsolva a FileStar semmilyen AI szolgáltatóhoz nem fordul, és az AI gomb sem látszik.')),
      aiBox)],
    ['update', t('Frissítések'), h('div.settings-grid',
      h('label.chk.full', updCheck, t('Új verzió keresése induláskor')),
      h('label.field.full', h('span', t('Frissítési szerver')), h('div', { style: { display: 'flex', gap: '6px' } }, updServer,
        h('button.btn', { type: 'button', on: { click: () => saveUpdServer() } }, t('Keresés most'))),
        h('span.note', t('Elég a szerver címe (pl. https://www.c64va.pro/), a FileStar a downloads/FileStar/ mappában keresi a telepítőket. Más mappához add meg a teljes címét. Üres = alapértelmezett.'))))],
  ];
  const tabBtns = tabs.map(([id, label]) => h('button.stab', { type: 'button', 'data-label': label, on: { click: () => show(id) } }, label));
  const panes = h('div.settings-panes', ...tabs.map((x) => x[2]));
  const show = (id) => { tabs.forEach(([tid, , el], i) => { el.classList.toggle('on', tid === id); tabBtns[i].classList.toggle('on', tid === id); }); uiSet('fs.settingsTab', id); };
  // called from a button too: then the argument is the click event
  const want = (typeof startTab === 'string' && startTab) || uiGet('fs.settingsTab');
  show(tabs.some((x) => x[0] === want) ? want : 'general');
  const ok = await modal({ title: t('Beállítások'), wide: true, body: h('div.settings', h('div.settings-tabs', ...tabBtns), panes),
    buttons: [{ label: t('Mégse'), value: false }, { label: t('Mentés'), value: true, primary: true }] });
  if (!ok) return;
  Object.assign(S.settings, {
    ui_language: els.ui_language.value,
    overwrite: els.overwrite.value,
    parallel: +els.parallel.value || 2,
    timeout: Math.max(5, Math.min(600, Math.round(+els.timeout.value) || 30)),
    hdfmonkey: hdfPath.value.trim(),
    show_hidden: els.show_hidden.checked,
    confirm_delete: els.confirm_delete.checked,
    theme: els.theme.value,
    font_size: Math.max(10, Math.min(20, +els.font_size.value || 13)),
    zoom: +els.zoom.value || 1,
    update_check: updCheck.checked,
    ai_enabled: aiEnabled.checked,
    ai_provider: providerSel.value,
    claude_cli_path: cliPath.value.trim(),
    anthropic_api_key: key.value.trim(),
    ai_model: modelSel.value === 'custom' ? customModel.value.trim() || 'claude-opus-5-5' : modelSel.value,
    deepseek_api_key: dsKey.value.trim(),
    deepseek_model: dsModelSel.value === 'custom' ? dsCustom.value.trim() || 'deepseek-flash' : dsModelSel.value,
    ollama_url: olUrl.value.trim(),
    ollama_model: olModel(),
    ollama_ctx: +olCtx.value || 32768,
    ai_language: els.ai_language.value,
  });
  try { await invoke('update_server_check', { url: updServer.value }); S.settings.update_server = updServer.value.trim(); }
  catch (e) { toast(String(e), 'err'); }
  await saveSettings();
  applyLang(); applyTheme(); applyZoom();
  renderAll();
  for (const tab of S.tabs) { listPane(tab, 'local'); listPane(tab, 'remote'); }
}

async function aboutDlg() {
  await modal({
    title: t('Névjegy'),
    body: h('div.about',
      h('div.about-hero', h('div.about-logo', h('img', { src: 'img/icon.svg', alt: '' })), h('div.about-name', 'FileStar'), h('div.about-ver', 'v' + S.info.version),
      h('div.about-tag', t('FTP, FTPS, SFTP, SMB, Amazon S3 (és kompatibilis), Microsoft OneDrive és Google Drive kliens két panellel, átviteli sorral, mappa-összevetéssel, távoli szerkesztéssel és képek bélyegképeivel.'))),
    h('div.about-feats', [
      ['server', 'FTP / FTPS'], ['lock', 'SFTP'], ['bucket', 'Amazon S3'], ['drive', 'OneDrive'], ['cloud', 'Google Drive'], ['folder', 'SMB / Samba'],
      ['queue', t('Átviteli sor')], ['compare', t('Összevetés')], ['edit', t('Távoli szerkesztés')], ['image', t('Ikonok és bélyegképek')], ['globe', t('Magyar / English')],
    ].map(([ic, l]) => h('span.about-feat', icon(ic), l))),
    h('div.about-info', [
      [t('Verzió'), S.info.version || '?'],
      [t('Rendszer'), S.info.os || '?'],
      [t('Beállítások mappája'), S.info.config_dir || '?'],
    ].map(([k, v]) => [h('span.k', k), h('span.v', { title: v }, v)]),
      h('span.k', t('Weboldal')), h('span.v', h('a.about-link', { title: SITE_URL, on: { click: () => invoke('open_url', { url: SITE_URL }).catch((e) => toast(String(e), 'err')) } }, SITE_URL.replace(/^https:\/\//, '')))),
    h('div.about-foot', t('Rust + Tauri 2. A GitStar testvérprogramja.')),
    h('div.about-free', t('A FileStar ingyenes, MIT-licencű. Ha hasznos neked, egy kis adománnyal támogathatod a fejlesztést. Köszönöm!')),
    h('div.about-copy', '© 2026 Zsolt Tarczali')),
    buttons: [{ label: t('Vegyél nekem egy kávét'), value: 'donate' }, { label: t('Frissítések keresése'), value: 'update' },
      { label: t('Beállítások mappája'), value: 'folder' }, { label: t('Bezárás'), value: true, primary: true }],
  }).then((v) => {
    if (v === 'donate') openDonate();
    if (v === 'update') checkForAppUpdate();
    if (v === 'folder') invoke('reveal_path', { path: S.info.config_dir + (isWin() ? '\\settings.json' : '/settings.json') }).catch(() => {});
  });
}

// ── donation (same as GitStar: the button appears after 10 minutes of use) ──
const DONATE_URL = 'https://www.c64va.pro/register/donate.php';
const SITE_URL = 'https://www.c64va.pro/filestar.html';
function startDonationTimer() {
  let remaining = 10 * 60 * 1000;
  let started = null;
  let timer;
  const update = () => {
    clearTimeout(timer);
    if (started !== null) remaining -= performance.now() - started;
    started = null;
    if (remaining <= 0) {
      S.donationVisible = true;
      window.removeEventListener('focus', update);
      window.removeEventListener('blur', update);
      document.removeEventListener('visibilitychange', update);
      renderToolbar();
    } else if (!document.hidden && document.hasFocus()) {
      started = performance.now();
      timer = setTimeout(update, remaining);
    }
  };
  window.addEventListener('focus', update);
  window.addEventListener('blur', update);
  document.addEventListener('visibilitychange', update);
  update();
}

function openDonate() {
  invoke('open_url', { url: `${DONATE_URL}?lang=${getLang() === 'hu' ? 'hu' : 'en'}` }).catch((e) => toast(String(e), 'err'));
}

// ── self-update (same flow as GitStar) ──
// The newest installer is looked up in the download folder (Settings → Update);
// "Install now" downloads it with a progress bar, starts it and FileStar restarts.

let updBusy = false;

function updateDlgEls() {
  let ov = document.getElementById('update-ov');
  if (ov) return ov.els;
  const els = {
    title: h('div.modal-h'), msg: h('div.desc.update-msg'),
    bar: h('div.update-bar-fill'), text: h('div.update-progress-text'),
    skip: h('button.btn', t('Kihagyom ezt a verziót')),
    close: h('button.btn', t('Bezárás')),
    install: h('button.btn.primary', icon('download'), t('Telepítés most')),
  };
  els.prog = h('div.update-progress', h('div.update-bar', els.bar), els.text);
  ov = h('div.overlay#update-ov',
    h('div.modal.update-dlg', els.title, h('div.modal-b', els.msg, els.prog), h('div.modal-f', els.skip, els.close, els.install)));
  ov.els = els;
  const shut = () => { if (!updBusy) { ov.remove(); document.removeEventListener('keydown', onKey, true); } };
  function onKey(e) { if (e.key === 'Escape') { e.stopPropagation(); e.preventDefault(); } }
  els.close.addEventListener('click', shut);
  els.skip.addEventListener('click', () => {
    S.settings.update_skip = S.update?.latestVersion || '';
    saveSettings();
    shut();
  });
  els.install.addEventListener('click', () => installUpdate());
  document.addEventListener('keydown', onKey, true);
  document.body.append(ov);
  return els;
}

/** state: null = hidden, -1 = indeterminate (animated), 0..100 = percent */
function updateProgress(state, label = '') {
  const els = updateDlgEls();
  els.prog.style.display = state === null ? 'none' : '';
  els.bar.classList.toggle('indet', state === -1);
  els.bar.style.width = state >= 0 ? state + '%' : '';
  els.text.textContent = label;
}

function updateShow({ title, msg, install = false, skip = false, closeLabel = t('Bezárás') }) {
  const els = updateDlgEls();
  els.title.textContent = title;
  els.msg.textContent = msg;
  els.install.style.display = install ? '' : 'none';
  els.skip.style.display = skip ? '' : 'none';
  els.close.textContent = closeLabel;
  els.close.disabled = false;
  if (!install) updateProgress(null);
}

function updateShowAvailable() {
  const u = S.update;
  if (!u?.updateAvailable) return;
  updateShow({ title: t('Új verzió érhető el'),
    msg: t('Elérhető a FileStar {0} (most: {1}). Letöltöm és telepítem? A FileStar a telepítés után újraindul.', u.latestVersion, u.currentVersion),
    install: true, skip: true, closeLabel: t('Később') });
  updateProgress(null);
}

async function checkForAppUpdate({ silent = false } = {}) {
  if (updBusy) return;
  if (!silent) { updateShow({ title: t('Frissítések keresése'), msg: t('Új verzió keresése…') }); updateProgress(-1); }
  updBusy = true;
  let info;
  try { info = await invoke('check_for_update'); }
  catch (e) {
    updBusy = false;
    if (!silent) updateShow({ title: t('Frissítések keresése'), msg: t('A frissítés ellenőrzése nem sikerült: {0}', String(e)) });
    return;
  }
  updBusy = false;
  S.update = info;
  renderStatus();
  if (!info?.supported) { if (!silent) updateShow({ title: t('Frissítések keresése'), msg: t('Ezen a platformon nincs automatikus frissítés.') }); return; }
  if (!info.updateAvailable) { if (!silent) updateShow({ title: t('Frissítések keresése'), msg: t('A FileStar naprakész (v{0}).', info.currentVersion) }); return; }
  if (silent && (S.settings.update_skip === info.latestVersion || document.querySelector('.overlay'))) return;
  updateShowAvailable();
}

async function installUpdate() {
  const u = S.update;
  if (updBusy || !u?.updateAvailable) return;
  const running = S.queue.filter((j) => j.status === 'running' || j.status === 'queued').length;
  if (running && !(await confirmDlg(t('Telepítés most'), t('{0} átvitel még fut vagy várakozik. Biztosan frissítesz most? Ezek megszakadnak.', running), t('Telepítés most')))) return;
  const els = updateDlgEls();
  updBusy = true;
  els.install.style.display = 'none';
  els.skip.style.display = 'none';
  els.close.disabled = true;
  els.msg.textContent = t('A FileStar {0} letöltése…', u.latestVersion);
  updateProgress(-1);
  let unlisten = null;
  try {
    const mb = (n) => (n / 1048576).toFixed(1);
    unlisten = await listen('update-download-progress', ({ payload: { received, total } }) => {
      if (total > 0) updateProgress(Math.min(100, Math.round((received * 100) / total)), `${mb(received)} / ${mb(total)} MB`);
      else updateProgress(-1, `${mb(received)} MB`);
    });
    const res = await invoke('download_and_install_update', { version: u.latestVersion });
    updateProgress(100);
    if (res.restarting) {
      els.msg.textContent = t('A telepítő elindult, a FileStar most bezárul és újraindul.');
    } else {
      updBusy = false;
      updateShow({ title: t('Új verzió érhető el'), msg: t('A telepítő megnyílt ({0}). Fejezd be a telepítést, majd indítsd újra a FileStart.', res.path) });
    }
  } catch (e) {
    updBusy = false;
    updateShow({ title: t('Új verzió érhető el'), msg: t('A frissítés nem sikerült: {0}', String(e)), install: true });
    updateProgress(null);
  } finally { unlisten?.(); }
}

// ───────────────────────── start ─────────────────────────

async function init() {
  S.settings = await invoke('get_settings');
  S.sites = await invoke('get_sites');
  S.local = await invoke('local_home');
  S.info = await invoke('app_info');
  initUiState(S.settings.ui || (S.settings.ui = {}), saveSettings);
  S.queueOpen = uiGet('fs.queueOpen') !== '0';
  applyLang(); applyTheme(); applyZoom();
  matchMedia('(prefers-color-scheme: dark)').addEventListener('change', () => { if (S.settings.theme === 'system') { applyTheme(); renderAll(); } });
  splitter(document.getElementById('queue-split'), document.getElementById('queue'), { vertical: false, min: 80, max: 700, invert: true, key: 'fs.queueHeight' });
  for (const id of S.settings.open_sites || []) {
    if (id.startsWith('local:')) {
      let v = {};
      try { v = JSON.parse(id.slice(6)); } catch {}
      const tab = openTab({ ...blankSite('local'), name: v.name || t('Helyi fájlok'), local_dir: v.l || '' }, { connect: false });
      tab.resume = v.r || null;
      connectTab(tab, null, '');
      continue;
    }
    if (id.startsWith('disk:')) {
      // the disk that was in the tab last; the site's own one when that file is gone
      let v = {};
      try { v = JSON.parse(id.slice(5)); } catch {}
      const base = S.sites.find((s) => s.id === v.site);
      if (!base) continue;
      const there = v.path && (await invoke('local_stat', { path: v.path }).catch(() => null))?.exists;
      if (there) openTab(imageSite(v.path), { baseSite: base.id }); else openTab(base);
      continue;
    }
    const site = S.sites.find((s) => s.id === id);
    if (!site) continue;
    // connect right away only when no password has to be asked
    const silent = site.password || ['onedrive', 'gdrive', 'sftp', 'nextsd', 'cbm', 'adf', 'local', 'ultimate', 'agon', 'next'].includes(site.protocol) || (site.protocol === 'smb' && !site.user.trim());
    openTab(site, { connect: !!silent });
  }
  if (S.tabs.length) S.active = 0;
  renderAll();
  aiUsageInit(() => renderStatus());
  startDonationTimer();
  listen('open-files', () => takeOpenFiles());
  // the Next left (BREAK, switched off, Wi-Fi) or called again
  listen('next-state', (ev) => {
    const { session, connected, text } = ev.payload;
    const tab = S.tabs.find((x) => x.session === session);
    if (!tab) return;
    if (connected) { toast(t('A Next kapcsolódott: {0}', text), 'ok'); listPane(tab, 'remote'); }
    else toast(t('{0}\nA FileStar tovább vár rá: írd be a Nexten: .sync5', text), 'err');
  });
  // a program on the Agon has ended (its prompt is back): it may have written files
  listen('agon-state', (ev) => {
    if (ev.payload.running) return;
    const tb = S.tabs.find((x) => x.session === ev.payload.session);
    if (tb) listPane(tb, 'remote');
  });
  takeOpenFiles();
  listen('upload-request', () => takeUploads());
  takeUploads();
  invoke('ui_ready').catch(() => {});
  // quiet update check a little after startup (Settings → Update)
  if (S.settings.update_check !== false) setTimeout(() => checkForAppUpdate({ silent: true }), 4000);
}

init().catch((e) => { document.body.textContent = 'FileStar: ' + e; invoke('ui_ready').catch(() => {}); });
