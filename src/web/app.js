// Everything that comes from sessions is put in as text, never as HTML.

const $ = id => document.getElementById(id);
const PAGES = { sessions: 'Sessions', usage: 'Usage', accounts: 'Accounts', keys: 'Keys', history: 'History' };
let token = '';
let state = null;
let page = 'sessions';
let picked = new Set();
let pickedOnce = false;
let sheet = false;
let week = false;
const drafts = new Map();
const cache = {};

/** h('p.quiet', {onclick}, 'text', child) */
function h(what, props, ...children) {
  const [tag, ...classes] = what.split('.');
  const el = document.createElement(tag || 'div');
  if (classes.length) el.className = classes.join(' ');
  if (props instanceof Node || typeof props !== 'object' || props === null || Array.isArray(props)) children.unshift(props);
  else for (const [name, value] of Object.entries(props)) {
    if (value === undefined || value === null || value === false) continue;
    if (name.startsWith('on')) el.addEventListener(name.slice(2), value);
    else if (name in el && !name.includes('-')) el[name] = value;
    else el.setAttribute(name, value === true ? 'true' : value);
  }
  el.append(...children.flat(3).filter(c => c !== undefined && c !== null && c !== false && c !== ''));
  return el;
}

const many = (n, what) => `${n} ${what}${n === 1 ? '' : 's'}`;

const size = bytes => bytes < 1e9 ? `${Math.ceil(bytes / 1e6)} MB` : `${(bytes / 1e9).toFixed(1)} GB`;

function ago(at) {
  const s = Math.max(0, (Date.now() - at) / 1000);
  if (!at || s < 60) return at ? 'now' : '';
  if (s < 3600) return `${Math.floor(s / 60)} min`;
  if (s < 86400) return `${Math.floor(s / 3600)} h`;
  return many(Math.floor(s / 86400), 'day');
}

let noteTimer;
function note(text, bad) {
  const el = $('note');
  el.textContent = text;
  el.className = bad ? 'bad' : '';
  el.hidden = false;
  clearTimeout(noteTimer);
  noteTimer = setTimeout(() => { el.hidden = true; }, bad ? 12000 : 7000);
  // A dialog covers everything outside of it.
  (($('dialog').open && $('dialog')) || document.body).append(el);
}

// ---- Talking to sherd ----

const ask = (path, options = {}) => fetch(path, { ...options, headers: { 'X-Sherd': token } });

async function read(what) {
  const answer = await ask('/data?' + what);
  if (!answer.ok) throw new Error('sherd did not answer');
  return answer.json();
}

/** Does something and says what happened. True if it worked. */
async function run(job) {
  let result;
  try {
    result = await (await ask('/do', { method: 'POST', body: JSON.stringify(job) })).json();
  } catch {
    result = { error: 'sherd does not answer. It may have been closed in its terminal.' };
  }
  note(result.error || result.note, !!result.error);
  if (page !== 'sessions') load(page);
  return !result.error;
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
        if (last) { state = JSON.parse(last); arrived(); }
      }
    } catch { /* tried again below */ }
    failed++;
    await new Promise(done => setTimeout(done, 700));
  }
  ended('sherd has ended', 'Your sessions keep running. To open this page again, type this in a terminal:');
}

function ended(title, text) {
  $('nav').hidden = true;
  if ($('dialog').open) $('dialog').close();
  $('main').replaceChildren(h('h2', title), h('p.text', text), h('p', h('code', 'sherd ui')));
}

// ---- Sessions ----

const sessions = group => state.sessions.filter(s => s.group === group);
const kind = s => s.group === 'needs' ? 'needs' : s.group === 'cut' ? 'cut' : ['working', 'background'].includes(s.status) ? 'working' : '';

function arrived() {
  const known = new Set(state.sessions.map(s => s.tab));
  for (const tab of picked) if (!known.has(tab)) picked.delete(tab);
  if (!pickedOnce && state.sessions.length) {
    // Begin with what needs the person.
    pickedOnce = true;
    const first = sessions('needs')[0] || sessions('cut')[0] || sessions('open')[0];
    if (first) picked.add(first.tab);
  }
  const needs = sessions('needs').length;
  document.title = needs ? `(${needs}) sherd` : 'sherd';
  if (page === 'sessions') showSessions();
}

