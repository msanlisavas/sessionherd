// Everything that comes from sessions is put in as text, never as HTML.
import { html, render, useState, useEffect, useLayoutEffect, useRef, useMemo } from './preact.js';

// ---- State ----

let token = '';
let state = null;
let over = null;
let draw = () => {};
const ui = {
  page: 'overview', session: null, show: 'all', find: '', picked: new Set(), dialog: null, over: null, notes: [], palette: false, team: null, query: '', old: null, side: 'queue', project: null,
};
const set = change => { Object.assign(ui, change); draw(); };
/** Text that was typed but not sent, by conversation. */
const drafts = new Map();
/** What was sent and is not in the conversation yet. */
const sent = new Map();
const chats = new Map();

const PAGES = [
  ['overview', 'Overview', 'grid'], ['chats', 'Chats', 'chat'], ['notes', 'Notes', 'note'], ['usage', 'Usage', 'gauge'],
  ['accounts', 'Accounts', 'users'], ['keys', 'Keys', 'key'], ['history', 'History', 'history'],
];
const MODES = {
  manual: ['Ask first', 'Asks before it edits files or runs commands'],
  acceptEdits: ['Accept edits', 'Edits files without asking, asks for commands'],
  plan: ['Plan', 'Reads and plans, changes nothing'],
  auto: ['Auto', 'Goes on by itself, and risky steps are checked first'],
  bypassPermissions: ['Skip all checks', 'Never asks. Only where nothing can break'],
};
const modeName = m => MODES[m]?.[0] || m || 'Mode';

const many = (n, what) => `${n} ${what}${n === 1 ? '' : 's'}`;
const size = b => b < 1e9 ? `${Math.ceil(b / 1e6)} MB` : `${(b / 1e9).toFixed(1)} GB`;
const amount = n => n >= 1e6 ? `${(n / 1e6).toFixed(1)}M` : n >= 1000 ? `${Math.round(n / 1000)}k` : String(n);
const cx = (...all) => all.filter(Boolean).join(' ');

function ago(at) {
  if (!at) return '';
  const s = Math.max(0, (Date.now() - at) / 1000);
  if (s < 60) return 'now';
  if (s < 3600) return `${Math.floor(s / 60)}m`;
  if (s < 86400) return `${Math.floor(s / 3600)}h`;
  return `${Math.floor(s / 86400)}d`;
}

function until(at) {
  const m = Math.max(1, Math.round((at * 1000 - Date.now()) / 60000));
  if (m < 60) return `${m} min`;
  if (m < 48 * 60) return `${Math.floor(m / 60)} h ${m % 60} min`;
  return many(Math.round(m / 1440), 'day');
}

const live = s => s.group === 'needs' || s.group === 'open';
const shut = s => s.group === 'cut' || s.group === 'closed';
const busy = s => live(s) && s.group !== 'needs' && (s.status === 'working' || s.status === 'background');
const kindOf = s => s.group === 'needs' ? 'needs' : busy(s) ? 'busy' : live(s) ? 'idle' : s.group;
const keyOf = s => s.session || s.tab;
const nameOf = s => s.title || s.folder;
const current = () => state?.sessions.find(s => keyOf(s) === ui.session) || (ui.old && keyOf(ui.old) === ui.session ? ui.old : undefined);
const teams = () => [...new Set(state.sessions.map(s => s.team).filter(Boolean))].sort((a, b) => a.localeCompare(b));

// ---- Talking to sherd ----

const ask = (path, options = {}) => fetch(path, { ...options, headers: { 'X-Sherd': token } });

async function read(what) {
  const answer = await ask('/data?' + what);
  if (!answer.ok) throw new Error('sherd did not answer');
  return answer.json();
}

let notes = 0;
function note(text, bad) {
  const one = { id: ++notes, text, bad };
  set({ notes: [...ui.notes.slice(-2), one] });
  setTimeout(() => set({ notes: ui.notes.filter(n => n !== one) }), bad ? 10000 : 4500);
}

/** Does something and says what happened. The answer if it worked, or null. */
async function run(job, quiet) {
  let result;
  try {
    result = await (await ask('/do', { method: 'POST', body: JSON.stringify(job) })).json();
  } catch {
    result = { error: 'sherd does not answer. It may have been closed in its terminal.' };
  }
  if (result.error) note(result.error[0].toUpperCase() + result.error.slice(1), true);
  else if (!quiet && result.note) note(result.note);
  return result.error ? null : result.note || ' ';
}

async function listen() {
  let failed = 0;
  while (failed < 4) {
    try {
      const answer = await ask('/events');
      if (!answer.ok) break;
      const reader = answer.body.pipeThrough(new TextDecoderStream()).getReader();
      let rest = '';
      for (;;) {
        const { value, done } = await reader.read();
        if (done) break;
        const lines = (rest + value).split('\n');
        rest = lines.pop();
        const last = lines.filter(Boolean).pop();
        failed = 0;
        if (last) arrived(JSON.parse(last));
      }
    } catch { /* tried again below */ }
    failed++;
    await new Promise(done => setTimeout(done, 700));
  }
  over = ['sherd has ended', 'Your sessions keep running. To open this page again, type this in a terminal:'];
  tell();
  draw();
}

/** A session that is being started here, so that the page can go to it. */
let expected = null;

function arrived(now) {
  const before = state;
  state = now;
  const tabs = new Set(now.sessions.map(s => s.tab));
  for (const tab of ui.picked) if (!tabs.has(tab)) ui.picked.delete(tab);
  if (expected) {
    const s = now.sessions.find(s => live(s) && !expected.known.has(keyOf(s)));
    if (s) { ui.session = keyOf(s); ui.page = 'chats'; expected = null; }
    else if (Date.now() > expected.end) expected = null;
  }
  // /clear and /resume give a tab another conversation: stay with the tab.
  if (ui.session && !now.sessions.some(s => keyOf(s) === ui.session)) {
    const tab = before?.sessions.find(s => keyOf(s) === ui.session)?.tab;
    const same = tab && now.sessions.find(s => s.tab === tab);
    if (same) ui.session = keyOf(same);
  }
  for (const s of now.sessions) {
    const was = before?.sessions.find(b => keyOf(b) === keyOf(s));
    if (busy(s) || s.group === 'needs' || !live(s)) finished.delete(keyOf(s));
    else if (was && busy(was) && !looking()) finished.add(keyOf(s));
  }
  tell();
  draw();
}

// ---- The browser tab: what is going on, for when the page is not in front ----

const looking = () => !document.hidden && document.hasFocus();
const calm = matchMedia('(prefers-reduced-motion: reduce)');
/** Done since the page was last looked at. */
const finished = new Set();
const COLORS = { need: '#dc2626', done: '#16a34a', busy: '#2563eb' };
const icon = document.querySelector('link[rel=icon]');
const plain = icon.getAttribute('href');
const dot = color => plain.replace('%3C/svg%3E', `%3Ccircle cx='22' cy='22' r='10' fill='${encodeURIComponent(color)}'/%3E%3C/svg%3E`);
const tab = { text: '', color: null, step: 0, ticker: null };

/** What the tab says, whether it is worth moving for, and the colour of its dot. */
function news() {
  if (over) return [over[0]];
  const all = state?.sessions || [];
  const names = list => list.map(nameOf).join(', ');
  const needs = all.filter(s => s.group === 'needs');
  const done = all.filter(s => finished.has(keyOf(s)));
  const parts = [needs.length && `${names(needs)} ${needs.length > 1 ? 'need' : 'needs'} you`, done.length && `${names(done)} ${done.length > 1 ? 'are' : 'is'} done`];
  if (needs.length || done.length) return [parts.filter(Boolean).join('. '), needs.length ? 'need' : 'done', true];
  const working = all.filter(busy);
  return working.length ? [`${names(working)} working`, 'busy'] : ['sherd'];
}

function show(href) {
  if (icon.getAttribute('href') !== href) icon.setAttribute('href', href);
}

function tick() {
  // One letter at a time, around and around. Browsers cut off normal spaces at the start.
  const letters = [...`${tab.text}   \u2022   `];
  const at = Math.max(0, tab.step - 6) % letters.length;
  document.title = [...letters.slice(at), ...letters.slice(0, at)].join('').replaceAll(' ', '\u00a0');
  show(tab.step % 4 < 2 ? dot(COLORS[tab.color]) : plain);
  tab.step++;
}

function tell() {
  if (looking()) finished.clear();
  const [text, color, moves] = news();
  if (text !== tab.text) tab.step = 0;
  Object.assign(tab, { text, color });
  if (moves && !looking() && !calm.matches) {
    if (tab.ticker) return;
    tab.ticker = new Worker('tick.js');
    tab.ticker.onmessage = tick;
    return;
  }
  tab.ticker?.terminate();
  tab.ticker = null;
  tab.step = 0;
  document.title = text;
  show(color ? dot(COLORS[color]) : plain);
}
for (const what of ['focus', 'blur']) addEventListener(what, tell);
document.addEventListener('visibilitychange', tell);

let used = 0;
/** A queue goes on at once if the person types here and not in a terminal. */
function inUse() {
  if (!token || Date.now() - used < 4000) return;
  used = Date.now();
  ask('/used', { method: 'POST' }).catch(() => {});
}
for (const what of ['keydown', 'pointerdown', 'pointermove']) document.addEventListener(what, inUse, { passive: true });

const openChat = s => { set({ page: 'chats', session: keyOf(s), palette: false }); };

const rename = s => set({ palette: false, dialog: {
  title: 'Rename session', about: 'The name is also used in Claude Code. A terminal that is open shows it after the next restart.', button: 'Rename',
  fields: [{ id: 'name', label: 'Name', value: s.name || '', hint: s.title }], run: f => run({ do: 'rename', tab: s.tab, name: f.name }),
} });

async function send(list, text, more = {}) {
  if (!ready()) return false;
  // The same as in Claude Code, but nothing has to restart for it.
  const name = list.length === 1 && text?.match(/^\/rename\s+(\S.*)$/s)?.[1];
  if (name) return await run({ do: 'rename', tab: list[0].tab, name }) !== null;
  const [up, down] = [list.filter(live), list.filter(shut)];
  for (const s of list) {
    const all = sent.get(keyOf(s)) || [];
    if (text) sent.set(keyOf(s), [...all, { text, at: Date.now() }]);
  }
  draw();
  const results = [
    up.length && await run({ do: 'send', tabs: up.map(s => s.tab), message: text, now: true, ...more }, true),
    down.length && await run({ do: 'open', tabs: down.map(s => s.tab), carryOn: false, message: text }, true),
  ];
  const good = results.every(r => r !== null);
  if (!good || /skipped/.test(results[0] || '')) {
    for (const s of list) sent.delete(keyOf(s));
    if (good) note(results[0], true);
    draw();
    return false;
  }
  if (list.length > 1) note(`Sent to ${many(list.length, 'session')}`);
  return true;
}

/** Changes the mode, model or effort. */
/** A tab goes on with the sherd it was opened with. For what that one cannot do, the session gets a new tab. */
function renew(list, what, { mode, carryOn = true } = {}) {
  const one = list.length === 1;
  const [it, has] = one ? ['It', 'it has'] : ['They', 'they have'];
  const about = [
    what && `${it} ${one ? 'was' : 'were'} opened with an older sherd, which cannot ${what}.`,
    `${it} ${one ? 'closes and opens' : 'close and open'} again in a new terminal tab. The conversation is kept.`,
    list.some(busy) && (carryOn ? 'Claude is interrupted, and goes on in the new tab.' : 'Claude stops what it is doing.'),
    list.some(s => s.status === 'background') && `Commands that ${has} left running in the background end.`,
  ];
  sure(`Reopen ${one ? nameOf(list[0]) : many(list.length, 'session')}?`, about.filter(Boolean).join(' '), 'Reopen',
    () => run({ do: 'renew', tabs: list.map(s => s.tab), carryOn, mode: mode || '' }));
}
const older = (list, by) => list.filter(s => s.old >= by);

function change(list, field, value) {
  const names = { mode: modeName(value), model: value, effort: `${value} effort` };
  const go = async () => {
    // A session that waits for an answer cannot be restarted.
    const free = list.filter(s => live(s) && !s.waiting);
    if (!free.length) return note('Answer the open question first, then change this', true);
    const old = field === 'mode' ? older(free, 2) : [];
    // After this one the dialog is closed.
    if (old.length) setTimeout(() => renew(old, 'change the mode', { mode: value }));
    for (const s of old) free.splice(free.indexOf(s), 1);
    if (!free.length) return ' ';
    if (await run({ do: 'send', tabs: free.map(s => s.tab), [field]: value, now: true }, true)) {
      const later = free.filter(busy).length;
      note(`${free.length > 1 ? many(free.length, 'session') : nameOf(free[0])}: ${names[field]}${later ? ', once Claude is done' : ''}`);
    }
  };
  if (value === 'bypassPermissions') {
    return sure('Skip all checks?', 'Claude will run any command and change any file without asking. Auto mode also goes on by itself, but stops at risky steps.', 'Skip all checks', go);
  }
  return go();
}

const group = list => set({ dialog: {
  title: list.length > 1 ? `Group for ${many(list.length, 'session')}` : `Group for ${nameOf(list[0])}`, button: 'Save', about: 'For example a client or a project. You can then write to all of them at once.',
  fields: [{ id: 'name', label: 'Group', value: same(list, 'team') || '', hint: teams().join(', ') || 'Client A', optional: true, from: teams() }],
  run: f => run({ do: 'group', sessions: list.map(s => s.session).filter(Boolean), name: f.name }),
} });

const moveTo = (list, account) => older(list, 1).length ? renew(older(list, 1), 'move to another account') : sure(`Go on with the account ${account}?`,
  `The conversation is copied to ${account}. From then on that account can read all of it, and so can the administrators if it belongs to an organization.`, 'Move', () => run({ do: 'send', tabs: list.map(s => s.tab), account, now: true }));

async function stop(list) {
  const [old, free] = [older(list, 2), list.filter(s => s.old < 2)];
  if (free.length && await run({ do: 'send', tabs: free.map(s => s.tab), stop: true, now: true }, true)) note('Stopped');
  if (old.length) renew(old, 'stop Claude from here', { carryOn: false });
}

function close(list) {
  const working = list.filter(busy).length;
  const go = () => run({ do: 'close', tabs: list.map(s => s.tab) });
  if (!working) return go();
  sure(`Close ${list.length > 1 ? many(list.length, 'session') : nameOf(list[0])}?`,
    'Claude is still working. It stops now, and the conversation is kept.', 'Close', go);
}

const reopen = (list, carryOn) => {
  if (list.length === 1) expect();
  return run({ do: 'open', tabs: list.map(s => s.tab), carryOn });
};
const expect = () => { expected = { known: new Set(state.sessions.filter(live).map(keyOf)), end: Date.now() + 25000 }; };

// ---- Small parts ----

const ICONS = {
  mic: ['M12 2a3 3 0 0 0-3 3v7a3 3 0 0 0 6 0V5a3 3 0 0 0-3-3z', 'M19 10v2a7 7 0 0 1-14 0v-2', 'M12 19v3'],
  note: ['M16 3H5a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h14a2 2 0 0 0 2-2V8z', 'M15 3v6h6', 'M7 13h8', 'M7 17h5'],
  clip: ['m21.44 11.05-9.19 9.19a6 6 0 0 1-8.49-8.49l8.57-8.57A4 4 0 1 1 18 8.84l-8.59 8.57a2 2 0 0 1-2.83-2.83l8.49-8.48'],
  file: ['M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7z', 'M14 2v5h6'],
  grid: ['M3 4a1 1 0 0 1 1-1h5a1 1 0 0 1 1 1v5a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1zM14 4a1 1 0 0 1 1-1h5a1 1 0 0 1 1 1v5a1 1 0 0 1-1 1h-5a1 1 0 0 1-1-1zM14 15a1 1 0 0 1 1-1h5a1 1 0 0 1 1 1v5a1 1 0 0 1-1 1h-5a1 1 0 0 1-1-1zM3 15a1 1 0 0 1 1-1h5a1 1 0 0 1 1 1v5a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1z'],
  chat: ['M22 17a2 2 0 0 1-2 2H6.828a2 2 0 0 0-1.414.586l-2.202 2.202A.71.71 0 0 1 2 21.286V5a2 2 0 0 1 2-2h16a2 2 0 0 1 2 2z'],
  gauge: ['m12 14 4-4', 'M3.34 19a10 10 0 1 1 17.32 0'],
  users: ['M16 21v-2a4 4 0 0 0-4-4H6a4 4 0 0 0-4 4v2', 'M16 3.128a4 4 0 0 1 0 7.744', 'M22 21v-2a4 4 0 0 0-3-3.87', 'M9 3a4 4 0 1 0 0 8 4 4 0 0 0 0-8'],
  key: ['M2.586 17.414A2 2 0 0 0 2 18.828V21a1 1 0 0 0 1 1h3a1 1 0 0 0 1-1v-1a1 1 0 0 1 1-1h1a1 1 0 0 0 1-1v-1a1 1 0 0 1 1-1h.172a2 2 0 0 0 1.414-.586l.814-.814a6.5 6.5 0 1 0-4-4z', 'M16.5 7.5h.01'],
  history: ['M3 12a9 9 0 1 0 9-9 9.75 9.75 0 0 0-6.74 2.74L3 8', 'M3 3v5h5', 'M12 7v5l4 2'],
  plus: ['M5 12h14', 'M12 5v14'],
  pencil: ['M21.174 6.812a1 1 0 0 0-3.986-3.987L3.842 16.174a2 2 0 0 0-.5.83l-1.321 4.352a.5.5 0 0 0 .623.622l4.353-1.32a2 2 0 0 0 .83-.497z', 'm15 5 4 4'],
  search: ['m21 21-4.34-4.34', 'M11 3a8 8 0 1 0 0 16 8 8 0 0 0 0-16'],
  up: ['m5 12 7-7 7 7', 'M12 19V5'],
  later: ['m19 12-7 7-7-7', 'M12 5v14'],
  stop: ['M7 7h10v10H7z'],
  x: ['M18 6 6 18', 'm6 6 12 12'],
  check: ['M20 6 9 17l-5-5'],
  down: ['m6 9 6 6 6-6'],
  right: ['m9 18 6-6-6-6'],
  back: ['m15 18-6-6 6-6'],
  more: ['M12 12h.01', 'M19 12h.01', 'M5 12h.01'],
  moon: ['M20.985 12.486a9 9 0 1 1-9.473-9.472c.405-.022.617.46.402.803a6 6 0 0 0 8.268 8.268c.344-.215.825-.004.803.401'],
  save: ['m19 21-7-4-7 4V5a2 2 0 0 1 2-2h10a2 2 0 0 1 2 2z'],
  folder: ['M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z'],
};
const Icon = ({ name, c = 'size-4' }) => html`<svg class=${cx('shrink-0', c)} viewBox="0 0 24 24" fill="none" stroke="currentColor"
  stroke-width=${name === 'more' ? 3 : 1.8} stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${ICONS[name].map(d => html`<path d=${d} />`)}</svg>`;

const DOTS = { needs: 'bg-need', busy: 'bg-busy animate-pulse', idle: 'bg-good', cut: 'border-2 border-need', closed: 'border-2 border-line', outside: 'border-2 border-dim' };
const Dot = ({ s }) => html`<span class=${cx('inline-block size-2 shrink-0 rounded-full', DOTS[kindOf(s)])} />`;