function pick(tab, more) {
  if (more) picked.has(tab) ? picked.delete(tab) : picked.add(tab);
  else { picked = new Set([tab]); sheet = true; }
  showSessions();
}

/** The same number between 0 and 1 for the same text. */
function chance(text) {
  let n = 2166136261;
  for (const c of text) n = Math.imul(n ^ c.charCodeAt(0), 16777619);
  n = Math.imul(n ^ (n >>> 15), 2246822507);
  return ((n ^ (n >>> 13)) >>> 0) / 4294967296;
}

/** The sessions as pieces of a tile. Neighbours share the line they broke along. */
function tile() {
  const all = [...sessions('needs'), ...sessions('open'), ...sessions('cut')];
  if (!all.length) return null;
  const edge = i => i === 0 || i === all.length ? [0, 0, 0, 50]
    : ['a', 'b', 'c'].map(x => Math.round(chance(all[i].tab + x) * 24)).concat(30 + Math.round(chance(all[i].tab) * 40));
  const pieces = all.map((s, i) => {
    const [a, b, c, y] = edge(i);
    const [d, e, f, z] = edge(i + 1);
    const right = i === all.length - 1 ? () => '100%' : x => `calc(100% - 24px + ${x}px)`;
    const el = h('button.piece', {
      type: 'button', title: `${s.folder}: ${s.title}`, 'data-id': 'piece ' + s.tab,
      'aria-pressed': String(picked.has(s.tab)), onclick: () => pick(s.tab),
      'aria-label': `${s.folder}, ${s.text}`,
    }, h('span.cut-text', all.length > 16 ? '' : s.folder));
    if (kind(s)) el.classList.add(kind(s));
    el.style.clipPath = `polygon(${a}px 0, ${right(d)} 0, ${right(e)} ${z}%, ${right(f)} 100%, ${c}px 100%, ${b}px ${y}%)`;
    return el;
  });
  return h('.tile', { role: 'group', 'aria-label': 'Open and interrupted sessions' }, pieces);
}

function headline() {
  const [needs, cut, open] = ['needs', 'cut', 'open'].map(g => sessions(g).length);
  const working = sessions('open').filter(s => kind(s) === 'working').length;
  const unfinished = sessions('cut').filter(s => s.unfinished).length;
  if (needs) return `${many(needs, 'session')} ${needs === 1 ? 'is' : 'are'} waiting for you`;
  if (unfinished) return `${many(unfinished, 'session')} ${unfinished === 1 ? 'was' : 'were'} interrupted before finishing`;
  if (working) return `Nothing needs you, ${working} working`;
  if (open) return 'All sessions have finished';
  return cut ? 'Your sessions can be reopened' : 'No session is open';
}

function row(s) {
  const title = s.account ? `${s.account}: ${s.title}` : s.title;
  return h('li.row' + (picked.has(s.tab) ? '.on' : ''), { onclick: e => { if (e.target.type !== 'checkbox') pick(s.tab); } },
    s.group === 'outside' ? h('span') : h('input', {
      type: 'checkbox', checked: picked.has(s.tab), 'aria-label': `Select ${s.folder}`, 'data-id': 'box ' + s.tab,
      onchange: () => pick(s.tab, true),
    }),
    h('button.open.cut-text', { type: 'button', 'data-id': 'row ' + s.tab }, s.folder),
    h('span.title.cut-text', title || ''),
    h('span.quiet', ago(s.at)),
    s.text ? h(`span.state.cut-text${kind(s) === 'cut' ? '' : '.' + (kind(s) || 'quiet')}`, s.text) : null);
}

function group(name, list, title, about, more) {
  if (!list.length) return null;
  return h('section.group', h('.name', h('h3', title), about && h('span.quiet', about), more), h('ul', list.map(row)));
}

function showSessions() {
  if (!state) return;
  const active = document.activeElement;
  const focus = active?.dataset?.id;
  const caret = active?.id === 'message' && [active.selectionStart, active.selectionEnd];
  const cut = sessions('cut');
  const reopen = cut.length > 1 && h('button.link', {
    type: 'button', 'data-id': 'reopen all',
    onclick: () => run({ do: 'open', tabs: cut.map(s => s.tab), carryOn: false }),
  }, `Reopen all ${cut.length}`);
  const main = $('main');
  if (!$('list')) main.replaceChildren(h('div', { id: 'above' }), h('.split', h('div', { id: 'list' }), h('div', { id: 'side' })));
  $('list').replaceChildren(...[
    group('needs', sessions('needs'), 'Needs you'),
    group('open', sessions('open'), 'Open now'),
    group('cut', cut, 'Interrupted', 'the computer or the tab was closed', reopen),
    group('outside', sessions('outside'), 'Open, but started without sherd'),
    group('closed', sessions('closed'), 'Recently closed'),
    !state.sessions.length && h('p.text', 'Start a session here, or type claude in any new terminal. It will show up on this page.'),
  ].filter(Boolean));
  $('above').replaceChildren(...[
    h('.top', h('h2', headline()), h('button.act', { type: 'button', 'data-id': 'new', onclick: newSession }, 'New session')),
    tile(),
    !state.setUp && h('p.notice', 'sherd is not connected to Claude Code yet. Type sherd install in a terminal, then open new terminals.'),
    state.away && h('p.notice', 'Away mode is on: the deputy answers for you. Type sherd back in a terminal to end it.'),
    state.expiring > 0 && h('p.notice', `Claude Code deletes ${many(state.expiring, 'old conversation')} within 3 days. `,
      h('button.link', { type: 'button', onclick: () => go('history') }, 'Keep them longer')),
  ].filter(Boolean));
  // The panel stays where it is, or whoever types there would lose the text box.
  const old = $('side').firstChild;
  const now = panel(old);
  if (now !== old) $('side').replaceChildren(now);
  const again = focus && main.querySelector(`[data-id="${CSS.escape(focus)}"]`);
  if (again && again !== document.activeElement) {
    again.focus({ preventScroll: true });
    if (caret && again.id === 'message') again.setSelectionRange(...caret);
  }
}