const limitText = s => {
  const left = s.limit.until * 1000 > Date.now() ? until(s.limit.until) : '';
  if (s.limit.handled) return left ? `Limit reached, goes on in ${left}` : 'Limit reached, goes on in a moment';
  return left ? `Limit reached, resets in ${left}` : 'Limit reached';
};
/** Why a message waits next to a background command. Without a restart, which would end it, sherd has to type. */
const HELD = {
  prompt: 'Something is written in its terminal. Claude gets this once the prompt there is empty',
  change: 'Claude gets it together with the change you made, when the background command has ended',
  command: 'Claude gets it when the background command has ended',
};
/** When Claude gets a message. */
const whenSent = (s, text = '') => s.held ? HELD[s.held] : s.status === 'background' && !state.types ? HELD.command : !busy(s) || s.status === 'background' ? 'Claude gets it in a moment' : text.startsWith('/') ? 'Sent when Claude is done' : 'Claude gets it after the step it is on';
const statusText = s => ({
  needs: s.limit ? limitText(s) : s.asks?.length ? (s.asks[0].tool === 'AskUserQuestion' ? 'Asks you something' : 'Needs your approval') : s.waiting ? 'Waiting for your answer' : s.asking ? 'Asks you something' : 'Stopped with an error',
  busy: s.status === 'background' ? 'A command runs in the background' : 'Working',
  idle: s.limit ? limitText(s) : 'Ready', cut: s.unfinished ? 'Interrupted before it finished' : 'Interrupted', closed: 'Closed', outside: 'Started without sherd',
})[kindOf(s)];

/** What a session does or said last. */
function glance(s) {
  const now = busy(s) && s.doing;
  if (now) return now.kind === 'tool' ? toolTitle(now.name, now.input).filter(Boolean).join(' ') : now.kind === 'you' ? `You: ${plainText(now.text)}` : now.text;
  return (s.message || '').trim();
}

/** A button that opens a list. `items`: {name, about, on, run, bad} or null for a line. */
function Menu({ label, title, items, c = 'pick', up = true, right }) {
  const [open, setOpen] = useState(false);
  const box = useRef();
  useEffect(() => {
    if (!open) return;
    const away = e => { if (!box.current?.contains(e.target)) setOpen(false); };
    document.addEventListener('pointerdown', away);
    (box.current.querySelector('[role^=menuitem][aria-checked=true]') || box.current.querySelector('[role^=menuitem]'))?.focus();
    return () => document.removeEventListener('pointerdown', away);
  }, [open]);
  const keys = e => {
    if (!open) return;
    if (e.key === 'Escape') { e.stopPropagation(); setOpen(false); box.current.firstElementChild.focus(); }
    const step = { ArrowDown: 1, ArrowUp: -1 }[e.key];
    if (!step) return;
    e.preventDefault();
    const all = [...box.current.querySelectorAll('[role^=menuitem]')];
    all[(all.indexOf(document.activeElement) + step + all.length) % all.length]?.focus();
  };
  return html`<div class="relative" ref=${box} onKeyDown=${keys} onClick=${e => e.stopPropagation()}>
    <button type="button" class=${c} title=${title} aria-label=${title} aria-haspopup="menu" aria-expanded=${String(open)} onClick=${() => setOpen(!open)}>${label}</button>
    ${open && html`<div role="menu" class=${cx('absolute z-30 max-h-80 w-64 overflow-y-auto rounded-2xl border border-line bg-page p-1.5 shadow-xl', up ? 'bottom-full mb-1.5' : 'top-full mt-1.5', right ? 'right-0' : 'left-0')}>
      ${items.filter(i => i !== false && i !== undefined).map(i => i === null ? html`<div class="my-1 border-t border-line" />` : html`
        <button type="button" role=${i.on === undefined ? 'menuitem' : 'menuitemradio'} aria-checked=${i.on === undefined ? null : String(!!i.on)}
          class="flex w-full items-start gap-2 rounded-xl px-2.5 py-1.5 text-left text-sm hover:bg-soft focus:bg-soft focus:outline-none"
          onClick=${() => { setOpen(false); i.run(); }}>
          <span class=${cx('min-w-0 flex-1', i.bad && 'text-bad')}><span class="block">${i.name}</span>${i.about && html`<span class="block text-xs text-dim">${i.about}</span>`}</span>
          ${i.on && html`<${Icon} name="check" c="mt-0.5 size-4" />`}
        </button>`)}
    </div>`}
  </div>`;
}

const same = (list, field) => list.length && list.every(s => s[field] === list[0][field]) ? list[0][field] : null;
const providers = () => state.providers || [];
/** Who answers a session instead of Claude. */
const providerOf = s => providers().find(p => p.id === s?.provider);
/** After the folder of a session: who answers, or the account. */
const whose = s => providerOf(s)?.name || (s.account && `account ${s.account}`);