/** What can be done with the picked sessions. Stays as it is while nothing about them changes: someone may be typing. */
function panel(old) {
  const all = state.sessions.filter(s => picked.has(s.tab));
  const id = JSON.stringify([all, state.models]);
  if (old && old.dataset.about === id) {
    old.classList.toggle('shown', sheet && all.length > 0);
    return old;
  }
  const el = h('aside.panel' + (sheet && all.length ? '.shown' : ''), { 'aria-label': 'Selected sessions' });
  el.dataset.about = id;
  const close = h('button.link.close', { type: 'button', onclick: () => { sheet = false; showSessions(); } }, 'Close');
  if (!all.length) {
    el.append(h('p.quiet', 'Select a session to answer it, change its model or reopen it. Tick several to change them together.'));
    return el;
  }
  const tabs = all.map(s => s.tab);
  const one = all.length === 1 ? all[0] : null;
  el.append(close, one
    ? h('div', h('h3', one.folder), h('p', one.title || ''), h('p.quiet', one.place + (one.account ? `, account ${one.account}` : '')))
    : h('div', h('h3', many(all.length, 'session')), h('p.quiet', [...new Set(all.map(s => s.folder))].join(', '))));
  const live = all.filter(s => ['needs', 'open'].includes(s.group));
  const shut = all.filter(s => ['cut', 'closed'].includes(s.group));
  if (one?.group === 'outside') {
    el.append(h('p', 'This session was started without sherd, so sherd can see it but not change it.'),
      h('p', 'To add it, type /exit in its terminal once it is done. Then reopen it here, under Recently closed.'));
    return el;
  }
  if (one && one.message && (one.group === 'needs' || one.group === 'open')) el.append(h('.said' + (one.group === 'needs' ? '.needs' : ''), one.message.trim()));
  if (live.length) el.append(...live.every(s => s.locked)
    ? [h('p', 'Answer it in its own terminal tab. Until then sherd leaves the session alone, so the question is not lost.')]
    : change(live, one));
  if (shut.length) {
    const open = carryOn => () => run({ do: 'open', tabs: shut.map(s => s.tab), carryOn });
    const busy = shut.some(s => s.unfinished);
    el.append(h('.buttons',
      h('button.act', { type: 'button', onclick: open(false) }, shut.length > 1 ? `Reopen ${shut.length}` : 'Reopen'),
      busy && h('button.plain', { type: 'button', onclick: open(true) }, 'Reopen and continue'),
      one?.group === 'cut' && h('button.plain', { type: 'button', onclick: () => run({ do: 'forget', tab: one.tab }) }, 'Remove from list')),
    h('p.quiet', 'Opens in a new terminal tab with the same conversation.'));
  }
  return el;

  function change(live, one) {
    const to = live.map(s => s.tab);
    const key = tabs.join(' ');
    const box = h('textarea', {
      id: 'message', 'data-id': 'message ' + key, value: drafts.get(key) || '', oninput: () => drafts.set(key, box.value),
      onkeydown: e => { if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) send(); },
    });
    async function send() {
      if (!box.value.trim()) return box.focus();
      const text = box.value;
      if (await run({ do: 'send', tabs: to, message: text })) { drafts.delete(key); box.value = ''; }
    }
    const options = (name, field, list) => h('div', { role: 'group', 'aria-label': name }, h('span.label', name),
      h('.options', list.map(o => h('button', {
        type: 'button', 'aria-pressed': String(!!one?.[field] && (field === 'effort' ? one[field] === o : one[field].includes(o))),
        onclick: () => o === 'other...' ? otherModel(to) : run({ do: 'send', tabs: to, [field]: o }),
      }, o === 'other...' ? 'Other' : o))));
    return [
      one?.queued && h('p.quiet', 'A change is queued and follows once the session is idle.'),
      h('div', h('label', { htmlFor: 'message' }, one?.asking ? 'Your answer' : 'Message'), box),
      h('.buttons', h('button.act', { type: 'button', onclick: send }, 'Send'),
        h('button.plain', { type: 'button', onclick: () => run({ do: 'send', tabs: to }) }, 'Restart')),
      options('Model', 'model', state.models), options('Effort', 'effort', state.efforts),
      h('p.quiet', 'The session restarts in its own tab for this and keeps its conversation. Text you typed there but did not send is lost.'),
    ].filter(Boolean);
  }
}

// ---- Dialogs ----

/** `work` gets the form and returns false to keep the dialog open. */
function dialog(title, content, button, work, danger) {
  const el = $('dialog');
  const submit = button && h('button.act' + (danger ? '.delete' : ''), { type: 'submit' }, button);
  const form = h('form', {
    onsubmit: async e => {
      e.preventDefault();
      if (!work) return;
      submit.disabled = true;
      const done = await work(form);
      submit.disabled = false;
      if (done !== false) el.close();
    },
  }, h('h3', title), content, h('.buttons', submit, h('button.plain', { type: 'button', onclick: () => el.close() }, danger ? 'No, go back' : 'Cancel')));
  document.body.append($('note'));
  el.replaceChildren(form);
  if (!el.open) el.showModal();
  if (danger) form.querySelector('.plain').focus();
}

const field = (id, label, props) => h('div', h('label', { htmlFor: id }, label),
  h('input' + (props?.secret ? '.secret' : ''), { id, type: 'text', autocomplete: 'off', spellcheck: false, ...props, secret: undefined }));

const sure = (question, button, job) => dialog(question, null, button, () => run(job), true);

const otherModel = tabs => dialog('Change to which model?', field('model', 'Name of the model'), 'Change model',
  form => form.model.value.trim() ? run({ do: 'send', tabs, model: form.model.value }) : false);

/** Finds a folder by typing. `use` gets its path. */
async function folders(title, use, second) {
  const box = h('ul.found', h('li.quiet', 'Reading...'));
  let all = [];
  const show = () => {
    const text = $('search').value.trim();
    const words = text.toLowerCase().split(/\s+/);
    const name = r => r.name.toLowerCase().startsWith(words[0]) ? 0 : r.name.toLowerCase().includes(words[0]) ? 1 : 2;
    const fits = all.filter(r => words.every(w => r.path.toLowerCase().includes(w))).sort((a, b) => text ? name(a) - name(b) : 0);
    const found = fits.slice(0, 60).map(r => ({ path: r.path, name: r.name, about: r.place }));
    if (/[\\/]/.test(text)) found.push({ path: text, name: 'This folder', about: text });
    const choose = path => async () => { if (await use(path) !== false) $('dialog').close(); };
    box.replaceChildren(...found.map(f => h('li',
      h('button', { type: 'button', onclick: choose(f.path) },
        h('strong.cut-text', f.name), h('span.quiet.cut-text', f.about)))));
    if (!found.length) box.append(h('li.quiet', all.length ? 'No folder has that in its name. You can also type a whole path.' : 'No folders found yet. Type a whole path.'));
  };
  const last = second && h('label', h('input', { type: 'checkbox', id: 'last' }), ' ' + second);
  dialog(title, [field('search', 'Search, or type a whole path', { oninput: show }), last, box], null, null);
  $('search').onkeydown = e => { if (e.key === 'Enter') { e.preventDefault(); box.querySelector('button')?.click(); } };
  $('search').focus();
  try { all = await read('repos'); } catch { /* a path still works */ }
  if ($('search')) show();
}

const newSession = () => folders('Start a session in which folder?',
  folder => run({ do: 'new', folder, last: $('last').checked }), 'Go on with the last conversation there');

// ---- The other pages ----

const top = (title, button) => h('.top', h('h2', title), button);