/** claude-opus-5-6 is Opus 5.6. */
function shortModel(m) {
  m = m?.replace(/\[.*/, '');
  const [, name, big, small] = m?.match(/([a-z]+)-(\d{1,2})(?:-(\d{1,2}))?(?!\d)/) || [];
  return name ? `${name} ${big}${small ? `.${small}` : ''}` : m?.replace(/^claude-/, '') || 'Model';
}

/** Mode, model and effort of these sessions. */
function Settings({ list, up, use }) {
  const pick = use || ((field, value) => change(list, field, value));
  const [mode, model, effort] = ['mode', 'model', 'effort'].map(f => same(list, f));
  const other = () => prompt('Which model?', 'Name of the model', 'Use it', v => pick('model', v));
  // Of different ones, only those that Claude answers change.
  const models = providerOf({ provider: same(list, 'provider') })?.models || state.models;
  const arrow = html`<${Icon} name="down" c="size-3.5 opacity-60" />`;
  return html`
    <${Menu} up=${up} title="Permission mode" c=${cx('pick', mode === 'auto' && 'text-busy', mode === 'bypassPermissions' && 'text-bad')} label=${html`<span class="truncate">${modeName(mode)}</span>${arrow}`}
      items=${Object.entries(MODES).map(([id, [name, about]]) => ({ name, about, on: mode === id, run: () => pick('mode', id) }))} />
    <${Menu} up=${up} title="Model" label=${html`<span class="truncate capitalize">${shortModel(model)}</span>${arrow}`}
      items=${models.map(m => m === 'other...' ? { name: 'Another model...', run: other } : { name: m[0].toUpperCase() + shortModel(m).slice(1), on: !!model?.includes(shortModel(m)), run: () => pick('model', m) })} />
    <${Menu} up=${up} title="Effort" label=${html`<span class="truncate capitalize">${effort || 'Effort'}</span>${arrow}`}
      items=${state.efforts.map(e => ({ name: e[0].toUpperCase() + e.slice(1), on: effort === e, run: () => pick('effort', e) }))} />`;
}

/** Grows with its text. Enter sends, Shift+Enter begins a line. With `files` it takes files too. */
function Box({ value, onInput, onSend, placeholder, label, focus, rows = 1, id, files }) {
  const el = useRef();
  const add = useFiles(value, onInput);
  const has = files ? filesIn(value) : [];
  const paste = e => {
    // "Copy as path" in Windows.
    const path = files && e.clipboardData.getData('text/plain').trim().match(/^"([A-Za-z]:\\[^"\n]*[^"\n\\])"$/)?.[1].replaceAll('\\', '/');
    if (path) {
      e.preventDefault();
      if (!has.some(h => h.path === path)) onInput(withFiles(wordsOf(value), [...has, { path }]));
      return;
    }
    // Office gives its text as a picture too.
    if (!files || !e.clipboardData.files.length || e.clipboardData.types.includes('text/plain')) return;
    e.preventDefault();
    add([...e.clipboardData.files]);
  };
  useLayoutEffect(() => { el.current.style.height = 'auto'; el.current.style.height = `${Math.min(el.current.scrollHeight, 260)}px`; }, [value]);
  useEffect(() => { if (focus && matchMedia('(min-width: 768px)').matches) el.current.focus(); }, [focus]);
  return html`${has.length > 0 && html`<div class="mb-2"><${Files} text=${value} remove=${f => onInput(withFiles(wordsOf(value), has.filter(h => h.path !== f.path)))} /></div>`}
    <textarea ref=${el} id=${id} rows=${rows} value=${files ? wordsOf(value) : value} data-box=${files ? '' : null} onPaste=${paste} onfiles=${e => add(e.detail)} placeholder=${placeholder} aria-label=${label || placeholder}
    class="block w-full resize-none bg-transparent leading-relaxed placeholder:text-dim" onInput=${e => onInput(files ? withFiles(e.target.value, has) : e.target.value)}
    onKeyDown=${e => { if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) { e.preventDefault(); onSend(); } }} />`;
}

// ---- Files ----

/** A file for Claude stands in the text as @"whole path", and is shown as its name. */
const FILE = /[\n ]?@"((?:[A-Za-z]:)?\/(?:[^"\n]*\/)?([^"\n/]+))"/g;
const filesIn = text => [...(text || '').matchAll(FILE)].map(m => ({ path: m[1], name: m[2] }));
const wordsOf = text => (text || '').replace(FILE, '');
const withFiles = (words, files) => words + (files.length ? (words && '\n') + files.map(f => `@"${f.path}"`).join(' ') : '');
/** For places that have one line. */
const plainText = text => [wordsOf(text).trim(), ...filesIn(text).map(f => f.name)].filter(Boolean).join(' ');
const MOST_BYTES = 50 * 1024 * 1024;
/** Small pictures of what was added since the page was opened, by path. */
const pictures = new Map();
let adding = 0;
/** Nothing is sent without a file that is still on its way. */
const ready = () => !adding || (note('One moment, a file is still being added'), false);

const hex = bytes => [...new Uint8Array(bytes)].map(b => b.toString(16).padStart(2, '0')).join('');

/** The file itself if sherd finds it on this computer, or else a copy. */
async function addFile(file) {
  const post = async (path, body) => (await ask(path, { method: 'POST', body })).json();
  try {
    let path;
    // What was made a moment ago is a picture from the clipboard, and nowhere else.
    if (Date.now() - file.lastModified > 1500) ({ path } = await post('/find-file', JSON.stringify({ name: file.name, size: file.size, at: file.lastModified })));
    if (!path) {
      if (file.size > MOST_BYTES) return note(`${file.name} was not found, and is too large for a copy. Write where it is instead`, true);
      let body;
      try { body = await file.arrayBuffer(); } catch { return note(`${file.name} cannot be read. For a folder, write where it is`, true); }
      const id = hex(await crypto.subtle.digest('SHA-256', body)).slice(0, 16);
      const answer = await post(`/file?name=${encodeURIComponent(file.name)}&id=${id}`, body);
      if (answer.error) return note(answer.error, true);
      ({ path } = answer);
    }
    if (/^image\/(png|jpeg|gif|webp)$/.test(file.type)) pictures.set(path, URL.createObjectURL(file));
    return { path };
  } catch { note(`${file.name} could not be added`, true); }
}

/** Adds files to the text of a box, whatever was typed meanwhile. */
function useFiles(value, onInput) {
  const now = useRef();
  now.current = { value, onInput };
  return async list => {
    adding++;
    try {
      const added = (await Promise.all([...list].map(addFile))).filter(Boolean);
      const { value, onInput } = now.current;
      const had = filesIn(value);
      const more = added.filter((f, n) => ![...had, ...added.slice(0, n)].some(h => h.path === f.path));
      if (more.length) onInput(withFiles(wordsOf(value), [...had, ...more]));
    } finally { adding--; }
  };
}

const Files = ({ text, remove }) => {
  const all = filesIn(text);
  return all.length > 0 && html`<ul class="flex flex-wrap gap-1.5" aria-label="Files">${all.map(f => html`<li key=${f.path} class="flex max-w-full items-center gap-2 rounded-xl border border-line bg-page p-1 text-sm" title=${f.path}>
    ${pictures.has(f.path) ? html`<img src=${pictures.get(f.path)} alt="" class="size-8 rounded-lg object-cover" />` : html`<span class="flex size-8 items-center justify-center text-dim"><${Icon} name="file" /></span>`}
    <span class=${cx('min-w-0 max-w-52 truncate', !remove && 'pr-1.5')}>${f.name}</span>${remove && html`<button type="button" class="icon size-7!" title="Remove" aria-label=${`Remove ${f.name}`} onClick=${() => remove(f)}><${Icon} name="x" c="size-3.5" /></button>`}</li>`)}</ul>`;
};

const Recognition = window.SpeechRecognition || window.webkitSpeechRecognition;
const SPOKEN = ['ar', 'zh-CN', 'nl-NL', 'en-US', 'en-GB', 'fr-FR', 'de-DE', 'hi-IN', 'id-ID', 'it-IT', 'ja-JP', 'ko-KR', 'pl-PL', 'pt-BR', 'pt-PT', 'ru-RU', 'es-ES', 'es-MX', 'tr-TR', 'uk-UA', 'vi-VN'];
const languageName = code => { try { return new Intl.DisplayNames(['en'], { type: 'language' }).of(code); } catch { return code; } };

/** Says where the sound goes before the microphone is used for the first time. Also changes the language.
 * `then` comes when the dialog is closed, because nothing behind it can have the focus. */
function voiceLanguage(then) {
  const wish = state.voice || navigator.language;
  const mine = SPOKEN.find(l => l === wish) || SPOKEN.find(l => l.split('-')[0] === wish.split('-')[0]) || wish;
  const options = [...new Set([mine, ...SPOKEN])].map(l => [l, languageName(l)]).sort((a, b) => (b[0] === mine) - (a[0] === mine) || a[1].localeCompare(b[1]));
  set({ over: {
    title: 'Speak instead of typing', button: state.voice ? 'Save' : 'Use the microphone',
    about: 'Your browser turns what you say into text, and nothing is sent to Claude until you send it.\n\nMost browsers have this done by their maker: Chrome sends the sound to Google, Edge to Microsoft. So type passwords, keys and other secrets instead of saying them.',
    fields: [{ id: 'lang', label: 'Language you speak', options }],
    run: async f => { const done = await run({ do: 'voice', lang: f.lang }, true); if (done !== null && then) setTimeout(then, 60, f.lang); return done; },
  } });
}

const HEARD = {
  'not-allowed': 'The browser does not let this page use the microphone. Allow it next to the address of the page',
  'service-not-allowed': 'This browser does not allow turning speech into text',
  'audio-capture': 'No microphone was found',
  network: 'The browser could not reach its service for turning speech into text',
  'language-not-supported': 'This browser does not know that language. Choose another one with Ctrl+K, "Voice language"',
};
/** The box that a button belongs to. */
const boxOf = el => el.querySelector('textarea') || boxOf(el.parentElement);
/** Only one box listens at a time. */
let listening = null;

function Mic({ value, onInput, small }) {
  const [on, setOn] = useState(false);
  const now = useRef();
  const mine = useRef();
  const button = useRef();
  now.current = { value, onInput };
  useEffect(() => () => mine.current?.abort(), []);
  // Sent, or emptied.
  useEffect(() => { if (on && !value && mine.current?.wrote) mine.current.abort(); }, [value]);
  if (!Recognition) return null;
  const start = lang => {
    listening?.abort();
    const box = boxOf(button.current);
    box.focus();
    box.setSelectionRange(box.value.length, box.value.length);
    const r = new Recognition();
    const first = wordsOf(now.current.value);
    let [before, from, last, over] = [first, 0, first, false];
    Object.assign(r, { lang, continuous: true, interimResults: true });
    const end = () => { over = true; if (listening === r) listening = null; if (mine.current === r) { mine.current = null; setOn(false); } };
    const abort = r.abort.bind(r);
    r.abort = () => { end(); abort(); };
    r.onresult = e => {
      if (over) return;
      const words = wordsOf(now.current.value);
      // Something was typed in the meantime: go on after it, with what is said from here on.
      if (words !== last) [before, from] = [words, e.resultIndex];
      const said = [...e.results].slice(from).map(x => x[0].transcript.trim()).filter(Boolean).join(' ');
      last = before + (before && said && !/\s$/.test(before) ? ' ' : '') + said;
      r.wrote = last !== '';
      // Whoever types at the end stays there.
      const caret = box.selectionStart === box.value.length ? null : box.selectionStart;
      now.current.onInput(withFiles(last, filesIn(now.current.value)));
      requestAnimationFrame(() => box.setSelectionRange(caret ?? box.value.length, caret ?? box.value.length));
    };
    r.onerror = e => { if (!over && HEARD[e.error]) note(HEARD[e.error], true); };
    r.onend = end;
    listening = mine.current = r;
    try { r.start(); setOn(true); } catch (e) { end(); note(e.message, true); }
  };
  const click = () => {
    if (!on) return state.voice ? start(state.voice) : voiceLanguage(start);
    mine.current?.stop();
    // Enter sends what was said.
    boxOf(button.current).focus();
  };
  const name = on ? 'Stop listening' : 'Speak';
  return html`<button ref=${button} type="button" class=${cx('icon', small ? 'size-7!' : 'size-9!', on && 'bg-bad/10! text-bad! motion-safe:animate-pulse')} title=${on ? name : `Speak instead of typing${state.voice ? `, in ${languageName(state.voice)}` : ''}`} aria-label=${name} aria-pressed=${String(on)} onClick=${click}><${Icon} name="mic" c=${small ? 'size-4' : 'size-4.5'} /></button>`;
}

function Clip({ value, onInput, small }) {
  const add = useFiles(value, onInput);
  const el = useRef();
  return html`<input ref=${el} type="file" multiple class="hidden" tabindex="-1" aria-hidden="true" onChange=${async e => { const list = [...e.target.files]; e.target.value = ''; await add(list); }} />
    <button type="button" class=${cx('icon', small ? 'size-7!' : 'size-9!')} title="Add files. You can also drop or paste them" aria-label="Add files" onClick=${() => el.current.click()}><${Icon} name="clip" c=${small ? 'size-4' : 'size-4.5'} /></button>`;
}

// A file that is dropped goes to the message box around it. Without this the browser would leave the page for it.
let dropOn = null;
const mark = el => { if (dropOn !== el) { dropOn?.removeAttribute('data-over'); el?.setAttribute('data-over', ''); dropOn = el; } };
const boxAt = e => e.target.closest?.('[data-files]');
const isFiles = e => e.dataTransfer?.types.includes('Files');
document.addEventListener('dragover', e => { if (isFiles(e)) { e.preventDefault(); const el = boxAt(e); mark(el); e.dataTransfer.dropEffect = el ? 'copy' : 'none'; } });
document.addEventListener('dragleave', e => { if (!e.relatedTarget) mark(null); });
document.addEventListener('drop', e => {
  if (!isFiles(e)) return;
  e.preventDefault();
  mark(null);
  boxAt(e)?.querySelector('[data-box]')?.dispatchEvent(new CustomEvent('files', { detail: [...e.dataTransfer.files] }));
});

// ---- Text of Claude ----

/** Bold, code and links inside a line. */
function inline(text) {
  const out = [];
  let last = 0;
  for (const m of text.matchAll(/`([^`]+)`|\*\*(.+?)\*\*|\[([^\]]+)\]\((https?:\/\/[^\s)]+)\)|(https?:\/\/[^\s<>)\]]*[^\s<>)\].,;:!?])/g)) {
    out.push(text.slice(last, m.index));
    if (m[1]) out.push(html`<code>${m[1]}</code>`);
    else if (m[2]) out.push(html`<strong>${inline(m[2])}</strong>`);
    else out.push(html`<a href=${m[4] || m[5]} target="_blank" rel="noopener noreferrer">${m[3] || m[5]}</a>`);
    last = m.index + m[0].length;
  }
  out.push(text.slice(last));
  return out;
}

function Markdown({ text }) {
  const parts = useMemo(() => {
    const lines = text.split('\n');
    const out = [];
    let i = 0;
    const take = test => { const from = i; while (i < lines.length && test(lines[i])) i++; return lines.slice(from, i); };
    const cells = l => l.trim().replace(/^\||\|$/g, '').split('|').map(c => inline(c.trim()));
    while (i < lines.length) {
      const line = lines[i];
      const fence = line.match(/^\s*(```+|~~~+)/);
      if (fence) {
        i++;
        const code = take(l => !l.trim().startsWith(fence[1]));
        i++;
        out.push(html`<pre><code>${code.join('\n')}</code></pre>`);
      } else if (!line.trim()) i++;
      else if (/^#{1,6} /.test(line)) { out.push(html`<h3>${inline(line.replace(/^#+ /, ''))}</h3>`); i++; }
      else if (/^\s*([-*_])\1{2,}\s*$/.test(line)) { out.push(html`<hr class="border-line" />`); i++; }
      else if (/^\s*>/.test(line)) out.push(html`<blockquote>${take(l => /^\s*>/.test(l)).map(l => html`<div>${inline(l.replace(/^\s*> ?/, ''))}</div>`)}</blockquote>`);
      else if (line.includes('|') && /^[\s|:-]+$/.test(lines[i + 1] || '') && lines[i + 1].includes('-')) {
        const [top, , ...rows] = take(l => l.includes('|'));
        out.push(html`<table><thead><tr>${cells(top).map(c => html`<th>${c}</th>`)}</tr></thead><tbody>${rows.map(r => html`<tr>${cells(r).map(c => html`<td>${c}</td>`)}</tr>`)}</tbody></table>`);
      } else if (/^\s*([-*+]|\d+[.)]) /.test(line)) {
        const first = line.match(/^\s*(\d+)?/)[1];
        const items = take(l => /^\s*([-*+]|\d+[.)]) /.test(l) || /^\s{2,}\S/.test(l)).reduce((all, l) => {
          const m = l.match(/^(\s*)(?:[-*+]|\d+[.)]) (.*)/);
          if (m) all.push([m[1].length, m[2]]); else all[all.length - 1][1] += ' ' + l.trim();
          return all;
        }, []);
        const list = items.map(([deep, t]) => html`<li class=${deep > 1 ? 'ml-5' : ''}>${inline(t)}</li>`);
        out.push(first ? html`<ol start=${first}>${list}</ol>` : html`<ul>${list}</ul>`);
      } else {
        const text = take(l => l.trim() && !/^(\s*(```|~~~|>|[-*+] |\d+[.)] )|#{1,6} )/.test(l));
        // A line that looks like something else but is not.
        if (!text.length) text.push(lines[i++]);
        out.push(html`<p class="whitespace-pre-wrap">${inline(text.join('\n'))}</p>`);
      }
    }
    return out;
  }, [text]);
  return html`<div class="md min-w-0 leading-relaxed [overflow-wrap:anywhere]">${parts}</div>`;
}

const fileName = path => String(path || '').split(/[\\/]/).pop();

/** What a tool is used for, in a few words. */
function toolTitle(name, input = {}) {
  const i = input || {};
  const known = {
    Bash: ['Run', i.command], PowerShell: ['Run', i.command], Read: ['Read', fileName(i.file_path)], Edit: ['Edit', fileName(i.file_path)],
    Write: ['Write', fileName(i.file_path)], NotebookEdit: ['Edit', fileName(i.notebook_path)], Grep: ['Search', i.pattern], Glob: ['Find files', i.pattern],
    WebFetch: ['Open', i.url], WebSearch: ['Search the web', i.query], Agent: ['Agent', i.description], Task: ['Agent', i.description],
    Skill: ['Skill', i.skill], AskUserQuestion: ['Asked you', i.questions?.[0]?.question], ExitPlanMode: ['Showed a plan', ''],
  }[name];
  if (known) return known;
  return [name.replace(/^mcp__/, '').replace(/__/g, ', ').replace(/_/g, ' '), Object.values(i).find(v => typeof v === 'string') || ''];
}

function Detail({ name, input = {} }) {
  const i = input || {};
  const lines = (text, sign, c) => String(text).split('\n').map(l => html`<div class=${cx('px-3', c)}>${sign} ${l || ' '}</div>`);
  const block = 'max-h-80 overflow-auto rounded-xl bg-soft py-2.5 font-mono text-[.8rem] leading-relaxed whitespace-pre';
  if (i.old_string !== undefined || i.new_string !== undefined) {
    return html`<div class="text-xs text-dim [overflow-wrap:anywhere]">${i.file_path}</div><div class=${block}>
      ${i.old_string && lines(i.old_string, '-', 'text-bad')}${i.new_string && lines(i.new_string, '+', 'text-good')}</div>`;
  }
  if (name === 'Write') return html`<div class="text-xs text-dim [overflow-wrap:anywhere]">${i.file_path}</div><div class=${block}>${lines(i.content, '+', 'text-good')}</div>`;
  const text = i.command || Object.entries(i).map(([k, v]) => `${k}: ${typeof v === 'string' ? v : JSON.stringify(v)}`).join('\n');
  return html`${i.command && i.description && html`<div class="text-sm text-dim">${i.description}</div>`}
    <div class="max-h-80 overflow-auto rounded-xl bg-soft px-3 py-2.5 font-mono text-[.8rem] leading-relaxed whitespace-pre-wrap [overflow-wrap:anywhere]">${text}</div>`;
}

// ---- Answering ----

function always(ask) {
  const all = Array.isArray(ask.always) ? ask.always : [];
  const rules = all.flatMap(a => a.rules || []).map(r => r.ruleContent || r.toolName);
  if (rules.length) return ['Always allow', rules.join(', ')];
  if (all.some(a => a.type === 'setMode')) return ['Allow all edits', 'for the rest of this session'];
  if (all.length) return ['Always allow', 'in this folder too'];
  return null;
}

/** A permission prompt, a plan or a question, with everything that can be answered. */
function Ask({ s, ask, small }) {
  const [busyNow, setBusy] = useState(false);
  const [answers, setAnswers] = useState({});
  const [why, setWhy] = useState(null);
  const answer = async reply => {
    setBusy(true);
    if (!await run({ do: 'answer', id: ask.id, ...reply }, true)) setBusy(false);
  };
  const deny = html`<button type="button" class="btn btn-sm" disabled=${busyNow} onClick=${() => setWhy('')}>${ask.tool === 'ExitPlanMode' ? 'Change the plan' : 'Deny'}</button>`;
  const reason = why !== null && html`<form class="flex items-end gap-2" onSubmit=${e => { e.preventDefault(); answer({ allow: false, message: why }); }}>
    <div class="min-w-0 flex-1 rounded-2xl border border-line px-3 py-1.5"><${Box} focus value=${why} onInput=${setWhy} onSend=${() => answer({ allow: false, message: why })} placeholder="What should Claude do instead? (optional)" /></div>
    <button class="btn btn-main" disabled=${busyNow}>${ask.tool === 'ExitPlanMode' ? 'Send' : 'Deny'}</button><button type="button" class="btn" onClick=${() => setWhy(null)}>Back</button></form>`;
  const frame = (title, body, buttons) => html`<section class=${cx('space-y-3 rounded-2xl border border-need/40 bg-need/5', small ? 'p-3' : 'p-4')} aria-label=${title} onClick=${e => e.stopPropagation()}>
    <h3 class="text-sm font-semibold">${title}</h3>${body}${reason || html`<div class="flex flex-wrap items-center gap-2">${buttons}</div>`}</section>`;

  if (ask.tool === 'AskUserQuestion') {
    const questions = ask.input.questions || [];
    const text = q => { const a = answers[q.question] || {}; return [...(a.picked || []), a.own?.trim()].filter(Boolean).join(', '); };
    const submit = all => answer({ allow: true, answers: Object.fromEntries(questions.map(q => [q.question, all ? all : text(q)])) });
    const direct = questions.length === 1 && !questions[0].multiSelect;
    const pick = (q, label) => {
      if (direct) return submit(label);
      const a = answers[q.question] || {};
      const had = (a.picked || []).includes(label);
      const picked = q.multiSelect ? (had ? a.picked.filter(l => l !== label) : [...(a.picked || []), label]) : [label];
      setAnswers({ ...answers, [q.question]: { ...a, picked, own: q.multiSelect ? a.own : '' } });
    };
    const own = (q, value) => setAnswers({ ...answers, [q.question]: { picked: q.multiSelect ? answers[q.question]?.picked : [], own: value } });
    const ready = questions.every(q => text(q));
    return frame(questions.length > 1 ? `${questions.length} questions` : 'Claude asks', questions.map(q => html`<div class="space-y-2">
      <p class="font-medium">${q.question}</p>
      <div class=${cx('grid gap-1.5', !small && 'sm:grid-cols-2')}>${(q.options || []).map(o => {
        const on = answers[q.question]?.picked?.includes(o.label);
        return html`<button type="button" disabled=${busyNow} aria-pressed=${direct ? null : String(!!on)} class=${cx('rounded-xl border bg-page px-3 py-2 text-left hover:border-ink', on ? 'border-ink ring-1 ring-ink' : 'border-line')} onClick=${() => pick(q, o.label)}>
          <span class="block text-sm font-medium">${o.label}</span>${o.description && html`<span class="block text-xs text-dim">${o.description}</span>`}</button>`;
      })}</div>
      <div class="rounded-xl border border-line bg-page px-3 py-1.5 text-sm"><${Box} value=${answers[q.question]?.own || ''} onInput=${v => own(q, v)} onSend=${() => ready && submit()} placeholder="Or answer in your own words" /></div>
    </div>`), ready && html`<button type="button" class="btn btn-main btn-sm" disabled=${busyNow} onClick=${() => submit()}>Send answer</button>`);
  }
  if (ask.tool === 'ExitPlanMode') {
    return frame('Claude has a plan', html`<div class=${cx('overflow-y-auto rounded-xl border border-line bg-page p-4', small ? 'max-h-48' : 'max-h-[45vh]')}><${Markdown} text=${ask.input.plan || 'The plan is in the terminal.'} /></div>`, html`
      <button type="button" class="btn btn-main btn-sm" disabled=${busyNow} onClick=${() => answer({ allow: true, mode: 'auto' })}>Approve, go on in auto mode</button>
      <button type="button" class="btn btn-sm" disabled=${busyNow} onClick=${() => answer({ allow: true, mode: 'manual' })}>Approve, ask me before edits</button>${deny}`);
  }
  const [verb, what] = toolTitle(ask.tool, ask.input);
  const more = always(ask);
  return frame(ask.input.command ? 'Run this command?' : `${verb}${what ? ` ${String(what).split('\n')[0].slice(0, 80)}` : ''}?`, html`<div class="space-y-2"><${Detail} name=${ask.tool} input=${ask.input} /></div>`, html`
    <button type="button" class="btn btn-main btn-sm" disabled=${busyNow} onClick=${() => answer({ allow: true })}>Allow</button>
    ${more && html`<button type="button" class="btn btn-sm" title=${more[1]} disabled=${busyNow} onClick=${() => answer({ allow: true, always: true })}>${more[0]}</button>`}
    ${deny}
    ${s.mode !== 'auto' && html`<button type="button" class="btn btn-sm text-busy" title="Allows this, and Claude goes on by itself from here" disabled=${busyNow} onClick=${() => answer({ allow: true, mode: 'auto' })}>Allow and switch to auto</button>`}`);
}

const Asks = ({ s, small }) => s.asks?.length ? s.asks.map(a => html`<${Ask} key=${a.id} s=${s} ask=${a} small=${small} />`)
  : s.waiting && html`<div class="rounded-2xl border border-need/40 bg-need/5 p-3 text-sm">${s.text.replace(/^needs you: /, '')}<div class="mt-1 text-dim">This one has to be answered in its terminal.</div></div>`;

// ---- Overview ----

const FILTERS = [['all', 'All'], ['needs', 'Needs you'], ['busy', 'Working'], ['idle', 'Ready'], ['cut', 'Interrupted']];

function headline() {
  const n = kind => state.sessions.filter(s => kindOf(s) === kind).length;
  if (n('needs')) return `${many(n('needs'), 'session')} ${n('needs') === 1 ? 'needs' : 'need'} you`;
  if (n('busy')) return `${many(n('busy'), 'session')} working, nothing needs you`;
  if (n('idle')) return 'Everything is done';
  return n('cut') ? 'Pick up where you left off' : 'Start your first session';
}

const matches = s => {
  const words = ui.find.toLowerCase().split(/\s+/).filter(Boolean);
  const text = `${s.folder} ${s.title} ${s.place} ${s.account || ''} ${providerOf(s)?.name || ''} ${s.team || ''}`.toLowerCase();
  return words.every(w => text.includes(w));
};

function toggle(tab) {
  const picked = new Set(ui.picked);
  picked.has(tab) ? picked.delete(tab) : picked.add(tab);
  set({ picked });
}

const Tick = ({ s }) => html`<input type="checkbox" class="size-4 shrink-0 accent-ink" checked=${ui.picked.has(s.tab)} aria-label=${`Select ${nameOf(s)}`} onClick=${e => e.stopPropagation()} onChange=${() => toggle(s.tab)} />`;

const moreItems = s => [
  { name: 'Rename', run: () => rename(s) },
  s.project && { name: 'Notes of the project', about: s.project.name, run: () => set({ page: 'notes', project: s.project }) },
  live(s) && !s.waiting && { name: 'Restart', about: 'Same conversation, newest Claude Code', run: () => run({ do: 'send', tabs: [s.tab], now: true }) },
  s.old > 0 && !s.waiting && { name: 'Reopen with the new sherd', about: 'Same conversation, in a new tab', run: () => renew([s]) },
  live(s) && !s.waiting && !s.provider && state.accounts.length > 0 && { name: 'Move to another account...', run: () => set({ dialog: { body: ({ end }) => html`<div class="space-y-4 p-6"><h2 class="text-lg font-semibold">Which account goes on with this?</h2>
    <div class="space-y-1.5">${state.accounts.filter(a => a !== (s.account || 'default')).map(a => html`<button type="button" class="block w-full rounded-xl border border-line px-3 py-2 text-left hover:border-ink" onClick=${() => moveTo([s], a)}>${a}</button>`)}</div>
    <div class="flex justify-end"><button type="button" class="btn" onClick=${end}>Cancel</button></div></div>` } }) },
  s.session && { name: s.team ? `Group: ${s.team}` : 'Put in a group...', run: () => group([s]) },
  live(s) && !s.waiting && { name: 'Compact the conversation', about: 'Shorter, so that it uses less of your limit', run: () => send([s], '/compact') },
  shut(s) && { name: 'Reopen', run: () => reopen([s], false) },
  { name: 'Copy the command to resume', run: () => navigator.clipboard.writeText(s.resume).then(() => note('Copied'), () => note(s.resume)) },
  live(s) && null,
  live(s) && { name: 'Close', about: 'The conversation is kept', bad: true, run: () => close([s]) },
  s.group === 'cut' && { name: 'Remove from the list', about: 'The conversation is kept', bad: true, run: () => run({ do: 'forget', tab: s.tab }) },
];

function Reply({ s }) {
  const [text, setText] = useState(drafts.get(keyOf(s)) || '');
  const write = v => { setText(v); drafts.set(keyOf(s), v); };
  const go = async () => { if (!text.trim()) return; const t = text; write(''); if (!await send([s], t)) write(t); };
  return html`<div class="flex items-end gap-1.5 rounded-2xl border border-line py-1 pr-1 pl-3 text-sm focus-within:border-ink" onClick=${e => e.stopPropagation()}>
    <div class="min-w-0 flex-1 py-1"><${Box} files value=${text} onInput=${write} onSend=${go} placeholder=${busy(s) ? 'Message Claude while it works' : 'Reply'} label=${`Message to ${nameOf(s)}`} /></div>
    <${Mic} small value=${text} onInput=${write} /><${Clip} small value=${text} onInput=${write} /><button type="button" aria-label="Send" class="inline-flex size-7 shrink-0 items-center justify-center rounded-full bg-ink text-page" disabled=${!text.trim()} onClick=${go}><${Icon} name="up" /></button></div>`;
}

function Card({ s }) {
  const waiting = sent.get(keyOf(s))?.at(-1);
  return html`<article data-files="" class=${cx('card flex min-w-0 cursor-pointer flex-col gap-3 p-4 transition-shadow hover:shadow-md', ui.picked.has(s.tab) && 'ring-2 ring-ink')} onClick=${() => openChat(s)}>
    <div class="flex items-center gap-2.5"><${Dot} s=${s} />
      <button type="button" class="min-w-0 flex-1 truncate text-left font-semibold">${nameOf(s)}</button>
      <span class="text-xs text-dim">${ago(s.at)}</span><${Tick} s=${s} /></div>
    <div class="-mt-2 truncate pl-4.5 text-xs text-dim">${s.folder}${whose(s) ? ` (${providerOf(s)?.name || s.account})` : ''}, ${statusText(s).toLowerCase()}${s.tasks?.length ? `, ${s.tasks.length} in its queue` : ''}</div>
    ${s.asks?.length || s.waiting ? html`<${Asks} s=${s} small />` : html`<p class="line-clamp-4 min-h-10 text-sm whitespace-pre-line text-dim [overflow-wrap:anywhere]">${waiting ? `You: ${plainText(waiting.text)}` : glance(s) || 'Nothing said yet'}</p>`}
    <div class="mt-auto space-y-2">${!s.waiting && html`<${Reply} key=${keyOf(s)} s=${s} />`}
      <div class="-mx-1.5 flex items-center" onClick=${e => e.stopPropagation()}><${Settings} list=${[s]} up />
        <span class="flex-1" />${busy(s) && html`<button type="button" class="icon" title="Stop" aria-label="Stop" onClick=${() => stop([s])}><${Icon} name="stop" /></button>`}
        <${Menu} up right c="icon" title="More" label=${html`<${Icon} name="more" />`} items=${moreItems(s)} /></div></div>
  </article>`;
}

const Row = ({ s }) => html`<li class="flex cursor-pointer items-center gap-3 px-4 py-2.5 hover:bg-soft" onClick=${() => openChat(s)}>
  ${s.group === 'outside' ? html`<${Dot} s=${s} />` : html`<${Tick} s=${s} />`}
  <button type="button" class="min-w-0 flex-1 truncate text-left"><span class="font-medium">${nameOf(s)}</span> <span class="text-sm text-dim">${s.folder}</span></button>
  <span class="hidden text-sm text-dim sm:block">${s.group === 'cut' ? s.text : ''}</span><span class="w-9 text-right text-xs text-dim">${ago(s.at)}</span>
  ${shut(s) && html`<button type="button" class="btn btn-sm" onClick=${e => { e.stopPropagation(); reopen([s], !!s.unfinished); }}>${s.unfinished ? 'Continue' : 'Reopen'}</button>`}</li>`;

const Section = ({ title, about, action, children }) => html`<section class="mt-8"><div class="mb-3 flex items-end gap-3"><div class="flex-1"><h2 class="font-semibold">${title}</h2>${about && html`<p class="text-sm text-dim">${about}</p>`}</div>${action}</div>${children}</section>`;

function Notices() {
  const box = (text, button) => html`<div class="mt-4 flex flex-wrap items-center gap-3 rounded-2xl bg-soft px-4 py-3 text-sm"><span class="flex-1">${text}</span>${button}</div>`;
  const old = older(state.sessions, 1);
  const free = old.filter(s => !busy(s) && !s.waiting && s.status !== 'background');
  const last = old.length - free.length;
  return html`${old.length > 0 && box(`${many(old.length, 'session')} ${old.length > 1 ? 'were' : 'was'} opened with an older sherd, so not everything works with ${old.length > 1 ? 'them' : 'it'}.${last ? ` ${free.length ? `${last} of them` : old.length > 1 ? 'They' : 'It'} can be reopened when Claude is done.` : ''}`,
      free.length > 0 && html`<button type="button" class="btn btn-sm" onClick=${() => renew(free)}>Reopen ${free.length > 1 ? free.length : nameOf(free[0])}</button>`)}
    ${!state.setUp && box('sherd is not connected to Claude Code yet. Type sherd install in a terminal, then open new terminals.')}
    ${state.expiring > 0 && box(`Claude Code deletes ${many(state.expiring, 'old conversation')} within 3 days.`, html`<button type="button" class="btn btn-sm" onClick=${() => set({ page: 'history' })}>Keep them longer</button>`)}`;
}

function Overview() {
  const groups = teams();
  if (ui.team && !groups.includes(ui.team)) ui.team = null;
  const all = state.sessions.filter(s => matches(s) && (!ui.team || s.team === ui.team));
  const list = kind => all.filter(s => kindOf(s) === kind);
  const cards = ['needs', 'busy', 'idle'].filter(k => ui.show === 'all' || ui.show === k).flatMap(list);
  const cut = ['all', 'cut'].includes(ui.show) ? list('cut') : [];
  const rows = l => html`<ul class="card divide-y divide-line overflow-hidden">${l.map(s => html`<${Row} key=${s.tab} s=${s} />`)}</ul>`;
  const shown = ui.show === 'all';
  return html`<div class="mx-auto w-full max-w-7xl px-4 py-6 pb-40 md:px-8 md:py-8">
    <div class="flex flex-wrap items-center gap-3"><h1 class="flex-1 text-2xl font-semibold tracking-tight">${headline()}</h1>
      <button type="button" class="btn btn-main" onClick=${newSession}><${Icon} name="plus" /> New session</button></div>
    <${Notices} />
    <div class="mt-5 flex flex-wrap items-center gap-2">
      ${FILTERS.map(([id, name]) => {
        const n = id === 'all' ? null : state.sessions.filter(s => kindOf(s) === id).length;
        return html`<button type="button" aria-pressed=${String(ui.show === id)} class=${cx('btn btn-sm', ui.show === id && 'btn-main')} onClick=${() => set({ show: id })}>${name}${n !== null && html` <span class="opacity-60">${n}</span>`}</button>`;
      })}
      <label class="ml-auto flex h-9 w-full items-center gap-2 rounded-full border border-line px-3 focus-within:border-ink sm:w-60"><${Icon} name="search" c="size-4 text-dim" /><input type="text" class="min-w-0 flex-1 bg-transparent text-sm placeholder:text-dim" placeholder="Find a session" aria-label="Find a session" value=${ui.find} onInput=${e => set({ find: e.target.value })} /></label>
    </div>
    ${groups.length > 0 && html`<div class="mt-2.5 flex flex-wrap items-center gap-1" role="group" aria-label="Groups"><span class="mr-1 text-sm text-dim">Group</span>
      ${[null, ...groups].map(g => html`<button type="button" aria-pressed=${String(ui.team === g)} class=${cx('pick', ui.team === g && 'bg-soft font-medium text-ink')} onClick=${() => set({ team: g })}><span class="truncate">${g || 'All'}</span></button>`)}
      ${ui.team && all.some(live) && html`<button type="button" class="pick underline" onClick=${() => set({ picked: new Set(all.filter(live).map(s => s.tab)) })}>Select ${many(all.filter(live).length, 'open session')}</button>`}</div>`}
    ${cards.length > 0 && html`<div class="mt-5 grid grid-cols-[repeat(auto-fill,minmax(min(100%,21rem),1fr))] gap-4">${cards.map(s => html`<${Card} key=${keyOf(s)} s=${s} />`)}</div>`}
    ${cut.length > 0 && html`<${Section} title="Interrupted" about="The computer or the tab was closed" action=${cut.length > 1 && html`<button type="button" class="btn btn-sm" onClick=${() => reopen(cut, false)}>Reopen all ${cut.length}</button>`}>${rows(cut)}<//>`}
    ${shown && list('outside').length > 0 && html`<${Section} title="Started without sherd" about="You can read these here. To manage one, close it and reopen it from this page.">${rows(list('outside'))}<//>`}
    ${shown && list('closed').length > 0 && html`<${Section} title="Recently closed">${rows(list('closed'))}<//>`}
    ${!all.length && html`<p class="mt-16 text-center text-dim">${ui.find ? 'No session fits that.' : 'Start a session here, or type claude in a new terminal. It will show up on this page.'}</p>`}
    ${ui.picked.size > 0 && html`<${Bulk} />`}
  </div>`;
}

/** Messages that are sent often. A click sends one. */
function Saved({ text, use, project }) {
  const items = state.messages.map(m => ({ name: html`<span class="line-clamp-2 [overflow-wrap:anywhere]">${m}</span>`, run: () => use(m) }));
  const mine = wordsOf(text).trim();
  return html`<${Menu} up right c="icon size-9" title="Saved messages" label=${html`<${Icon} name="save" c="size-4.5" />`} items=${[
    ...items, items.length > 0 && null,
    mine && !state.messages.includes(mine) && { name: 'Save what you wrote', run: () => run({ do: 'keep-message', text: mine, keep: true }) },
    mine && project && { name: `Save as a note for ${project.name}`, run: () => run({ do: 'add-note', folder: project.path, text: mine }) },
    { name: 'Edit the list...', about: items.length ? undefined : 'Messages you send often, one click away', run: () => set({ dialog: { body: SavedList } }) },
  ]} />`;
}

function SavedList({ end }) {
  const [text, setText] = useState('');
  const add = async () => { if (text.trim() && await run({ do: 'keep-message', text, keep: true }, true)) setText(''); };
  return html`<div class="space-y-4 p-6"><h2 class="text-lg font-semibold">Saved messages</h2>
    ${state.messages.length > 0 && html`<ul class="card max-h-72 divide-y divide-line overflow-y-auto">${state.messages.map(m => html`<li class="flex items-start gap-2 py-1.5 pr-1.5 pl-3 text-sm"><span class="min-w-0 flex-1 py-1 whitespace-pre-wrap [overflow-wrap:anywhere]">${m}</span><button type="button" class="icon" aria-label=${`Delete ${m}`} onClick=${() => run({ do: 'keep-message', text: m, keep: false }, true)}><${Icon} name="x" /></button></li>`)}</ul>`}
    <div class="flex items-end gap-2"><div class="min-w-0 flex-1 rounded-2xl border border-line px-3 py-1.5 focus-within:border-ink"><${Box} focus value=${text} onInput=${setText} onSend=${add} placeholder="Run the tests and commit" label="New message" /></div><button type="button" class="btn" disabled=${!text.trim()} onClick=${add}>Save</button></div>
    <div class="flex justify-end"><button type="button" class="btn btn-main" onClick=${end}>Done</button></div></div>`;
}

/** Everything that can be done with several sessions at once. */
function Bulk() {
  const [text, setText] = useState('');
  const list = state.sessions.filter(s => ui.picked.has(s.tab));
  const [up, down] = [list.filter(live), list.filter(shut)];
  const go = async () => { if (text.trim() && await send(list, text)) setText(''); };
  return html`<div class="fixed inset-x-3 bottom-18 z-20 mx-auto max-w-3xl rounded-3xl border border-line bg-page p-3 shadow-2xl md:bottom-6 md:left-60" role="region" aria-label="Selected sessions" data-files="">
    <div class="flex items-end gap-2 px-1.5"><div class="min-w-0 flex-1 py-1.5"><${Box} files value=${text} onInput=${setText} onSend=${go} placeholder=${`Message ${many(list.length, 'session')}`} /></div>
      <${Mic} value=${text} onInput=${setText} /><${Clip} value=${text} onInput=${setText} /><${Saved} text=${text} use=${t => send(list, t)} /><button type="button" class="btn btn-main" disabled=${!text.trim()} onClick=${go}>Send to all</button></div>
    <div class="mt-1.5 flex flex-wrap items-center gap-1">${up.length > 0 && html`<${Settings} list=${up} up />`}
      ${up.some(busy) && html`<button type="button" class="pick" onClick=${() => stop(up.filter(busy))}>Stop</button>`}
      ${up.length > 0 && html`<button type="button" class="pick" onClick=${() => run({ do: 'send', tabs: up.map(s => s.tab), now: true })}>Restart</button><button type="button" class="pick text-bad" onClick=${() => close(up)}>Close</button>`}
      ${down.length > 0 && html`<button type="button" class="pick" onClick=${() => reopen(down, false)}>Reopen ${down.length}</button>`}
      <button type="button" class="pick" onClick=${() => group(list)}>Group</button>
      <span class="flex-1" /><button type="button" class="pick" onClick=${() => set({ picked: new Set(state.sessions.filter(live).map(s => s.tab)) })}>Select all open</button><button type="button" class="pick" onClick=${() => set({ picked: new Set() })}>Done</button></div></div>`;
}

// ---- Chats ----

/** The conversation, read again whenever it has grown. */
/** How much of a conversation is kept: the last messages with the steps between them, and not more than so many of all.
    The rest stays in its file and is read again when somebody wants to see it. */
const MESSAGES = 20;
const ITEMS = 400;
/** Somebody who reads further up keeps everything, but gets nothing new beyond this until they are back at the end. */
const READING = 2000;

function shortened(chat) {
  const { items } = chat;
  let at = items.length;
  for (let said = 0; at > 0 && said < MESSAGES && items.length - at < ITEMS;) if (['you', 'claude', 'error'].includes(items[--at].kind)) said++;
  // One line of the file can be several of them.
  while (at > 0 && items[at - 1].pos === items[at]?.pos) at--;
  return at > 0 ? { ...chat, items: items.slice(at), from: items[at].pos } : chat;
}

/** The conversation, what shows more of it, and what to call at its end. `low` says whether the person is there. */
function useChat(s, low) {
  const key = keyOf(s);
  const [, again] = useState(0);
  const [back, setBack] = useState(0);
  const here = useRef();
  useEffect(() => {
    here.current = key;
    return () => { here.current = null; chats.delete(key); };
  }, [key]);
  useEffect(() => {
    let gone = false;
    const get = async () => {
      const had = chats.get(key);
      if (!low.current && had?.items.length > READING) return;
      const part = await read(`chat=${s.tab}${had ? `&since=${had.to}` : ''}`).catch(() => null);
      if (!part || here.current !== key) return;
      const old = chats.get(key);
      if (!old || part.fresh) chats.set(key, part);
      // Two answers may have been on their way at once.
      else if (old.to === had.to) chats.set(key, { ...old, items: old.items.concat(part.items), to: part.to, tokens: part.tokens || old.tokens });
      // The other one knew less than this one.
      else if (old.to < part.to) return get();
      if (low.current && (!chats.get(key).more || chats.get(key).items.length > READING)) chats.set(key, shortened(chats.get(key)));
      const typed = chats.get(key).items.filter(i => i.kind === 'you').slice(-20);
      const open = (sent.get(key) || []).filter(m => !typed.some(i => i.text.includes(m.text.trim()) && Date.parse(i.at) > m.at - 5000) && Date.now() - m.at < 600000);
      if (sent.has(key)) open.length ? sent.set(key, open) : sent.delete(key);
      if (!gone) again(n => n + 1);
      draw();
    };
    get();
    return () => { gone = true; };
  }, [key, s.tab, s.size, s.at, back]);
  const earlier = async () => {
    const had = chats.get(key);
    const part = await read(`chat=${s.tab}&before=${had.from}`).catch(() => null);
    const now = chats.get(key);
    // Two clicks, or it was shortened meanwhile.
    if (part && now?.from === had.from) { chats.set(key, { ...now, items: part.items.concat(now.items), from: part.from, more: true }); again(n => n + 1); }
  };
  const atEnd = () => {
    const now = chats.get(key);
    if (now) chats.set(key, shortened({ ...now, more: false }));
    setBack(n => n + 1);
  };
  return [chats.get(key), earlier, atEnd];
}

function Tool({ tool, result }) {
  const [open, setOpen] = useState(false);
  const [verb, what] = toolTitle(tool.name, tool.input);
  return html`<div><button type="button" aria-expanded=${String(open)} class="flex w-full items-center gap-2 rounded-lg py-0.5 text-left text-sm text-dim hover:text-ink" onClick=${() => setOpen(!open)}>
      <${Icon} name="right" c=${cx('size-3.5 transition-transform', open && 'rotate-90')} /><span class=${cx('shrink-0', result?.failed && 'text-bad')}>${verb}</span><span class="truncate font-mono text-[.8rem] opacity-80">${String(what || '').split('\n')[0]}</span></button>
    ${open && html`<div class="mt-1.5 mb-3 space-y-2 pl-5.5"><${Detail} name=${tool.name} input=${tool.input} />
      ${result?.text && html`<div class=${cx('max-h-60 overflow-auto rounded-xl border border-line px-3 py-2 font-mono text-[.8rem] whitespace-pre-wrap [overflow-wrap:anywhere]', result.failed && 'text-bad')}>${result.text}</div>`}</div>`}</div>`;
}

/** Tools one after the other are one line until somebody wants to see them. */
function Tools({ list, results, last }) {
  const [open, setOpen] = useState(false);
  const show = open || list.length < 4 ? list : last ? list.slice(-2) : [];
  const hidden = list.length - show.length;
  const failed = list.filter(t => results.get(t.id)?.failed).length;
  return html`<div>${(hidden > 0 || open && list.length > 3) && html`<button type="button" class="flex items-center gap-2 py-0.5 text-sm text-dim hover:text-ink" aria-expanded=${String(open)} onClick=${() => setOpen(!open)}><${Icon} name="right" c=${cx('size-3.5', open && 'rotate-90')} />${many(open ? list.length : hidden, 'step')}${failed ? `, ${failed} failed` : ''}</button>`}
    ${show.map(t => html`<${Tool} key=${t.id} tool=${t} result=${results.get(t.id)} />`)}</div>`;
}

const You = ({ text, about, faint }) => html`<div class="flex flex-col items-end gap-1"><div class=${cx('max-w-[85%] rounded-3xl bg-soft px-4 py-2.5 leading-relaxed whitespace-pre-wrap [overflow-wrap:anywhere]', faint && 'opacity-60')}>${wordsOf(text)}${filesIn(text).length > 0 && html`<div class=${cx(wordsOf(text) && 'mt-1.5')}><${Files} text=${text} /></div>`}</div>${about && html`<div class="flex items-center gap-2 text-xs text-dim">${about}</div>`}</div>`;

function Thread({ s, chat, earlier }) {
  const results = useMemo(() => new Map((chat?.items || []).filter(i => i.kind === 'result').map(i => [i.id, i])), [chat]);
  const groups = useMemo(() => {
    const out = [];
    let nth = 0, pos;
    for (const i of chat?.items || []) {
      nth = i.pos === pos ? nth + 1 : 0;
      pos = i.pos;
      if (i.kind === 'result') continue;
      if (i.kind === 'tool' && out.at(-1)?.kind === 'tools') out.at(-1).list.push(i);
      else out.push(i.kind === 'tool' ? { kind: 'tools', list: [i] } : { ...i, key: `${pos} ${nth}` });
    }
    return out;
  }, [chat]);
  const queued = s.queued;
  const waiting = (sent.get(keyOf(s)) || []).filter(m => !queued?.message?.includes(m.text));
  return html`${chat?.from > 0 && html`<button type="button" class="btn btn-sm mx-auto flex" onClick=${earlier}>Show earlier messages</button>`}
    ${groups.map((g, n) => g.kind === 'you' ? html`<${You} key=${g.key} text=${g.text} />`
      : g.kind === 'claude' ? html`<${Markdown} key=${g.key} text=${g.text} />`
      : g.kind === 'tools' ? html`<${Tools} key=${g.list[0].id} list=${g.list} results=${results} last=${n === groups.length - 1 && busy(s)} />`
      : g.kind === 'error' ? html`<div key=${g.key} class="rounded-2xl border border-bad/40 bg-bad/5 px-4 py-3 text-sm text-bad">${g.text}</div>`
      : html`<div key=${g.key} class="flex items-center gap-3 text-xs text-dim"><span class="flex-1 border-t border-line" />${g.text}<span class="flex-1 border-t border-line" /></div>`)}
    ${waiting.map(m => html`<${You} text=${m.text} faint about="Sending" />`)}
    ${queued?.message && html`<${You} text=${queued.message} faint about=${html`${whenSent(s, queued.message)}
      <button type="button" class="underline hover:text-ink" onClick=${() => s.old > 1 ? renew([s], 'interrupt Claude', { carryOn: false }) : run({ do: 'send', tabs: [s.tab], stop: true, now: true }, true)}>${s.status === 'background' ? 'End the command and send now' : 'Interrupt and send now'}</button>
      <button type="button" class="underline hover:text-ink" onClick=${async () => { if (await run({ do: 'unsend', tab: s.tab })) { drafts.set(keyOf(s), queued.message); sent.delete(keyOf(s)); draw(); } }}>Take back</button>`} />`}
    ${queued && !queued.message && html`<p class="text-center text-xs text-dim">${s.status === 'background' ? 'A change follows when the background command has ended.' : 'A change follows once Claude is done.'}</p>`}
    ${busy(s) && html`<div class="flex items-center gap-2.5 text-sm text-dim"><${Dot} s=${s} />${statusText(s)}</div>`}
    ${s.limit && html`<${AtLimit} s=${s} />`}
    ${s.group === 'needs' && !s.limit && !s.waiting && !s.asking && s.message && html`<div class="rounded-2xl border border-bad/40 bg-bad/5 px-4 py-3 text-sm text-bad">${s.message}</div>`}`;
}

function AtLimit({ s }) {
  const other = () => set({ page: 'accounts' });
  return html`<section class="space-y-3 rounded-2xl border border-need/40 bg-need/5 p-4" aria-label="Limit reached"><div><h3 class="text-sm font-semibold">${limitText(s)}</h3>
      <p class="mt-1 text-sm text-dim">${s.limit.handled ? 'You do not have to do anything. If you write to it, it goes on at once.' : 'If its terminal stays open, Claude Code may go on by itself after the reset. sherd can make sure of it, or go on with another account of yours.'}</p></div>
    <div class="flex flex-wrap gap-2"><button type="button" class="btn btn-sm" onClick=${() => send([s], 'Continue.')}>Try now</button>
      ${s.limit.handled ? html`<button type="button" class="btn btn-sm" onClick=${() => run({ do: 'stay', tab: s.tab })}>Do not go on by itself</button>` : html`<button type="button" class="btn btn-sm" onClick=${other}>Choose what happens at a limit</button>`}</div></section>`;
}

/** Why the next one in the queue does not start yet. */
const heldBy = s => s.asking || s.waiting ? 'Goes on when you have answered' : s.limit ? 'Goes on after the limit' : s.halted ? 'Goes on when you write to it'
  : s.group === 'needs' ? 'Goes on when the problem is solved' : shut(s) ? 'Goes on when the session is open again'
  : s.status === 'background' ? 'Goes on when the background command has ended' : busy(s) ? 'Each one starts when the one before is done' : 'The next one starts in a moment';

async function addTask(s, text) {
  if (!ready()) return false;
  if (s.old) { renew([s], 'work through a queue'); return false; }
  return await run({ do: 'add-task', tab: s.tab, text }, true) !== null;
}

/** One of a list that can be changed in its place and dragged. `place` moves it by its id, or removes it without a place. */
function Item({ t, n, count, drag, setDrag, place, change, remove, files, mark, children, about }) {
  const [text, setText] = useState(null);
  const name = plainText(t.text);
  const save = async () => { if (text.trim() && (text === t.text || await change(text) !== null)) setText(null); };
  const drop = e => { e.preventDefault(); if (drag && drag.id !== t.id) place(drag.id, n); setDrag(null); };
  const button = (icon, label, act) => html`<button type="button" class="icon size-7!" title=${label} aria-label=${`${label}: ${name}`} onClick=${act}><${Icon} name=${icon} c="size-3.5" /></button>`;
  if (text !== null) return html`<li class="rounded-2xl border border-ink bg-page p-3 text-sm" data-files=${files ? '' : null} onKeyDown=${e => { if (e.key === 'Escape') { e.stopPropagation(); setText(null); } }}>
    <${Box} files=${files} focus value=${text} onInput=${setText} onSend=${save} label=${`Change: ${name}`} />
    <div class="mt-2 flex justify-end gap-1.5"><button type="button" class="btn btn-sm" onClick=${() => setText(null)}>Cancel</button><button type="button" class="btn btn-sm btn-main" onClick=${save}>Save</button></div></li>`;
  return html`<li draggable class=${cx('cursor-grab rounded-2xl border border-line bg-page p-3 text-sm', drag?.id === t.id && 'opacity-40', drag?.over === t.id && drag.id !== t.id && 'border-ink!')}
      onDragStart=${e => { e.dataTransfer.effectAllowed = 'move'; e.dataTransfer.setData('text/plain', name); setDrag({ id: t.id }); }} onDragEnd=${() => setDrag(null)}
      onDragOver=${e => { if (!drag) return; e.preventDefault(); if (drag.over !== t.id) setDrag({ ...drag, over: t.id }); }} onDrop=${drop}>
    <div class="flex gap-2.5">${mark && html`<span class="text-dim tabular-nums">${mark}</span>`}<p class="line-clamp-6 min-w-0 flex-1 whitespace-pre-line [overflow-wrap:anywhere]" title=${name}>${name}</p></div>
    ${about && html`<p class="mt-1 text-xs text-dim">${about}</p>`}
    <div class=${cx('mt-1.5 -mr-1.5 -mb-1.5 flex items-center text-dim', mark && 'pl-4.5')}><div class="flex flex-1 items-center gap-3 text-xs">${children}</div>
      ${n > 0 && button('up', 'Earlier', () => place(t.id, n - 1))}${n < count - 1 && button('later', 'Later', () => place(t.id, n + 1))}
      ${button('pencil', 'Edit', () => setText(t.text))}${button('x', 'Remove', remove)}</div></li>`;
}

const act = (name, title, run) => html`<button type="button" class="underline hover:text-ink" title=${title} onClick=${run}>${name}</button>`;

function Task({ s, t, n, count, drag, setDrag }) {
  const place = (id, to) => run({ do: 'place-task', tab: s.tab, id, to }, true);
  const now = async () => { if (await place(t.id, null) !== null && !await send([s], t.text)) addTask(s, t.text); };
  return html`<${Item} files t=${t} n=${n} count=${count} mark=${n + 1} drag=${drag} setDrag=${setDrag} place=${place} remove=${() => place(t.id, null)} change=${text => run({ do: 'edit-task', tab: s.tab, id: t.id, text }, true)}>
    ${live(s) && !s.waiting && act('Send now', whenSent(s, t.text), now)}<//>`;
}

const notesOf = p => state.notes[p.key]?.notes || [];

/** The notes of a project. `give` shows how one of them gets to Claude. */
function NoteList({ p, give }) {
  const key = `note ${p.key}`;
  const [, typed] = useState(0);
  const [drag, setDrag] = useState(null);
  const all = notesOf(p);
  const text = drafts.get(key) || '';
  const write = v => { drafts.set(key, v); typed(n => n + 1); };
  const add = async () => { if (!text.trim()) return; write(''); if (await run({ do: 'add-note', folder: p.path, text }, true) === null) write(text); };
  const place = (id, to) => run({ do: 'place-note', folder: p.path, id, to }, true);
  const used = t => run({ do: 'note-used', folder: p.path, id: t.id }, true);
  return html`<div class="min-h-0 flex-1 overflow-y-auto px-3 pb-3">${all.length ? html`<ol class="space-y-2">${all.map((t, n) => html`<${Item} key=${t.id} t=${t} n=${n} count=${all.length} drag=${drag} setDrag=${setDrag} place=${place}
        about=${t.used > 0 && `Given to Claude ${ago(t.used) === 'now' ? 'just now' : `${ago(t.used)} ago`}`} remove=${() => sure('Delete this note?', plainText(t.text).slice(0, 200), 'Delete', () => place(t.id, null))} change=${text => run({ do: 'edit-note', folder: p.path, id: t.id, text }, true)}>${give(t, () => used(t))}<//>`)}</ol>`
      : html`<p class="px-1 text-sm text-dim">Ideas, bugs, things to do later. They stay with ${p.name}, whichever session you are in, until you give one to Claude or delete it.</p>`}</div>
    <div class="m-3 mt-0 rounded-2xl border border-line p-2 pl-3 text-sm focus-within:border-ink"><div class="py-1"><${Box} value=${text} onInput=${write} onSend=${add} placeholder=${`Note for ${p.name}`} label="New note" /></div>
      <div class="flex items-center justify-end gap-1"><${Mic} small value=${text} onInput=${write} /><button type="button" class="btn btn-sm" disabled=${!text.trim()} onClick=${add}><${Icon} name="plus" /> Add</button></div></div>`;
}

/** What is beside a conversation: what comes next in it, and the notes of its project. */
function Side({ s }) {
  const p = s.project;
  const tab = (id, name, count) => html`<button type="button" role="tab" aria-selected=${String(ui.side === id)} class=${cx('btn btn-sm', ui.side === id && 'btn-main')} onClick=${() => set({ side: id })}>${name}${count > 0 && html` <span class="font-normal opacity-60">${count}</span>`}</button>`;
  const give = (t, used) => !s.waiting && html`${act(shut(s) ? 'Reopen and send' : 'Send', whenSent(s, t.text), async () => { if (shut(s)) expect(); if (await send([s], t.text)) used(); })}
    ${live(s) && act('Add to queue', 'Claude starts it when it is done with the rest', async () => { if (await addTask(s, t.text)) { used(); note('In the queue'); } })}`;
  return html`<aside class="hidden w-72 shrink-0 flex-col border-l border-line xl:flex 2xl:w-80" aria-label=${ui.side === 'queue' ? 'Queue' : 'Notes'}>
    <div role="tablist" class="flex gap-1.5 px-3 pt-3 pb-2">${tab('queue', 'Queue', s.tasks?.length)}${tab('notes', 'Notes', notesOf(p).length)}</div>
    ${ui.side === 'queue' ? html`<${Queue} s=${s} side />` : html`<p class="truncate px-4 pb-2 text-xs text-dim" title=${p.place}>${p.name}</p><${NoteList} key=${p.key} p=${p} give=${give} />`}</aside>`;
}

/** The notes of every project, also of those without an open session. */
function Notes() {
  const projects = new Map(Object.entries(state.notes));
  for (const s of state.sessions) if (s.project && (live(s) || s.group === 'cut') && !projects.has(s.project.key)) projects.set(s.project.key, s.project);
  if (ui.project && !projects.has(ui.project.key)) projects.set(ui.project.key, ui.project);
  const all = [...projects.values()].sort((a, b) => notesOf(b).length - notesOf(a).length || a.name.localeCompare(b.name));
  const p = all.find(p => p.key === ui.project?.key) || all[0];
  const choose = () => chooseFolder('Notes for which project?', async folder => { const found = await run({ do: 'project', folder }, true); if (found) set({ project: JSON.parse(found) }); return found; });
  const give = (t, used) => {
    const here = state.sessions.filter(s => s.project?.key === p.key && live(s) && !s.waiting);
    return html`<div class="text-ink"><${Menu} up=${false} c="text-dim underline hover:text-ink" label="Give to Claude" items=${[
      ...here.map(s => ({ name: nameOf(s), about: statusText(s), run: async () => { if (await send([s], t.text)) { used(); note(`Sent to ${nameOf(s)}`); } } })), here.length > 0 && null,
      { name: 'New session', about: `In ${p.name}, begins with this note`, run: async () => { if (!ready()) return; expect(); if (await run({ do: 'new', folder: p.path, last: false, message: t.text })) used(); else expected = null; } }]} /></div>`;
  };
  return html`<div class="flex min-h-0 flex-1 flex-col md:flex-row"><div class="flex shrink-0 flex-col border-line md:w-72 md:border-r lg:w-80">
      <div class="flex items-center gap-2 p-3 pl-5"><h1 class="flex-1 font-semibold">Notes</h1><button type="button" class="icon" title="Another project" aria-label="Another project" onClick=${choose}><${Icon} name="plus" c="size-5" /></button></div>
      <nav aria-label="Projects" class="flex gap-1 overflow-x-auto px-2 pb-2 md:min-h-0 md:flex-1 md:flex-col md:overflow-y-auto">${all.map(one => html`<button type="button" key=${one.key} title=${one.place} aria-current=${one === p ? 'true' : null} class=${cx('flex shrink-0 items-center gap-2 rounded-xl px-3 py-2 text-left text-sm hover:bg-soft', one === p && 'bg-soft font-medium')} onClick=${() => set({ project: one })}><span class="flex-1 truncate">${one.name}</span>${notesOf(one).length > 0 && html`<span class="text-xs text-dim">${notesOf(one).length}</span>`}</button>`)}</nav></div>
    ${p ? html`<section class="mx-auto flex min-h-0 w-full max-w-3xl flex-1 flex-col md:px-3" aria-label=${p.name}><header class="px-4 py-3"><h2 class="truncate font-semibold">${p.name}</h2><p class="truncate text-xs text-dim">${p.place}</p></header><${NoteList} key=${p.key} p=${p} give=${give} /></section>`
      : html`<p class="m-auto p-6 text-center text-dim">Choose a project with the plus, then write down what you do not want to forget.</p>`}</div>`;
}

/** What the session does next, one after the other. Beside the conversation, or above the message box where that is too narrow. */
function Queue({ s, side }) {
  const key = `queue ${keyOf(s)}`;
  const [, typed] = useState(0);
  const [drag, setDrag] = useState(null);
  const end = useRef();
  const all = s.tasks || [];
  const text = drafts.get(key) || '';
  const write = v => { drafts.set(key, v); typed(n => n + 1); };
  const add = async () => {
    if (!text.trim()) return;
    write('');
    if (!await addTask(s, text)) return write(text);
    end.current?.scrollIntoView({ block: 'nearest' });
  };
  const list = html`<ol class="space-y-2">${all.map((t, n) => html`<${Task} key=${t.id} s=${s} t=${t} n=${n} count=${all.length} drag=${drag} setDrag=${setDrag} />`)}</ol>`;
  if (!side) return all.length > 0 && html`<details class="rounded-2xl border border-line xl:hidden"><summary class="flex cursor-pointer items-baseline gap-2 px-3 py-2 text-sm"><span class="font-medium">Queue, ${all.length}</span><span class="flex-1 truncate text-xs text-dim">${heldBy(s)}</span></summary><div class="max-h-60 overflow-y-auto px-2 pb-2">${list}</div></details>`;
  return html`${all.length > 0 && html`<p class="px-4 pb-2 text-xs text-dim">${heldBy(s)}</p>`}
    <div class="min-h-0 flex-1 overflow-y-auto px-3 pb-3">${all.length ? list : html`<p class="px-1 text-sm text-dim">Write down what Claude should do next. It starts each one when the one before is done, and waits if it needs you.</p>`}<div ref=${end} /></div>
    ${live(s) && html`<div data-files="" class="m-3 mt-0 rounded-2xl border border-line p-2 pl-3 text-sm focus-within:border-ink"><div class="py-1"><${Box} files value=${text} onInput=${write} onSend=${add} placeholder=${all.length || busy(s) ? 'And after that?' : 'What should Claude do?'} label="Add to the queue" /></div>
      <div class="flex items-center justify-end gap-1"><${Mic} key=${keyOf(s)} small value=${text} onInput=${write} /><button type="button" class="btn btn-sm" disabled=${!text.trim()} onClick=${add}><${Icon} name="plus" /> Add</button></div></div>`}`;
}

const LINE = { '+': 'bg-good/10 text-good', '-': 'bg-bad/10 text-bad', '@': 'bg-soft text-dim' };

function File({ f, open: first }) {
  const [open, setOpen] = useState(first);
  const at = f.path.lastIndexOf('/') + 1;
  return html`<section class="card overflow-hidden"><button type="button" aria-expanded=${String(open)} class="flex w-full items-center gap-2 px-3 py-2 text-left text-sm hover:bg-soft" onClick=${() => setOpen(!open)}><${Icon} name="right" c=${cx('size-3.5 text-dim transition-transform', open && 'rotate-90')} />
      <span class="min-w-0 flex-1 [overflow-wrap:anywhere]"><span class="text-dim">${f.path.slice(0, at)}</span><span class="font-medium">${f.path.slice(at)}</span></span>
      ${f.what !== 'changed' && html`<span class="text-xs text-dim">${f.what}</span>`}${f.added > 0 && html`<span class="text-xs text-good tabular-nums">+${f.added}</span>`}${f.removed > 0 && html`<span class="text-xs text-bad tabular-nums">-${f.removed}</span>`}</button>
    ${open && html`<div class="overflow-x-auto border-t border-line py-1 font-mono text-[.8rem] leading-relaxed" tabindex="0" aria-label=${f.path}><div class="w-max min-w-full">${f.lines.map(l => html`<div class=${cx('px-3 whitespace-pre', LINE[l[0]])}>${l || ' '}</div>`)}</div>
      ${f.cut && html`<p class="px-3 py-1 font-sans text-dim">${f.lines.length ? 'There is more than fits here.' : 'This cannot be shown as text.'}</p>`}</div>`}</section>`;
}

/** What is different in the folder of a session. */
function Changes({ s }) {
  const [all, setAll] = useState(false);
  const [data, again] = useData(`changes=${s.tab}${all ? '&all' : ''}`);
  // Again whenever Claude has stopped.
  useEffect(() => { if (!busy(s)) again(); }, [s.status]);
  const tab = (name, on) => html`<button type="button" aria-pressed=${String(all === on)} class=${cx('btn btn-sm', all === on && 'btn-main')} onClick=${() => setAll(on)}>${name}</button>`;
  const sum = what => data.files.reduce((n, f) => n + f[what], 0);
  return html`<div class="mx-auto max-w-5xl space-y-3 px-4 py-6 md:px-6"><div class="flex flex-wrap items-center gap-2">${tab('Not committed', false)}${tab('Since the session began', true)}<span class="flex-1" /><button type="button" class="btn btn-sm" onClick=${again}>Look again</button></div>
    ${!data ? html`<${Reading} />` : data.error ? html`<p class="py-12 text-center text-dim">${data.error}</p>` : html`
      <p class="text-sm text-dim">${data.files.length ? html`${many(data.files.length + data.more, 'file')}, <span class="text-good">+${sum('added')}</span> <span class="text-bad">-${sum('removed')}</span>` : 'Nothing is different'}${data.branch ? ` on ${data.branch}` : ''}. Changes by you or by other sessions in ${data.folder} are in here too.</p>
      ${data.commits.length > 0 && html`<ul class="card px-3 py-2 text-sm">${data.commits.map(c => html`<li class="truncate"><span class="font-mono text-[.8rem] text-dim">${c.split(' ')[0]}</span> ${c.slice(c.indexOf(' ') + 1)}</li>`)}</ul>`}
      ${data.files.map((f, n) => html`<${File} key=${all + f.path} f=${f} open=${n < 6 && f.lines.length < 400} />`)}
      ${data.more > 0 && html`<p class="text-sm text-dim">${many(data.more, 'more file')} not shown.</p>`}`}</div>`;
}

function Chat({ s }) {
  const key = keyOf(s);
  const low = useRef(true);
  const [chat, earlier, atEnd] = useChat(s, low);
  const [changes, setChanges] = useState(false);
  const [, typed] = useState(0);
  const text = drafts.get(key) || '';
  const write = v => { drafts.set(key, v); typed(n => n + 1); };
  const scroll = useRef();
  const height = useRef(0);
  // Stays at the end while new text arrives, unless the person has scrolled up to read.
  useLayoutEffect(() => {
    const el = scroll.current;
    if (changes) return;
    if (low.current) el.scrollTop = el.scrollHeight;
    else if (el.scrollTop < 60 && height.current && el.scrollHeight > height.current) el.scrollTop += el.scrollHeight - height.current;
    height.current = el.scrollHeight;
  });
  useEffect(() => { low.current = true; height.current = 0; scroll.current.scrollTop = changes ? 0 : scroll.current.scrollHeight; }, [key, changes]);
  const toEnd = () => { if (!low.current) { low.current = true; atEnd(); } };
  const go = async more => {
    if (!text.trim()) return;
    write('');
    toEnd();
    if (shut(s)) expect();
    if (!await send([s], text, more)) write(text);
  };
  const used = chat?.tokens;
  const list = async () => { const t = text; write(''); if (!await addTask(s, t)) write(t); };
  const readOnly = s.group === 'outside';
  return html`<div class="flex min-w-0 flex-1"><section class="flex min-w-0 flex-1 flex-col" aria-label=${nameOf(s)} data-files="">
    <header class="flex items-center gap-3 border-b border-line px-3 py-2.5 md:px-5">
      <button type="button" class="icon md:hidden" aria-label="All chats" onClick=${() => set({ session: null })}><${Icon} name="back" c="size-5" /></button>
      <div class="min-w-0 flex-1"><div class="flex items-center gap-1"><h1 class="truncate font-semibold">${nameOf(s)}</h1><button type="button" class="icon -my-1 size-7!" title="Rename" aria-label="Rename" onClick=${() => rename(s)}><${Icon} name="pencil" c="size-3.5" /></button></div>
        <p class="flex items-center gap-1.5 truncate text-xs text-dim"><${Dot} s=${s} />${statusText(s)}, ${s.place}${whose(s) ? `, ${whose(s)}` : ''}</p></div>
      ${used > 0 && html`<span class="hidden text-xs text-dim sm:block" title="How much Claude reads with every answer. /compact makes it shorter.">${amount(used)} tokens</span>`}
      ${s.group !== 'outside' && html`<button type="button" aria-pressed=${String(changes)} class=${cx('btn btn-sm', changes && 'btn-main')} onClick=${() => setChanges(!changes)}>Changes</button>`}
      ${shut(s) && html`<button type="button" class="btn btn-sm" onClick=${() => reopen([s], !!s.unfinished)}>${s.unfinished ? 'Continue' : 'Reopen'}</button>`}
      ${!readOnly && html`<${Menu} up=${false} right c="icon" title="More" label=${html`<${Icon} name="more" />`} items=${moreItems(s)} />`}</header>
    <div ref=${scroll} class="min-h-0 flex-1 overflow-y-auto" tabindex="0" aria-label="Conversation" onScroll=${e => { if (changes) return; const t = e.target, was = low.current; low.current = t.scrollHeight - t.scrollTop - t.clientHeight < 60; if (low.current && !was) atEnd(); }}>
      ${changes ? html`<${Changes} key=${s.tab} s=${s} />` : html`<div class="mx-auto max-w-3xl space-y-5 px-4 py-6 md:px-6">
        ${chat ? html`<${Thread} s=${s} chat=${chat} earlier=${earlier} />` : html`<p class="text-dim">Reading...</p>`}
        ${chat && !chat.items.length && !sent.get(key) && !busy(s) && html`<p class="py-16 text-center text-dim">Nothing said yet. What should Claude do in ${s.folder}?</p>`}
      </div>`}</div>
    <div class="mx-auto w-full max-w-3xl space-y-3 px-3 pt-1 pb-3 md:px-6 md:pb-5"><${Asks} s=${s} /><${Queue} s=${s} />
      ${readOnly ? html`<p class="rounded-2xl bg-soft px-4 py-3 text-sm text-dim">This session was started without sherd, so it can only be read here. To manage it, type /exit in its terminal and reopen it from this page.</p>`
      : !s.waiting && html`<div class="rounded-3xl border border-line bg-page p-2 shadow-sm focus-within:border-ink">
        <div class="px-2.5 pt-1.5 pb-2"><${Box} files key=${key} id="message" focus=${key} value=${text} onInput=${write} onSend=${() => go()} placeholder=${shut(s) ? 'Write to reopen this session and go on' : busy(s) ? 'Tell Claude something while it works' : 'Message Claude'} /></div>
        <div class="flex flex-wrap items-center gap-y-1.5">${live(s) && html`<${Settings} list=${[s]} up />`}<span class="flex-1" />
          ${busy(s) && html`<button type="button" class="btn btn-sm mr-1.5" onClick=${() => stop([s])}><${Icon} name="stop" /> Stop</button>`}
          ${live(s) && text.trim() && (busy(s) || s.tasks?.length > 0) && html`<button type="button" class="btn btn-sm mr-1.5" title="Claude starts it when it is done with the rest" onClick=${list}><${Icon} name="plus" /> Add to queue</button>`}
          <${Mic} key=${'mic ' + key} value=${text} onInput=${write} /><${Clip} key=${key} value=${text} onInput=${write} /><${Saved} text=${text} project=${s.project} use=${t => { toEnd(); if (shut(s)) expect(); send([s], t); }} />
          <button type="button" aria-label="Send" class="inline-flex size-9 items-center justify-center rounded-full bg-ink text-page" disabled=${!text.trim()} onClick=${() => go()}><${Icon} name="up" c="size-5" /></button></div></div>`}</div>
  </section>${!readOnly && html`<${Side} key=${key} s=${s} />`}</div>`;
}

const GROUPS = [['needs', 'Needs you'], ['busy', 'Working'], ['idle', 'Ready'], ['cut', 'Interrupted'], ['outside', 'Without sherd'], ['closed', 'Closed']];
/** The chats in the order of the list. */
const ordered = () => GROUPS.flatMap(([k]) => state.sessions.filter(s => kindOf(s) === k && matches(s)));

function Chats() {
  const s = current();
  useEffect(() => { if (!ui.session && matchMedia('(min-width: 768px)').matches && ordered()[0]) set({ session: keyOf(ordered()[0]) }); });
  return html`<div class="flex min-h-0 flex-1">
    <div class=${cx('w-full shrink-0 flex-col border-line md:flex md:w-72 md:border-r lg:w-80', ui.session ? 'hidden' : 'flex')}>
      <div class="flex items-center gap-2 p-3"><label class="flex h-9 min-w-0 flex-1 items-center gap-2 rounded-full bg-soft px-3"><${Icon} name="search" c="size-4 text-dim" /><input type="text" class="min-w-0 flex-1 bg-transparent text-sm placeholder:text-dim" placeholder="Find a session" aria-label="Find a session" value=${ui.find} onInput=${e => set({ find: e.target.value })} /></label>
        <button type="button" class="icon" title="New session" aria-label="New session" onClick=${newSession}><${Icon} name="plus" c="size-5" /></button></div>
      <nav class="min-h-0 flex-1 overflow-y-auto px-2 pb-20" aria-label="Sessions">${GROUPS.map(([kind, name]) => {
        const list = state.sessions.filter(s => kindOf(s) === kind && matches(s));
        return list.length > 0 && html`<div key=${kind}><h2 class="px-3 pt-4 pb-1.5 text-xs font-medium text-dim">${name}</h2>${list.map(one => html`
          <div class="group relative" key=${keyOf(one)}><button type="button" aria-current=${keyOf(one) === ui.session ? 'true' : null} class=${cx('flex w-full gap-2.5 rounded-xl px-3 py-2 text-left hover:bg-soft', keyOf(one) === ui.session && 'bg-soft')} onClick=${() => openChat(one)}>
            <span class="flex h-5 items-center"><${Dot} s=${one} /></span><span class="min-w-0 flex-1"><span class="flex gap-2"><span class="flex-1 truncate text-sm font-medium">${nameOf(one)}</span><span class="text-xs text-dim md:group-focus-within:opacity-0 md:group-hover:opacity-0">${ago(one.at)}</span></span>
            <span class="block truncate text-xs text-dim">${one.folder}${live(one) && glance(one) ? `: ${glance(one).split('\n').pop()}` : ''}</span></span></button>
          <button type="button" class="icon absolute top-1 right-1.5 hidden md:inline-flex md:opacity-0 md:group-focus-within:opacity-100 md:group-hover:opacity-100" title="Rename" aria-label=${`Rename ${nameOf(one)}`} onClick=${() => rename(one)}><${Icon} name="pencil" c="size-3.5" /></button></div>`)}</div>`;
      })}</nav></div>
    ${s ? html`<${Chat} key=${s.tab} s=${s} />` : html`<div class="hidden flex-1 items-center justify-center text-dim md:flex">Choose a session</div>`}
  </div>`;
}

// ---- Dialogs ----

const sure = (title, about, button, run) => set({ dialog: { title, about, button, run, danger: true } });
const prompt = (title, label, button, run) => set({ dialog: { title, button, fields: [{ id: 'value', label }], run: f => run(f.value) } });

/** `over` is one above another, which keeps what was typed there. */
function Dialog({ at = 'dialog' }) {
  const d = ui[at];
  const el = useRef();
  const [busyNow, setBusy] = useState(false);
  useEffect(() => {
    if (d && !el.current.open) el.current.showModal();
    if (d) (el.current.querySelector('[data-first]') || el.current.querySelector('input, textarea'))?.focus();
  }, [d]);
  if (!d) return null;
  const end = () => set({ [at]: null });
  const submit = async e => {
    e.preventDefault();
    const values = Object.fromEntries(new FormData(e.target));
    if (d.fields?.some(f => !f.optional && !String(values[f.id] ?? '').trim())) return;
    setBusy(true);
    const done = d.run ? await d.run(values) : true;
    setBusy(false);
    if (done !== null && done !== false && ui[at] === d) end();
  };
  return html`<dialog ref=${el} class="m-auto w-[min(34rem,calc(100vw-2rem))] rounded-3xl border border-line bg-page p-0 text-ink shadow-2xl backdrop:bg-black/40" onClose=${end} onClick=${e => { if (e.target === el.current) end(); }}>
    ${d.body ? html`<${d.body} end=${end} />` : html`<form class="space-y-4 p-6" onSubmit=${submit}>
      <h2 class="text-lg font-semibold">${d.title}</h2>${d.about && html`<p class="max-h-[60vh] overflow-y-auto leading-relaxed whitespace-pre-wrap text-dim">${d.about}</p>`}
      ${d.fields?.map(f => html`<label class="block space-y-1.5"><span class="text-sm font-medium">${f.label}</span>
        ${f.options ? html`<select name=${f.id} class="field">${f.options.map(([v, t]) => html`<option value=${v}>${t}</option>`)}</select>`
        : f.long ? html`<textarea name=${f.id} rows="10" class="field h-auto py-2 font-mono text-[.8rem]">${f.value}</textarea>`
        : html`<input name=${f.id} value=${f.value} onFocus=${e => f.value && e.target.select()} type=${f.secret ? 'password' : 'text'} list=${f.from ? `list-${f.id}` : null} autocomplete="off" spellcheck=${false} class="field" placeholder=${f.hint} />`}${f.from && html`<datalist id=${`list-${f.id}`}>${f.from.map(o => html`<option value=${o} />`)}</datalist>`}</label>`)}
      <div class="flex justify-end gap-2 pt-2">${d.button && html`<button type="button" class="btn" data-first=${d.danger ? '' : null} onClick=${end}>Cancel</button>`}
        <button class=${cx('btn btn-main', d.danger && 'border-bad! bg-bad! text-white!')} disabled=${busyNow}>${busyNow && d.wait || d.button || 'OK'}</button></div></form>`}
  </dialog>`;
}

/** Finds a folder by typing. */
function Folders({ chosen, choose }) {
  const [all, setAll] = useState(null);
  const [text, setText] = useState('');
  const [at, setAt] = useState(0);
  useEffect(() => { read('repos').then(setAll, () => setAll([])); }, []);
  const words = text.trim().toLowerCase().split(/\s+/);
  const place = r => r.name.toLowerCase().startsWith(words[0]) ? 0 : r.name.toLowerCase().includes(words[0]) ? 1 : 2;
  const found = (all || []).filter(r => words.every(w => r.path.toLowerCase().includes(w))).sort((a, b) => words[0] ? place(a) - place(b) : 0).slice(0, 50);
  if (/[\\/]/.test(text)) found.push({ path: text.trim(), name: 'This folder', place: text.trim() });
  const keys = e => {
    const step = { ArrowDown: 1, ArrowUp: -1 }[e.key];
    if (step) { e.preventDefault(); setAt(Math.max(0, Math.min(found.length - 1, at + step))); }
    if (e.key === 'Enter') { e.preventDefault(); if (found[at]) choose(found[at]); }
  };
  if (chosen) return html`<button type="button" class="flex w-full items-center gap-2.5 rounded-xl border border-line px-3 py-2 text-left hover:bg-soft" onClick=${() => choose(null)}><${Icon} name="folder" c="size-4 text-dim" /><span class="min-w-0 flex-1"><span class="block truncate font-medium">${chosen.name}</span><span class="block truncate text-xs text-dim">${chosen.place}</span></span><span class="text-sm text-dim">Change</span></button>`;
  return html`<div><input type="text" class="field" data-first="" placeholder="Search a folder, or type a whole path" aria-label="Folder" value=${text} onInput=${e => { setText(e.target.value); setAt(0); }} onKeyDown=${keys} />
    <ul class="mt-2 h-64 overflow-y-auto">${all === null && html`<li class="p-3 text-dim">Reading...</li>`}
      ${found.map((r, n) => html`<li><button type="button" class=${cx('flex w-full items-center gap-2.5 rounded-xl px-3 py-1.5 text-left hover:bg-soft', n === at && 'bg-soft')} onClick=${() => choose(r)}><${Icon} name="folder" c="size-4 text-dim" /><span class="min-w-0"><span class="block truncate text-sm font-medium">${r.name}</span><span class="block truncate text-xs text-dim">${r.place}</span></span></button></li>`)}
      ${all && !found.length && html`<li class="p-3 text-sm text-dim">No folder has that in its name. You can also type a whole path.</li>`}</ul></div>`;
}

/** Saves the key for a provider. In the dialog above the one for the new session. */
const providerKey = (p, saved, then) => set({ over: { title: saved ? `Use your saved key for ${p.name}?` : `Your key for ${p.name}`, button: saved ? 'Use it' : 'Save',
  about: `${saved ? `You have a key called ${p.key}.` : `It is encrypted on ${state.host || 'this computer'} as ${p.key}.`} Sessions with ${p.name} send your code and the conversation to ${p.name}, and are paid with this key.`,
  fields: saved ? [] : [{ id: 'value', label: 'API key', secret: true }],
  run: async f => { const ok = await run({ do: 'provider-key', provider: p.id, value: f.value || '' }); if (ok) then(); return ok; } } });

function NewSession({ end }) {
  const [folder, setFolder] = useState(null);
  const [text, setText] = useState('');
  const [last, setLast] = useState(false);
  const [use, setUse] = useState({ mode: '', model: '', effort: '', provider: '' });
  const [keys, setKeys] = useState({});
  useEffect(() => { read('providers').then(setKeys, () => {}); }, []);
  // A model belongs to whoever answers.
  const answers = provider => setUse({ ...use, provider, model: '' });
  const choose = p => !p || keys[p.id] === 'ready' ? answers(p?.id || '') : providerKey(p, keys[p.id] === 'ask', () => { setKeys({ ...keys, [p.id]: 'ready' }); answers(p.id); });
  const [busyNow, setBusy] = useState(false);
  const go = async () => {
    if (!folder || busyNow || !ready()) return;
    setBusy(true);
    expect();
    const ok = await run({ do: 'new', folder: folder.path, last, message: text, ...use, provider: last ? '' : use.provider });
    setBusy(false);
    if (ok) end(); else expected = null;
  };
  return html`<div class="space-y-4 p-6"><h2 class="text-lg font-semibold">New session</h2>
    <${Folders} chosen=${folder} choose=${setFolder} />
    ${folder && !last && providers().length > 0 && html`<div class="flex flex-wrap items-center gap-2 text-sm" role="group" aria-label="Who answers"><span class="text-dim">Answered by</span>
      ${[null, ...providers()].map(p => { const on = use.provider === (p?.id || ''); return html`<button type="button" aria-pressed=${String(on)} class=${cx('btn btn-sm', on && 'btn-main')} onClick=${() => choose(p)}>${p?.name || 'Claude'}</button>`; })}</div>`}
    ${folder && html`<div class="rounded-2xl border border-line p-2 focus-within:border-ink" data-files=""><div class="px-2 pt-1 pb-2"><${Box} files focus rows=${3} value=${text} onInput=${setText} onSend=${go} placeholder=${`What should ${providerOf(use)?.name || 'Claude'} do? (optional)`} /></div>
      <div class="flex"><${Settings} list=${[use]} up use=${(f, v) => setUse({ ...use, [f]: v })} /><span class="flex-1" /><${Mic} value=${text} onInput=${setText} /><${Clip} value=${text} onInput=${setText} /></div></div>
      <label class="flex items-center gap-2 text-sm"><input type="checkbox" class="size-4 accent-ink" checked=${last} onChange=${e => { setLast(e.target.checked); answers(''); }} />Go on with the last conversation in this folder</label>`}
    <div class="flex justify-end gap-2"><button type="button" class="btn" onClick=${end}>Cancel</button><button type="button" class="btn btn-main" disabled=${!folder || busyNow} onClick=${go}>${busyNow ? 'Starting...' : 'Start'}</button></div></div>`;
}
const newSession = () => set({ dialog: { body: NewSession }, palette: false });

const chooseFolder = (title, use) => set({ dialog: { body: ({ end }) => html`<div class="space-y-4 p-6"><h2 class="text-lg font-semibold">${title}</h2>
  <${Folders} choose=${async r => { if (r && await use(r.path)) end(); }} /><div class="flex justify-end"><button type="button" class="btn" onClick=${end}>Cancel</button></div></div>` } });

async function away() {
  if (state.away) {
    const text = await run({ do: 'away', on: false }, true);
    if (text) set({ dialog: { title: 'You are back', about: text.trim() || 'Nobody asked anything while you were away.' } });
    return;
  }
  const { rules } = await read('away').catch(() => ({ rules: '' }));
  set({ dialog: {
    title: 'Let a deputy answer while you are away?', button: 'Start away mode',
    about: 'Another Claude session answers the questions of the others by your rules, and holds what it is unsure about. You see everything it answered when you come back.',
    fields: [{ id: 'rules', label: 'Your rules', long: true, value: rules }], run: f => run({ do: 'away', on: true, rules: f.rules }),
  } });
}

const NEWS = 'https://github.com/msanlisavas/sessionherd/releases/tag/v';
const updateNow = () => set({ dialog: { title: `Update to sherd ${state.update}?`, button: 'Update', wait: 'Updating...',
  about: 'Your sessions keep running. This page closes, and the new version opens in a page of its own.',
  run: async () => {
    if (!await run({ do: 'update' }, true)) return false;
    over = ['sherd was updated', 'The new version opens in a page of its own, and you can close this one. If none opens, type this in a terminal:'];
    tell();
    draw();
  } } });

/** The version, and a newer one if there is. */
const Version = ({ c }) => html`<div class=${cx('text-xs text-dim', c)}>${state.host && html`<p class="mb-2 truncate px-3 text-sm font-medium text-busy" title="These sessions run on another computer">On ${state.host}</p>`}${state.update && !state.host && html`<div class="mb-2 space-y-2 rounded-2xl border border-line bg-page p-3 text-sm text-ink"><p>sherd ${state.update} is available</p>
  <div class="flex items-center gap-3"><button type="button" class="btn btn-main btn-sm" onClick=${updateNow}>Update</button><a class="text-xs text-dim underline underline-offset-2 hover:text-ink" href=${NEWS + state.update} target="_blank" rel="noopener noreferrer">What is new</a></div></div>`}
  <a class="px-3 hover:text-ink" href=${NEWS + state.version} target="_blank" rel="noopener noreferrer">Version ${state.version}</a></div>`;

/** Ctrl+K: goes anywhere and starts anything by typing. */
function Palette() {
  const [text, setText] = useState('');
  const [at, setAt] = useState(0);
  const el = useRef();
  useEffect(() => { el.current.showModal(); }, []);
  const end = () => set({ palette: false });
  const live1 = state.sessions.filter(live);
  const all = [
    ...ordered().map(s => ({ name: nameOf(s), about: `${s.folder}, ${statusText(s).toLowerCase()}`, s, run: () => openChat(s) })),
    { name: 'New session', icon: 'plus', run: newSession },
    { name: 'Search all conversations', icon: 'search', run: () => set({ page: 'search', query: '' }) },
    ...PAGES.map(([id, name, icon]) => ({ name, about: 'Page', icon, run: () => set({ page: id }) })),
    live1.length > 0 && { name: 'Auto mode for all open sessions', icon: 'check', run: () => change(live1, 'mode', 'auto') },
    live1.length > 0 && { name: 'Ask first in all open sessions', icon: 'check', run: () => change(live1, 'mode', 'manual') },
    ...(live1.length ? state.models.filter(m => m !== 'other...').map(m => ({ name: `Use ${m} in all open sessions`, icon: 'check', run: () => change(live1, 'model', m) })) : []),
    live1.some(busy) && { name: 'Stop everything that works', icon: 'stop', run: () => stop(live1.filter(busy)) },
    state.update && { name: `Update sherd to ${state.update}`, icon: 'up', run: updateNow },
    Recognition && { name: 'Voice language', about: state.voice ? languageName(state.voice) : 'Speak instead of typing', icon: 'mic', run: () => voiceLanguage() },
    { name: state.away ? 'End away mode' : 'Start away mode', icon: 'moon', run: away },
  ].filter(Boolean);
  const words = text.toLowerCase().split(/\s+/).filter(Boolean);
  const found = all.filter(a => words.every(w => `${a.name} ${a.about || ''}`.toLowerCase().includes(w))).slice(0, 40);
  if (text.trim().length > 1) found.push({ name: `Search all conversations for "${text.trim()}"`, icon: 'search', run: () => set({ page: 'search', query: text.trim() }) });
  const go = a => { end(); a?.run(); };
  const keys = e => {
    const step = { ArrowDown: 1, ArrowUp: -1 }[e.key];
    if (step) { e.preventDefault(); const n = Math.max(0, Math.min(found.length - 1, at + step)); setAt(n); el.current.querySelectorAll('li')[n]?.scrollIntoView({ block: 'nearest' }); }
    if (e.key === 'Enter') { e.preventDefault(); go(found[at]); }
  };
  return html`<dialog ref=${el} class="mx-auto mt-[12vh] w-[min(36rem,calc(100vw-2rem))] overflow-hidden rounded-3xl border border-line bg-page p-0 text-ink shadow-2xl backdrop:bg-black/40" onClose=${end} onClick=${e => { if (e.target === el.current) end(); }}>
    <input type="text" autofocus class="h-14 w-full border-b border-line bg-transparent px-5 placeholder:text-dim" placeholder="Go to a session or do something" aria-label="Go to a session or do something" value=${text} onInput=${e => { setText(e.target.value); setAt(0); }} onKeyDown=${keys} />
    <ul class="max-h-[50vh] overflow-y-auto p-2">${found.map((a, n) => html`<li><button type="button" class=${cx('flex w-full items-center gap-3 rounded-xl px-3 py-2 text-left hover:bg-soft', n === at && 'bg-soft')} onClick=${() => go(a)}>
      <span class="flex w-4 justify-center">${a.s ? html`<${Dot} s=${a.s} />` : html`<${Icon} name=${a.icon} c="size-4 text-dim" />`}</span><span class="min-w-0 flex-1 truncate text-sm">${a.name}</span><span class="max-w-56 truncate text-xs text-dim">${a.about}</span></button></li>`)}
      ${!found.length && html`<li class="p-4 text-sm text-dim">Nothing fits that.</li>`}</ul></dialog>`;
}

// ---- The other pages ----

/** Reads what a page shows, and reads it again when `again` is called. */
function useData(what) {
  const [data, setData] = useState(null);
  const now = useRef(what);
  now.current = what;
  const again = () => read(what).then(d => { if (now.current === what) setData([what, d]); }, e => note(e.message, true));
  useEffect(() => { again(); }, [what]);
  return [data?.[0] === what ? data[1] : null, again];
}

const Page = ({ title, about, action, children }) => html`<div class="mx-auto w-full max-w-4xl px-4 py-6 pb-28 md:px-8 md:py-8"><div class="mb-6 flex flex-wrap items-start gap-3"><div class="min-w-60 flex-1"><h1 class="text-2xl font-semibold tracking-tight">${title}</h1>${about && html`<p class="mt-1 text-dim">${about}</p>`}</div>${action}</div>${children}</div>`;
const Reading = () => html`<p class="text-dim">Reading...</p>`;

const LIMITS = { five_hour: '5 hours', seven_day: '7 days', seven_day_opus: '7 days, Opus', seven_day_sonnet: '7 days, Sonnet' };
const limitsOf = l => Object.entries(l.limits || {}).filter(([, v]) => typeof v?.used_percentage === 'number');

function Bar({ value, c = 'bg-ink' }) {
  return html`<div class="h-1.5 overflow-hidden rounded-full bg-soft"><div class=${cx('h-full rounded-full', c)} style=${{ width: `${Math.max(1, Math.min(100, value))}%` }} /></div>`;
}
const hot = n => n >= 90 ? 'bg-bad' : n >= 70 ? 'bg-need' : 'bg-ink';

function Usage() {
  const [week, setWeek] = useState(false);
  const [data] = useData(week ? 'week' : 'usage');
  const limits = state.limits.filter(l => limitsOf(l).length);
  const tab = (name, on) => html`<button type="button" aria-pressed=${String(week === on)} class=${cx('btn btn-sm', week === on && 'btn-main')} onClick=${() => setWeek(on)}>${name}</button>`;
  return html`<${Page} title="Usage" about="How much is left, and which sessions used it">
    ${limits.map(l => html`${limits.length > 1 && html`<h2 class="mb-2 font-semibold">${l.account}</h2>`}<div class="mb-6 grid gap-4 sm:grid-cols-2">${limitsOf(l).map(([id, v]) => html`<div class="card space-y-3 p-5">
      <div class="flex items-baseline justify-between"><span class="text-sm text-dim">${LIMITS[id] || id.replace(/_/g, ' ')}</span><span class="text-xs text-dim">starts again in ${until(v.resets_at)}</span></div>
      <div class="text-3xl font-semibold tracking-tight">${Math.round(100 - v.used_percentage)}% <span class="text-base font-normal text-dim">left</span></div><${Bar} value=${v.used_percentage} c=${hot(v.used_percentage)} /></div>`)}</div>`)}
    ${!limits.length && html`<p class="mb-6 rounded-2xl bg-soft px-4 py-3 text-sm">What is left of your limit shows up here once a session with the status line of sherd has got an answer. sherd install sets it up.</p>`}
    <div class="mb-3 flex items-center gap-2"><h2 class="flex-1 font-semibold">What used it</h2>${tab('Last 5 hours', false)}${tab('Last 7 days', true)}</div>
    ${!data ? html`<${Reading} />` : html`
      ${!data.length && html`<p class="text-dim">No session used anything in this time.</p>`}
      ${data.map(a => html`${data.length > 1 && html`<h3 class="mt-4 mb-2 text-sm font-medium">${a.account}</h3>`}<ul class="card divide-y divide-line">${a.sessions.slice(0, 15).map(u => {
        const s = state.sessions.find(s => s.session === u.id);
        return html`<li class="flex items-center gap-4 px-4 py-3"><span class="w-11 text-right font-semibold tabular-nums">${u.share < 1 ? '<1' : Math.round(u.share)}%</span>
          <div class="min-w-0 flex-1 space-y-1.5"><div class="truncate"><span class="font-medium">${u.title}</span> <span class="text-sm text-dim">${u.folder}</span></div><${Bar} value=${u.share} /><div class="text-xs text-dim">${u.model}, ${u.why}</div></div>
          ${s && live(s) && !s.waiting && html`<button type="button" class="btn btn-sm hidden sm:inline-flex" title="Makes the conversation shorter, so that every answer uses less" onClick=${async () => { if (await send([s], '/compact')) note('Compacting. The next answers use less.'); }}>Compact</button>`}
          ${s && html`<button type="button" class="btn btn-sm" onClick=${() => openChat(s)}>Open</button>`}</li>`;
      })}${(a.sessions.length > 15 || a.scripts > 0) && html`<li class="px-4 py-3 text-sm text-dim">${[a.sessions.length > 15 && many(a.sessions.length - 15, 'more session'), a.scripts > 0 && `${a.scripts} without a name, such as claude -p in scripts (${Math.round(a.scripts_share)}%)`].filter(Boolean).join(' and ')}</li>`}</ul>`)}
      <p class="mt-4 text-sm text-dim">Shares are estimated from the conversations on this computer. Other devices and claude.ai count towards the same limit but are not in here.</p>`}<//>`;
}

function Accounts() {
  const [data, again] = useData('accounts');
  const act = async (job, quiet) => { const ok = await run(job, quiet); if (ok) again(); return ok; };
  const newKey = account => set({ dialog: { title: `An API key for ${account}`, button: 'Save and pay with it', fields: [{ id: 'name', label: 'Name', hint: 'CLIENT_KEY' }, { id: 'value', label: 'The key', secret: true }],
    run: f => act({ do: 'save-key', name: f.name.trim(), value: f.value, account }) } });
  const add = () => set({ dialog: { title: 'Add an account', button: 'Add account', fields: [{ id: 'name', label: 'Name', hint: 'work' }, { id: 'how', label: 'What pays', options: [['', 'A subscription'], ['key', 'An API key']] }],
    run: f => act({ do: 'add-account', name: f.name.trim(), apiKey: f.how === 'key' }) } });
  const pays = a => {
    const now = a.pays === 'subscription' ? 'subscription' : a.key ? 'key ' + a.key : a.pays || '';
    const options = [!now && ['', 'Choose what pays'], ['subscription', 'Subscription'], ['api-key', 'ANTHROPIC_API_KEY'], ...data.keys.map(k => ['key ' + k, `Key ${k}`]), ['new', 'Another API key...']].filter(Boolean);
    return html`<select class="field w-auto" aria-label=${`What pays for ${a.name}`} value=${now} onChange=${e => {
      const v = e.target.value;
      e.target.value = now;
      if (v === 'new') return newKey(a.name);
      act({ do: 'pays', account: a.name, how: v === 'subscription' ? v : 'api-key', key: v.startsWith('key ') ? v.slice(4) : null });
    }}>${options.map(([v, t]) => html`<option value=${v} selected=${v === now}>${t}</option>`)}</select>`;
  };
  return html`<${Page} title="Accounts" about="Which Claude account your projects use, and what pays for it" action=${html`<button type="button" class="btn btn-main" onClick=${add}><${Icon} name="plus" /> Add account</button>`}>
    ${!data ? html`<${Reading} />` : html`
      ${data.overriding && data.accounts.some(a => !a.pays) && html`<p class="mb-4 rounded-2xl border border-need/40 bg-need/5 px-4 py-3 text-sm">${data.overriding} is set on this computer. Claude Code may use it instead of a subscription, and claude -p always does. Choose what pays for each account.</p>`}
      <${LimitChoice} data=${data} act=${act} />
      <div class="space-y-4">${data.accounts.map(a => html`<section class="card p-5"><div class="flex flex-wrap items-center gap-3"><div class="min-w-40 flex-1"><h2 class="font-semibold">${a.name}</h2><p class="text-sm text-dim">${a.login || 'Not signed in'}</p></div>${pays(a)}
          ${a.name !== 'default' && html`<button type="button" class="btn" onClick=${() => act({ do: 'sign-in', name: a.name })}>Sign in</button>
            <button type="button" class="btn btn-bad" onClick=${() => sure(`Remove ${a.name}?`, `Its login and conversations stay in ${a.dir}.`, 'Remove', () => act({ do: 'remove-account', name: a.name }))}>Remove</button>`}</div>
        ${a.name === 'default' ? html`<p class="mt-3 text-sm text-dim">Used in every folder that no other account has.</p>` : html`<ul class="mt-4 space-y-1">${a.folders.map(f => html`<li class="flex items-center gap-2 rounded-xl bg-soft py-1 pr-1 pl-3 text-sm"><span class="min-w-0 flex-1 truncate">${f}</span><button type="button" class="icon" aria-label=${`Take ${f} away from ${a.name}`} onClick=${() => act({ do: 'use', account: 'default', folder: f })}><${Icon} name="x" /></button></li>`)}
          <li><button type="button" class="btn btn-sm mt-1" onClick=${() => chooseFolder(`Which folder uses ${a.name}?`, folder => act({ do: 'use', account: a.name, folder }))}><${Icon} name="plus" /> Add a folder</button></li></ul>`}</section>`)}</div>
      <p class="mt-4 text-sm text-dim">An account is used in its folders and everything below them. Existing conversations stay with the account they were made with, unless you move them.</p>`}<//>`;
}

/** What is in a file that was dropped on the keys: an SSH key, the lines of a .env file, or one key. */
async function readKey(file) {
  if (file.size > 64 * 1024) throw Error('is too large for a key');
  const text = (await file.text()).replace(/^\uFEFF/, '').trim();
  if (!text) throw Error('is empty');
  if (text.includes('\0')) throw Error('is not a text file');
  if (text.startsWith('PuTTY-User-Key-File')) throw Error('is a key of PuTTY. Open it in PuTTYgen, choose Conversions, Export OpenSSH key, and drop that file');
  if (/^(ssh-|ecdsa-sha2-|sk-)\S+ AAAA|^---- BEGIN SSH2 PUBLIC/.test(text)) throw Error('is the public half of an SSH key. Drop the file without .pub');
  const name = file.name.replace(/\.(pem|key|txt|env)$/i, '').replace(/^\.+/, '').replace(/[^\w.-]+/g, '-').replace(/^-+|-+$/g, '');
  if (/^-----BEGIN .*PRIVATE KEY-----/m.test(text)) return { kind: 'ssh', text, name };
  const lines = text.split(/\r?\n/).map(l => l.trim()).filter(l => l && !l.startsWith('#'));
  const pairs = lines.filter(l => /^(export )?\w+\s*=/.test(l)).length;
  if (pairs && (/\.env\b/i.test(file.name) || pairs === lines.length)) return { kind: 'env', text, name: /^(env|local|production|development)?$/.test(name) || /^\.env/i.test(file.name) ? '' : name, count: pairs };
  if (lines.length === 1) return { kind: 'key', text, name };
  throw Error('is no SSH key, no .env file and no single key');
}

/** Whether an SSH key needs its passphrase. The beginning says "openssh-key-v1", and "none" as its cipher. */
const isLocked = text => text.includes('BEGIN OPENSSH') ? !text.split(/\r?\n/).filter(l => !l.startsWith('-----')).join('').startsWith('b3BlbnNzaC1rZXktdjEAAAAABG5vbm') : text.includes('ENCRYPTED');

const samePlace = (a, b) => { const plain = p => p.replaceAll('\\', '/').toLowerCase(); return plain(a) === plain(b); };

/** Which projects may use a key: all, or those that are ticked. "chosen" is a list of folders, "*" stands for all. */
function Who({ chosen, choose, known = [] }) {
  const [all, setAll] = useState(null);
  const [text, setText] = useState('');
  useEffect(() => { read('repos').then(setAll, () => setAll([])); }, []);
  const every = chosen.includes('*');
  const last = useRef([]);
  const option = (on, name, about, pick) => html`<label class="flex cursor-pointer gap-3 rounded-xl px-3 py-2 hover:bg-soft"><input type="radio" name="who" class="mt-1 size-4 accent-ink" checked=${on} onChange=${pick} /><span><span class="block text-sm font-medium">${name}</span><span class="block text-sm text-dim">${about}</span></span></label>`;
  const has = path => chosen.some(p => samePlace(p, path));
  const flip = path => choose(has(path) ? chosen.filter(p => !samePlace(p, path)) : [...chosen, path]);
  const words = text.trim().toLowerCase().split(/\s+/);
  const extra = known.filter(k => !(all || []).some(r => samePlace(r.path, k.id))).map(k => ({ path: k.id, name: k.name.split(/[\\/]/).pop(), place: k.name }));
  // Those that were ticked when it opened come first and stay in their place.
  const [first] = useState(chosen);
  const before = r => first.some(p => samePlace(p, r.path)) ? 0 : 1;
  const found = [...extra, ...(all || [])].filter(r => words.every(w => r.path.toLowerCase().includes(w))).sort((a, b) => before(a) - before(b)).slice(0, 80);
  return html`<div class="space-y-2"><div class="-mx-3" role="radiogroup" aria-label="Who may use it">
    ${option(every, 'Every project', 'Nobody asks you again', () => { last.current = chosen; choose(['*']); })}
    ${option(!every, 'Only the projects I choose', 'Any other asks you once', () => choose(last.current))}</div>
    ${!every && html`<input type="text" class="field" placeholder="Search a project" aria-label="Search a project" value=${text} onInput=${e => setText(e.target.value)} onKeyDown=${e => { if (e.key === 'Enter') e.preventDefault(); }} />
      <ul class="h-40 overflow-y-auto">${all === null && html`<li class="p-3 text-dim">Reading...</li>`}${found.map(r => html`<li key=${r.path}><label class="flex w-full cursor-pointer items-center gap-2.5 rounded-xl px-3 py-1.5 hover:bg-soft"><input type="checkbox" class="size-4 accent-ink" checked=${has(r.path)} onChange=${() => flip(r.path)} /><span class="min-w-0"><span class="block truncate text-sm font-medium">${r.name}</span><span class="block truncate text-xs text-dim">${r.place}</span></span></label></li>`)}
      ${all && !found.length && html`<li class="p-3 text-sm text-dim">No project has that in its name</li>`}</ul>`}</div>`;
}

/** Changes who may use some keys. */
function KeyWho({ keys, title, act, end }) {
  const places = keys.flatMap(k => k.places).filter((p, n, all) => !p.id.startsWith('account:') && all.findIndex(o => o.id === p.id) === n);
  const [chosen, choose] = useState(places.map(p => p.id));
  const [busyNow, setBusy] = useState(false);
  const go = async e => {
    e.preventDefault();
    setBusy(true);
    const ok = await act({ do: 'key-projects', names: keys.map(k => k.name), projects: chosen });
    setBusy(false);
    if (ok) end();
  };
  return html`<form class="space-y-4 p-6" onSubmit=${go}><h2 class="text-lg font-semibold">Who may use ${title}?</h2>
    <${Who} chosen=${chosen} choose=${choose} known=${places.filter(p => p.id !== '*')} />
    <div class="flex justify-end gap-2"><button type="button" class="btn" onClick=${end}>Cancel</button><button class="btn btn-main" disabled=${busyNow}>Save</button></div></form>`;
}

const KINDS = { ssh: 'SSH key', env: 'Lines of a .env file', key: 'One key' };

/** Saves a key that is typed, pasted or dropped. Of several files, one after the other. */
function KeyForm({ fixed, files, taken, act, end }) {
  const [rest, setRest] = useState(files);
  const [from, setFrom] = useState(null);
  const [name, setName] = useState('');
  const [value, setValue] = useState('');
  const [pass, setPass] = useState('');
  const [who, setWho] = useState([]);
  const [busyNow, setBusy] = useState(false);
  const saved = useRef([]);
  const picker = useRef();
  const take = async list => {
    for (const [n, file] of list.entries()) {
      try {
        const got = await readKey(file);
        if (fixed && got.kind === 'env') throw Error('has several keys. Drop it on the page instead');
        setFrom({ ...got, file: file.name, locked: got.kind === 'ssh' && isLocked(got.text) });
        setName(got.name);
        setPass('');
        setRest(list.slice(n + 1));
        return true;
      } catch (e) { note(`${file.name} ${e.message}`, true); }
    }
    setRest([]);
    return false;
  };
  useEffect(() => { if (files.length) take(files).then(ok => ok || end()); }, []);
  const paste = e => {
    const text = e.clipboardData.getData('text');
    // A password field would drop the line breaks.
    if (!text.includes('PRIVATE KEY-----')) return;
    e.preventDefault();
    take([new File([text], 'pasted.key')]).then(() => setName(name));
  };
  const env = from?.kind === 'env';
  const go = async e => {
    e.preventDefault();
    const wanted = fixed || name.trim();
    const what = from ? from.text : value;
    if (busyNow || !wanted || !what.trim() || from?.locked && !pass) return;
    if (!fixed && !env && [...taken, ...saved.current].includes(wanted)) return note(`There is a key ${wanted} already. Choose another name, or use Replace.`, true);
    setBusy(true);
    const ok = await act(env ? { do: 'import-keys', group: wanted.replace(/\/+$/, ''), text: what, projects: who } : { do: 'save-key', name: wanted, value: what, passphrase: pass || null, projects: fixed ? null : who });
    setBusy(false);
    if (!ok) return;
    if (!env) saved.current.push(wanted);
    if (!rest.length || !await take(rest)) end();
  };
  const field = (label, input) => html`<label class="block space-y-1.5"><span class="text-sm font-medium">${label}</span>${input}</label>`;
  return html`<form class="space-y-4 p-6" data-files="" onSubmit=${go}><span data-box="" onfiles=${e => take(fixed ? e.detail.slice(0, 1) : e.detail)} />
    <h2 class="text-lg font-semibold">${fixed ? `A new value for ${fixed}` : 'Save a key'}</h2><p class="text-dim">It is encrypted on this computer and never shown again.</p>
    ${!fixed && field(env ? 'Begin the names with' : 'Name', html`<input type="text" class="field" autocomplete="off" spellcheck=${false} placeholder=${env ? 'shop' : from?.kind === 'ssh' ? 'my-server' : 'STRIPE_KEY'} value=${name} onInput=${e => setName(e.target.value)} />`)}
    ${from ? html`<div class="flex items-center gap-2.5 rounded-xl border border-line px-3 py-2"><${Icon} name="file" c="size-4 text-dim" /><span class="min-w-0 flex-1"><span class="block truncate font-medium">${from.file}</span><span class="block truncate text-xs text-dim">${KINDS[from.kind]}${env ? `: ${many(from.count, 'line')}` : ''}</span></span><button type="button" class="icon" aria-label="Take the file away" onClick=${() => setFrom(null)}><${Icon} name="x" /></button></div>`
      : field('The key, password or passphrase', html`<input type="password" class="field" autocomplete="off" value=${value} onInput=${e => setValue(e.target.value)} onPaste=${paste} />`)}
    ${from?.locked && field('Its passphrase', html`<input type="password" class="field" autocomplete="off" value=${pass} onInput=${e => setPass(e.target.value)} />`)}
    ${!from && html`<button type="button" class="flex w-full items-center justify-center gap-2.5 rounded-xl border border-line px-3 py-2 text-sm text-dim hover:bg-soft" onClick=${() => picker.current.click()}><${Icon} name="clip" c="size-4" />Drop a file here or choose one: ${fixed ? 'an SSH key' : 'an SSH key or a .env file'}</button>`}
    <input ref=${picker} type="file" class="hidden" tabindex="-1" aria-hidden="true" multiple=${!fixed} onChange=${e => { const list = [...e.target.files]; e.target.value = ''; take(list); }} />
    ${!fixed && html`<div class="space-y-1.5"><p class="text-sm font-medium">Who may use it</p><${Who} chosen=${who} choose=${setWho} /></div>`}
    ${rest.length > 0 && html`<p class="text-sm text-dim">Then ${many(rest.length, 'more file')}</p>`}
    <div class="flex justify-end gap-2 pt-2"><button type="button" class="btn" onClick=${end}>Cancel</button><button class="btn btn-main" disabled=${busyNow}>Save</button></div></form>`;
}

function Keys() {
  const [data, again] = useData('keys');
  const act = async job => { const ok = await run(job); if (ok) again(); return ok; };
  const save = (name, files = []) => set({ dialog: { body: ({ end }) => html`<${KeyForm} fixed=${name} files=${files} taken=${data.keys.map(k => k.name)} act=${act} end=${end} />` } });
  const who = (keys, title) => set({ dialog: { body: ({ end }) => html`<${KeyWho} keys=${keys} title=${title} act=${act} end=${end} />` } });
  // The keys of one .env file belong together.
  const teams = [...new Set((data?.keys || []).filter(k => k.name.includes('/')).map(k => k.name.slice(0, k.name.lastIndexOf('/') + 1)))].map(team => [team, data.keys.filter(k => !k.error && k.name.startsWith(team))]).filter(([, keys]) => keys.length > 1);
  return html`<${Page} title="Keys" about="Claude uses these by name and never sees them" action=${html`<button type="button" class="btn btn-main" onClick=${() => save()}><${Icon} name="plus" /> Save a key</button>`}>
    ${!data ? html`<${Reading} />` : html`<div class="min-h-[60vh]" data-files=""><span data-box="" onfiles=${e => save(null, e.detail)} />
      <p class="mb-4 rounded-2xl border border-line p-4 text-center text-sm text-dim">Drop SSH keys, .env files or files with a key anywhere here</p>
      ${!data.keys.length && html`<p class="py-12 text-center text-dim">No keys saved yet. Save one here, or tell Claude what you want done: it asks for the key in a window of its own.</p>`}
      ${teams.length > 0 && html`<div class="mb-4 flex flex-wrap gap-2">${teams.map(([team, keys]) => html`<button type="button" class="btn btn-sm" onClick=${() => who(keys, `the ${keys.length} keys of ${team}`)}><${Icon} name="users" c="size-4" /> Who may use ${team}</button>`)}</div>`}
      <div class="space-y-3">${data.keys.map(k => html`<section class="card p-4"><div class="flex flex-wrap items-center gap-2"><div class="min-w-40 flex-1"><h2 class="font-mono text-sm font-medium">${k.name}</h2><p class=${cx('text-sm', k.error ? 'text-bad' : 'text-dim')}>${k.error || (k.ssh ? 'SSH key. ' : '') + (!k.hidden ? 'A setting, shown in output' : k.places.some(p => p.id === '*') ? 'Every project may use it' : k.places.length ? 'These may use it' : 'Each project asks you first')}</p></div>
          ${!k.error && html`<button type="button" class="btn btn-sm" onClick=${() => who([k], k.name)}>Who may use it</button>`}<button type="button" class="btn btn-sm" onClick=${() => save(k.name)}>Replace</button><button type="button" class="btn btn-sm btn-bad" onClick=${() => sure(`Delete ${k.name}?`, 'It cannot be brought back.', 'Delete', () => act({ do: 'remove-key', name: k.name }))}>Delete</button></div>
        ${k.places.some(p => p.id !== '*') && html`<div class="mt-3 flex flex-wrap gap-1.5">${k.places.filter(p => p.id !== '*').map(p => html`<span class="flex items-center rounded-full bg-soft pl-3 text-sm">${p.name}<button type="button" class="icon size-7" aria-label=${`Do not allow ${k.name} in ${p.name}`} onClick=${() => act({ do: 'disallow', name: k.name, project: p.id })}><${Icon} name="x" c="size-3.5" /></button></span>`)}</div>`}</section>`)}</div>
      <p class="mt-4 text-sm text-dim">A project that you have not chosen asks you once before it can use a key. This protects from accidents, not from a session that sets out to steal one.</p></div>`}<//>`;
}

const searches = new Map();
/** Words in every conversation on this computer. */
function Search() {
  const words = ui.query;
  const [text, setText] = useState(words);
  const [answer, setAnswer] = useState(searches.get(words) || (words ? 'busy' : null));
  useEffect(() => {
    if (answer !== 'busy') return;
    read('find=' + encodeURIComponent(words)).then(got => { searches.set(words, got); setAnswer(got); }, e => { setAnswer(null); note(e.message, true); });
  }, [answer]);
  const go = () => {
    const next = text.trim();
    if (next.length < 2) return;
    searches.delete(next);
    if (next === words) setAnswer('busy'); else set({ query: next });
  };
  const open = f => {
    const known = state.sessions.find(s => s.session === f.session);
    if (known) return openChat(known);
    const old = { tab: f.session, session: f.session, group: 'closed', title: f.title, folder: f.folder, place: f.place, at: f.at, resume: `claude --resume ${f.session}` };
    set({ old });
    openChat(old);
  };
  return html`<${Page} title="Search all conversations" about="Also old ones that no list shows any more">
    <form class="flex gap-2" onSubmit=${e => { e.preventDefault(); go(); }}><input type="text" class="field" aria-label="Words to look for" placeholder="payment error" value=${text} onInput=${e => setText(e.target.value)} /><button class="btn btn-main h-10" disabled=${text.trim().length < 2 || answer === 'busy'}>Search</button></form>
    <div class="mt-6" role="status">${answer === 'busy' ? html`<p class="text-dim">Looking through your conversations...</p>` : answer && !answer.found.length ? html`<p class="text-dim">No conversation has all of these words in one message.</p>` : ''}</div>
    ${answer?.found?.length > 0 && html`<ul class="card divide-y divide-line overflow-hidden">${answer.found.map(f => html`<li><button type="button" class="block w-full px-4 py-3 text-left hover:bg-soft" onClick=${() => open(f)}>
      <span class="flex gap-3"><span class="min-w-0 flex-1 truncate"><span class="font-medium">${f.title}</span> <span class="text-sm text-dim">${f.folder}</span></span><span class="text-xs text-dim">${ago(f.at)}</span></span>
      <span class="mt-0.5 line-clamp-2 text-sm text-dim [overflow-wrap:anywhere]">${f.you ? 'You: ' : ''}${f.before}<mark class="rounded bg-need/20 text-ink">${f.hit}</mark>${f.after}</span></button></li>`)}</ul>
      ${answer.more && html`<p class="mt-3 text-sm text-dim">There may be more. Use more words to find it.</p>`}`}<//>`;
}

/** What happens when an account has used up its limit. */
function LimitChoice({ data, act }) {
  const now = state.atLimit;
  const able = data.accounts.filter(a => a.login && a.pays !== 'api-key').map(a => a.name);
  const choose = (how, accounts = []) => act({ do: 'at-limit', how, accounts });
  const start = () => sure('Switch accounts at a limit?', 'When an account has used up its limit, sherd copies the conversation to the one with the most left and goes on there. That account can then read all of it, and so can the administrators if it belongs to an organization.\n\nAnthropic does not say clearly whether switching between your own accounts at a limit is fine. This is your decision.', 'Switch at a limit', () => choose('switch', able));
  const flip = name => {
    const pool = now.accounts.includes(name) ? now.accounts.filter(a => a !== name) : [...now.accounts, name];
    if (pool.length < 2) return note('At least two accounts have to stand in for each other', true);
    choose('switch', pool);
  };
  const option = (id, name, about, pick, off) => html`<label class=${cx('flex gap-3 rounded-xl px-3 py-2', off ? 'opacity-60' : 'cursor-pointer hover:bg-soft')}><input type="radio" name="at-limit" class="mt-1 size-4 accent-ink" disabled=${off} checked=${now.do === id} onChange=${e => { e.target.checked = now.do === id; pick(); }} /><span><span class="block text-sm font-medium">${name}</span><span class="block text-sm text-dim">${about}</span></span></label>`;
  return html`<section class="card mb-4 p-5"><h2 class="mb-2 font-semibold">When a limit is reached</h2><div class="-mx-3" role="radiogroup" aria-label="When a limit is reached">
    ${option('leave', 'Leave it to Claude Code', 'It can go on by itself after the reset, as long as the computer stays awake', () => choose('leave'))}
    ${option('continue', 'Go on after the reset', 'sherd makes sure of it, also after sleep or a restart of the session', () => choose('continue'))}
    ${option('switch', 'Go on with another account', able.length < 2 ? 'For this, sign in to a second account below' : 'If none has anything left, it goes on after the first reset', start, able.length < 2 && now.do !== 'switch')}</div>
    ${now.do === 'switch' && html`<div class="mt-2 flex flex-wrap items-center gap-x-4 gap-y-1 border-t border-line pt-3 text-sm"><span class="text-dim">These stand in for each other</span>${[...new Set([...able, ...now.accounts])].map(a => html`<label class="flex items-center gap-2"><input type="checkbox" class="size-4 accent-ink" checked=${now.accounts.includes(a)} onChange=${e => { e.target.checked = now.accounts.includes(a); flip(a); }} />${a}</label>`)}</div>`}</section>`;
}

function History() {
  const [data, again] = useData('history');
  const keep = async o => {
    const go = async () => { const ok = await run({ do: 'keep', days: o.days }); if (ok) again(); return ok; };
    if (o.deletes) sure(`Delete ${many(o.deletes, 'conversation')}?`, 'Claude Code would delete them the next time it starts.', 'Delete them', go);
    else go();
  };
  return html`<${Page} title="History" about="Claude Code deletes old conversations. Choose how long to keep them.">
    ${!data ? html`<${Reading} />` : html`<div class="flex flex-wrap gap-2">${data.options.map(o => { const on = data.accounts.every(a => a.kept.days === o.days); return html`<button type="button" aria-pressed=${String(on)} class=${cx('btn', on && 'btn-main')} onClick=${() => keep(o)}>${o.name}</button>`; })}</div>
      ${data.accounts.map(({ name, kept }) => html`<section class="card mt-5 p-5">${data.accounts.length > 1 && html`<h2 class="mb-1 font-semibold">${kept.account}</h2>`}<p>Kept for <strong>${name}</strong> after you last used them${kept.undecided ? ', the default of Claude Code' : ''}. All of them take ${size(kept.bytes)}.</p>
        ${kept.soon.length > 0 && html`<p class="mt-4 text-sm font-medium text-need">${many(kept.soon.length, 'conversation')} will be deleted within a week</p><ul class="mt-1 space-y-0.5 text-sm text-dim">${kept.soon.slice(0, 12).map(t => html`<li class="truncate">${t}</li>`)}${kept.soon.length > 12 && html`<li>and ${kept.soon.length - 12} more</li>`}</ul>`}</section>`)}`}<${Version} c="mt-8 md:hidden" /><//>`;
}

// ---- The frame ----

function Limits() {
  const l = state.limits.find(l => limitsOf(l).length);
  return l && html`<button type="button" class="w-full space-y-2.5 rounded-xl px-3 py-2 text-left hover:bg-soft" onClick=${() => set({ page: 'usage' })}>${limitsOf(l).slice(0, 2).map(([id, v]) => html`<div class="space-y-1"><div class="flex justify-between text-xs text-dim"><span>${LIMITS[id] || id}</span><span>${Math.round(100 - v.used_percentage)}% left</span></div><${Bar} value=${v.used_percentage} c=${hot(v.used_percentage)} /></div>`)}</button>`;
}

const Logo = () => html`<svg viewBox="0 0 32 32" class="size-6" aria-hidden="true"><path class="fill-ink" d="M3 7 17 3l-3 11 4 14L6 25z" /><path class="fill-need" d="m20 4 9 5-3 17-6 2-3-14z" /></svg>`;

function App() {
  const [, again] = useState(0);
  draw = () => again(n => n + 1);
  useEffect(() => {
    const keys = e => {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'k' && state && !ui.dialog) { e.preventDefault(); set({ palette: !ui.palette }); }
      if (e.altKey && (e.key === 'ArrowDown' || e.key === 'ArrowUp') && ui.page === 'chats' && state) {
        e.preventDefault();
        const all = ordered();
        const n = all.findIndex(s => keyOf(s) === ui.session) + (e.key === 'ArrowDown' ? 1 : -1);
        if (all[n]) openChat(all[n]);
      }
    };
    document.addEventListener('keydown', keys);
    const clock = setInterval(draw, 30000);
    return () => { document.removeEventListener('keydown', keys); clearInterval(clock); };
  }, []);
  useEffect(() => { if (token) history.replaceState(null, '', '#' + ui.page); }, [ui.page]);
  if (over) return html`<div class="flex h-dvh flex-col items-center justify-center gap-3 p-6 text-center"><${Logo} /><h1 class="text-xl font-semibold">${over[0]}</h1><p class="text-dim">${over[1]}</p><code class="rounded-xl bg-soft px-4 py-2 font-mono">sherd ui</code></div>`;
  if (!state) return html`<div class="flex h-dvh items-center justify-center text-dim">Reading...</div>`;
  const needs = state.sessions.filter(s => s.group === 'needs').length;
  const link = ([id, name, icon], small) => html`<button type="button" aria-current=${ui.page === id ? 'page' : null} class=${cx(small ? 'relative flex flex-1 flex-col items-center gap-0.5 py-2 text-[.68rem]' : 'flex h-9 w-full items-center gap-2.5 rounded-xl px-3 text-sm hover:bg-soft', ui.page === id ? cx('font-medium text-ink', !small && 'bg-soft') : 'text-dim')} onClick=${() => set({ page: id })}>
    <${Icon} name=${icon} c=${small ? 'size-5' : 'size-4'} /><span class=${small ? '' : 'flex-1 text-left'}>${name}</span>${id === 'chats' && needs > 0 && html`<span class=${cx('rounded-full bg-need px-1.5 text-xs font-medium text-page', small && 'absolute top-1 left-1/2 ml-1.5')}>${needs}</span>`}</button>`;
  const View = { overview: Overview, chats: Chats, notes: Notes, usage: Usage, accounts: Accounts, keys: Keys, history: History, search: Search }[ui.page];
  return html`<div class="flex h-dvh">
    <aside class="hidden w-56 shrink-0 flex-col gap-1 border-r border-line bg-side p-3 md:flex">
      <div class="flex items-center gap-2 px-2 py-2 text-lg font-semibold tracking-tight"><${Logo} />sherd</div>
      <button type="button" class="mb-2 flex h-9 items-center gap-2.5 rounded-xl border border-line bg-page px-3 text-sm text-dim hover:text-ink" onClick=${() => set({ palette: true })}><${Icon} name="search" /><span class="flex-1 text-left">Search</span><kbd class="font-sans text-xs">${navigator.platform.startsWith('Mac') ? '⌘K' : 'Ctrl K'}</kbd></button>
      <nav aria-label="Pages" class="space-y-0.5">${PAGES.map(p => link(p))}</nav><span class="flex-1" />
      <${Limits} />
      <button type="button" class=${cx('flex h-9 items-center gap-2.5 rounded-xl px-3 text-sm hover:bg-soft', state.away ? 'bg-busy/10 font-medium text-busy' : 'text-dim')} onClick=${away}><${Icon} name="moon" />${state.away ? "I'm back" : 'Away mode'}</button><${Version} c="mt-1" /></aside>
    <main class="flex min-w-0 flex-1 flex-col overflow-y-auto pb-14 md:pb-0" key=${ui.page === 'search' ? 'search ' + ui.query : ui.page}><${View} /></main>
    <nav aria-label="Pages" class=${cx('fixed inset-x-0 bottom-0 z-10 border-t border-line bg-page md:hidden', ui.page === 'chats' && ui.session ? 'flex' : 'flex')}>${PAGES.map(p => link(p, true))}</nav>
    <${Dialog} key=${ui.dialog?.title || 'body'} /><${Dialog} key=${ui.over ? 'over' : 'none'} at="over" />${ui.palette && html`<${Palette} />`}
    <${Toasts} />
  </div>`;
}

/** In a popover, because a dialog covers everything else. */
function Toasts() {
  const el = useRef();
  useLayoutEffect(() => {
    if (el.current.matches(':popover-open')) el.current.hidePopover();
    if (ui.notes.length) el.current.showPopover();
  }, [ui.notes]);
  return html`<div ref=${el} popover="manual" role="status" class="inset-auto top-3 left-1/2 m-0 -translate-x-1/2 w-[min(24rem,calc(100vw-2rem))] space-y-2 bg-transparent p-0">${ui.notes.map(n => html`<div key=${n.id} class=${cx('flex items-start gap-3 rounded-2xl border bg-page px-4 py-3 text-sm text-ink shadow-xl', n.bad ? 'border-bad/50' : 'border-line')}><span class="flex-1 [overflow-wrap:anywhere]">${n.text}</span><button type="button" class="icon -my-1.5 -mr-2" aria-label="Close" onClick=${() => set({ notes: ui.notes.filter(x => x !== n) })}><${Icon} name="x" c="size-3.5" /></button></div>`)}</div>`;
}

async function start() {
  const code = location.hash.slice(1);
  if (PAGES.some(p => p[0] === code)) ui.page = code;
  const show = () => render(html`<${App} />`, document.getElementById('app'));
  if (/^[0-9a-f]{64}$/.test(code)) {
    history.replaceState(null, '', '/');
    const answer = await fetch('/enter', { method: 'POST', body: code });
    if (answer.ok) sessionStorage.setItem('sherd', (await answer.json()).token);
    else over = ['This address was used already', 'It works once. To open the page again, type this in a terminal:'];
  }
  if (!over) {
    token = sessionStorage.getItem('sherd') || '';
    if (!token) over = ['Open this page with sherd', 'It has to be started from a terminal:'];
  }
  show();
  if (!over) listen();
}
start();