const VIEWS = {
  usage(all) {
    const span = (text, on) => h('button', { type: 'button', 'aria-pressed': String(week === on), onclick: () => { week = on; go('usage'); } }, text);
    const share = (n, name, about) => {
      const fill = h('i');
      fill.style.width = `${n}%`;
      return h('li.used', h('span.much', n < 1 ? '<1%' : `${Math.round(n)}%`),
        h('div', h('.cut-text', name), h('.bar', fill), about && h('p.quiet', about)));
    };
    return [
      top('What used your limit', h('.options', span('Last 5 hours', false), span('Last 7 days', true))),
      !all.length && h('p.text', 'No session used anything in this time.'),
      all.map(a => {
        const rest = a.sessions.slice(12);
        return h('section.part', all.length > 1 && h('h3', a.account), h('ul',
          a.sessions.slice(0, 12).map(s => share(s.share, [h('strong', s.folder), ' ', s.title], `${s.open ? 'Open now, ' : ''}${s.model}, ${s.why}`)),
          rest.length > 0 && share(rest.reduce((n, s) => n + s.share, 0), many(rest.length, 'other session')),
          a.scripts > 0 && share(a.scripts_share, `${a.scripts} without a name, such as claude -p in scripts`)));
      }),
      all.some(a => a.long) && h('p.text', 'To use less, type /compact in a long conversation before you take a break, and /clear when you begin something else.'),
      h('p.text.quiet', 'Estimated from the conversations on this computer and list prices. Other devices and claude.ai count towards the same limit but are not in here. /usage in Claude Code shows the limit itself.'),
    ];
  },

  accounts({ accounts, overriding, keys }) {
    const newKey = account => dialog(`An API key for the account ${account}`,
      [field('name', 'Name, for example CLIENT_KEY'), field('value', 'The key', { secret: true })], 'Save and pay with it',
      form => run({ do: 'save-key', name: form.name.value.trim(), value: form.value.value, account }));
    const pays = a => {
      const now = a.pays === 'subscription' ? 'subscription' : a.key ? 'key ' + a.key : a.pays || '';
      const option = (value, text) => h('option', { value, selected: value === now }, text);
      return h('select', {
        'aria-label': `What pays for ${a.name}`,
        onchange: e => {
          const v = e.target.value;
          if (v === 'new') { e.target.value = now; return newKey(a.name); }
          run({ do: 'pays', account: a.name, how: v === 'subscription' ? v : 'api-key', key: v.startsWith('key ') ? v.slice(4) : null });
        },
      }, !now && option('', 'Choose what pays'), option('subscription', 'Pays with its subscription'), option('api-key', 'Pays with ANTHROPIC_API_KEY'),
      keys.map(k => option('key ' + k, `Pays with the key ${k}`)), option('new', 'Another API key...'));
    };
    const add = () => dialog('Add an account', [
      field('name', 'Name, for example work'),
      h('div', h('label', { htmlFor: 'how' }, 'What pays'), h('select', { id: 'how' },
        h('option', { value: '' }, 'A subscription'), h('option', { value: 'key' }, 'An API key'))),
    ], 'Add account', form => run({ do: 'add-account', name: form.name.value.trim(), apiKey: form.how.value === 'key' }));
    return [
      top('Accounts', h('button.act', { type: 'button', onclick: add }, 'Add an account')),
      overriding && accounts.some(a => !a.pays) && h('p.notice', `${overriding} is set on this computer. Claude Code may use it instead of a subscription, and claude -p always does. Choose what pays for each account.`),
      h('section.part', accounts.map(a => h('.entry',
        h('.head', h('h3', a.name), a.login && h('span.quiet', a.login), h('.end', pays(a),
          a.name !== 'default' && h('button.plain', { type: 'button', onclick: () => run({ do: 'sign-in', name: a.name }) }, 'Sign in'),
          a.name !== 'default' && h('button.plain.danger', { type: 'button', onclick: () => sure(`Remove the account ${a.name} from sherd? Its login and conversations stay in ${a.dir}.`, 'Remove it', { do: 'remove-account', name: a.name }) }, 'Remove'))),
        a.name === 'default' ? h('p.quiet', 'Every folder that no other account has') : h('ul',
          a.folders.map(f => h('li', f, h('button.link', { type: 'button', 'aria-label': `Take ${f} away from ${a.name}`, onclick: () => run({ do: 'use', account: 'default', folder: f }) }, 'Take away'))),
          h('li', h('button.link', { type: 'button', onclick: () => folders(`Which folder uses ${a.name}?`, folder => run({ do: 'use', account: a.name, folder })) }, 'Add a folder')))))),
      h('p.text.quiet', 'An account is used in its folders and everything below them. Conversations that exist already stay with the account they were made with.'),
      h('p.text.quiet', 'With a subscription, Claude Code does not get ANTHROPIC_API_KEY, but Bash commands still do. A saved key is only for Claude Code: Bash commands do not get it, PowerShell commands can see it.'),
    ];
  },

  keys({ keys }) {
    const save = name => dialog(name ? `A new value for ${name}` : 'Save a key', [
      !name && field('name', 'Name, for example STRIPE_KEY'), field('value', 'The key, password or passphrase', { secret: true }),
      h('p.quiet', 'It is encrypted on this computer and never shown again.'),
    ], 'Save', form => {
      const wanted = name || form.name.value.trim();
      if (!name && keys.some(k => k.name === wanted)) { note(`There is a key ${wanted} already. Use Replace instead.`, true); return false; }
      return run({ do: 'save-key', name: wanted, value: form.value.value });
    });
    return [
      top('Keys', h('button.act', { type: 'button', onclick: () => save() }, 'Save a key')),
      !keys.length && h('p.text', 'No keys saved yet. You can save one here, or tell Claude what you want done: it asks for the key in a window of its own.'),
      h('section.part', keys.map(k => h('.entry',
        h('.head', h('h3', k.name), k.error && h('span.warn', k.error), !k.hidden && !k.error && h('span.quiet', 'a setting, shown in output'), h('.end',
          h('button.plain', { type: 'button', onclick: () => save(k.name) }, 'Replace'),
          h('button.plain.danger', { type: 'button', onclick: () => sure(`Delete ${k.name}? It cannot be brought back.`, 'Delete it', { do: 'remove-key', name: k.name }) }, 'Delete'))),
        k.places.length ? h('ul', k.places.map(p => h('li', p.name, h('button.link', { type: 'button', 'aria-label': `Do not allow ${k.name} in ${p.name}`, onclick: () => run({ do: 'disallow', name: k.name, project: p.id }) }, 'Take away')))) : h('p.quiet', 'Not used by any project yet')))),
      h('p.text.quiet', 'Claude uses these by name and does not see them. Each project has to ask you once before it can use one. This protects from accidents, not from a session that sets out to steal a key.'),
    ];
  },

  history({ accounts, options }) {
    const keep = o => o.deletes
      ? sure(`Claude Code would delete ${many(o.deletes, 'conversation')} the next time it starts. Go on?`, 'Delete them', { do: 'keep', days: o.days })
      : run({ do: 'keep', days: o.days });
    return [
      top('How long conversations are kept'),
      accounts.map(({ name, kept }) => h('section.part', accounts.length > 1 && h('h3', kept.account),
        h('p.text', 'Claude Code deletes a conversation ', h('strong', name), ` after it was last used${kept.undecided ? ', its default' : ''}. All of them take ${size(kept.bytes)} now.`),
        kept.soon.length > 0 && h('.entry', h('h3.warn', `${many(kept.soon.length, 'conversation')} will be deleted within a week`),
          h('ul', kept.soon.slice(0, 12).map(t => h('li', t)), kept.soon.length > 12 && h('li.quiet', `and ${kept.soon.length - 12} more`))))),
      h('div', h('span.label', 'Keep them for'), h('.options', options.map(o => h('button', {
        type: 'button', 'aria-pressed': String(accounts.every(a => a.kept.days === o.days)), onclick: () => keep(o),
      }, o.name)))),
    ];
  },
};

async function load(name) {
  const what = name === 'usage' && week ? 'week' : name;
  try {
    cache[what] = await read(what);
  } catch (e) {
    return note(e.message, true);
  }
  if (page === name && (name !== 'usage' || what === (week ? 'week' : 'usage'))) show(name, cache[what]);
}

const show = (name, content) => $('main').replaceChildren(...VIEWS[name](content).flat(3).filter(Boolean));

function go(name) {
  page = name;
  $('note').hidden = true;
  history.replaceState(null, '', '#' + name);
  $('nav').replaceChildren(...Object.entries(PAGES).map(([id, text]) =>
    h('button', { type: 'button', 'aria-current': id === name ? 'page' : null, onclick: () => go(id) }, text)));
  if (name === 'sessions') return showSessions();
  const known = cache[name === 'usage' && week ? 'week' : name];
  if (known) show(name, known);
  else $('main').replaceChildren(h('h2', PAGES[name]), h('p.quiet', 'Reading...'));
  load(name);
}

async function start() {
  const code = location.hash.slice(1);
  if (/^[0-9a-f]{64}$/.test(code)) {
    history.replaceState(null, '', '/');
    const answer = await fetch('/enter', { method: 'POST', body: code });
    if (answer.ok) sessionStorage.setItem('sherd', (await answer.json()).token);
    else return ended('This address was used already', 'It works once. To open the page again, type this in a terminal:');
  }
  token = sessionStorage.getItem('sherd') || '';
  if (!token) return ended('Open this page with sherd', 'It has to be started from a terminal:');
  $('dialog').addEventListener('close', () => { document.body.append($('note')); $('dialog').replaceChildren(); });
  $('dialog').addEventListener('click', e => { if (e.target === $('dialog')) $('dialog').close(); });
  document.addEventListener('keydown', e => { if (e.key === 'Escape' && sheet) { sheet = false; if (page === 'sessions') showSessions(); } });
  setInterval(() => { if (page === 'sessions' && state && !$('dialog').open) showSessions(); }, 30000);
  go(PAGES[code] ? code : 'sessions');
  if (!state && page === 'sessions') $('main').replaceChildren(h('p.quiet', 'Reading...'));
  listen();
}
start();
