/* mod-lab — the Image Lab page of one app (ADR 0066). Served inside /modules.js after app.js and views.js, so it
   uses their globals: h, api, toast, fail, ask, pushUndo, sysNotify, loader, waitBox, ui.*, qPay, pageTitle,
   pageHash, renderSide, hideDetail, openDetail, openIn, baseHash, S, M, $, t. No inline handlers (CSP).

   A singleton controller: the page is built ONCE and its root node is detached and re-attached on view switches,
   never torn down — the tray, the selection, the box and the form survive, and runs keep going at the machine-wide
   lab engine (tower-labd) while the user is elsewhere. Then the history is polled every 10 s only while a run of
   this app is pending or running; finished runs raise a count badge on the `lab` door and a system notification.
   The workspace (tray, current subject, tool, form, filters) lives in the kernel prefs key `lab_workspace` and comes
   back after a reload.

   Address: #lab[&s=<entity>:<row>][&img=<n>][&run=<id>]. A subject is any row of an entity with images (row
   actions `lab` / `lab-set` on every such entity, the lightbox, a pasted or dropped pipette token
   `@<app>/<entity>:<id>`, the picker) or an uploaded file. Every text is an i18n key `lab.*`; engine phases and
   errors arrive as {code, args} and render as `lab.phase.<code>` / `lab.err.<code>`. */
(function () {
  'use strict';

  // the page's keys (ADR 0068): registered at script load in scope `page:lab`, so the `?` sheet and the Keyboard tab
  // list them from anywhere; they fire only while the page shows (the functions are hoisted, defined further down)
  const KEYS = (window.ui || {}).keys;
  if (KEYS) {
    const on = () => L.visible && L.root && L.root.isConnected;
    KEYS.register({ id: 'lab.prev', combo: ['ArrowLeft', 'ArrowUp'], label: 'lab.key.prev', scope: 'page:lab', repeat: true, when: on, run: e => { e.preventDefault(); step(-1); } });
    KEYS.register({ id: 'lab.next', combo: ['ArrowRight', 'ArrowDown'], label: 'lab.key.next', scope: 'page:lab', repeat: true, when: on, run: e => { e.preventDefault(); step(1); } });
    KEYS.register({ id: 'lab.flip', combo: 'p', label: 'lab.key.flip', scope: 'page:lab', when: on, run: e => { e.preventDefault(); togglePeek(); } });
    KEYS.register({ id: 'lab.select_all', combo: 'mod+a', label: 'lab.key.select_all', scope: 'page:lab', typing: false, when: on, run: e => { e.preventDefault(); selectAll(); } });
  }
  const K = id => (KEYS && KEYS.display(id)) || id;
  const MOD = () => (KEYS ? KEYS.MOD : '⌘');
  const T = (k, v) => t('lab.' + k, v);
  const ACTIVE = new Set(['pending', 'running']);
  const STATUS_TONE = { pending: 'warn', running: 'warn', done: 'ok', error: 'bad', cancelled: 'quiet' };
  const MAX_UPLOAD = 512 * 1024 * 1024;   // mod-lab proxy MAX_UPLOAD
  const isModelName = n => /\.(glb|gltf|obj|fbx|stl)$/i.test(n || '');

  // ── coded messages ───────────────────────────────────────────────────────────────────────────
  const gib = mib => (Number(mib) / 1024).toFixed(1) + ' GiB';
  /** Args of a code as display strings: `*_mib` → GiB, `top` → "unit 12.1 GiB (+14.0 GiB swap), …". */
  function fmtArgs(a) {
    const o = {};
    Object.entries(a || {}).forEach(([k, v]) => {
      if (k === 'top' && Array.isArray(v)) o.top = v.map(c => c.unit + ' ' + gib(c.mib) + (c.swap_mib ? ' (+' + gib(c.swap_mib) + ' swap)' : '')).join(', ');
      else if (/_mib$/.test(k) && typeof v === 'number') o[k] = gib(v);
      else o[k] = v == null ? '' : String(v);
    });
    return o;
  }
  const coded = (kind, c) => c ? t('lab.' + kind + '.' + c.code, fmtArgs(c.args)) : '';
  const errText = c => coded('err', c);
  const phaseText = c => c && c.code === 'rendering' && c.args && c.args.step != null ? T('phase.rendering_step', fmtArgs(c.args)) : coded('phase', c);

  /** fetch under /api/m/lab, keeping the error's {code, args} (the kernel's api() keeps only the text). */
  async function lj(path, opt = {}) {
    const o = { method: opt.method || (opt.body !== undefined ? 'POST' : 'GET'), headers: {} };
    if (opt.body !== undefined) { o.body = JSON.stringify(opt.body); o.headers['content-type'] = 'application/json'; }
    if (o.method !== 'GET') o.headers['x-csrf'] = (M && M.csrf) || '';
    let r;
    try { r = await fetch('/api/m/lab' + path, o); } catch (e) { throw new Error(T('net_error')); }
    if (r.status === 401) { location.href = '/login'; throw new Error('login'); }
    const j = await r.json().catch(() => ({}));
    if (!r.ok) {
      const e = new Error(j.code ? errText(j) : (j.error || r.statusText || ('HTTP ' + r.status)));
      e.status = r.status; e.code = j.code;
      throw e;
    }
    return j;
  }

  // ── state (module level, never re-created) ───────────────────────────────────────────────────
  const L = {
    root: null, built: false, visible: false,
    meta: { app: '', actions: [], entities: [] },
    tools: [], engines: [],
    ws: { tray: [], cur: null, img: 0, multi: [], tool: null, engine: {}, form: {}, flags: {}, scope: 'subject', apps: 'own' },
    subj: {},            // tray key → resolved subject {entity, row, label, strip, images}
    runs: new Map(),     // run id → run (the history under the current filters)
    since: null,         // newest max(created_at, finished_at) seen
    active: new Set(),   // own run ids last seen pending/running
    unseen: 0, unseenBad: false,
    selected: null, peek: null, excluded: new Set(), box: null, boxKey: null,
    crop: null,          // square crop mode: {key, x, y, s} in natural pixels of the shown picture (s null until it loads)
    status: null, posting: false, busy: false, timer: 0, saveT: 0, saveFailed: false,
  };
  const keyOf = it => it ? (it.k === 'row' ? 'r:' + it.entity + ':' + it.row : 'u:' + it.sha) : null;
  const cur = () => L.ws.tray.find(it => keyOf(it) === L.ws.cur) || null;
  const curSubj = () => { const c = cur(); return c && c.k === 'row' ? L.subj[keyOf(c)] || null : null; };
  const toolInfo = id => L.tools.find(x => x.id === id) || null;
  const runsSorted = () => [...L.runs.values()].sort((a, b) => b.id - a.id);
  const own = r => !r.readonly;

  // ── workspace in the kernel prefs (no undo step) ─────────────────────────────────────────────
  /** Debounced pref write. A failure (e.g. the pref size cap) shows once until a write succeeds again;
   *  offline needs no toast — the kernel shows that state itself. */
  function saveWs() {
    clearTimeout(L.saveT);
    L.saveT = setTimeout(() => {
      api('/api/prefs/lab_workspace?quiet=true', { method: 'PUT', body: L.ws })
        .then(() => { L.saveFailed = false; })
        .catch(e => { if (e.offline || L.saveFailed) return; L.saveFailed = true; toast(T('ws_save_failed', { why: e.message }), 'err'); });
    }, 800);
  }
  /** The stored workspace. Read from a fresh /api/meta, not from M: the kernel boots M stale-first from the
   *  offline cache and swaps the fresh copy in later, so M can predate the last workspace write. */
  async function restoreWs() {
    const m = await api('/api/meta').catch(() => M);
    const p = m && m.me && m.me.prefs && m.me.prefs.lab_workspace;
    if (!p || typeof p !== 'object') return;
    const pre = L.ws.tray;   // rows a selection action added before the page first opened
    Object.assign(L.ws, p);
    L.ws.tray = Array.isArray(p.tray) ? p.tray.filter(it => it && (it.k === 'row' ? it.entity && it.row : it.sha)) : [];
    pre.forEach(it => { if (!L.ws.tray.some(x => keyOf(x) === keyOf(it))) L.ws.tray.push(it); });
    L.ws.multi = Array.isArray(p.multi) ? p.multi : [];
    ['engine', 'form', 'flags'].forEach(k => { if (!L.ws[k] || typeof L.ws[k] !== 'object') L.ws[k] = {}; });
  }

  // ── address ──────────────────────────────────────────────────────────────────────────────────
  function labAddr() {
    const c = cur(), q = new URLSearchParams();
    if (c && c.k === 'row') q.set('s', c.entity + ':' + c.row);
    if (c && c.k === 'row' && L.ws.img > 0) q.set('img', L.ws.img);
    if (L.selected != null) q.set('run', L.selected);
    const s = q.toString().replace(/%3A/gi, ':');
    return '#lab' + (s ? '&' + s : '');
  }
  const onLabPage = () => S.review && S.page === 'lab' && !S.start && !S.doc;
  function syncAddr() {
    if (!L.visible || !onLabPage() || /(^#|&)row=/.test(location.hash)) return;
    const a = labAddr();
    if (location.hash !== a) history.replaceState(history.state, '', a);
  }
  /** Apply an address: add its subject to the tray and select it, the picture and the run. */
  async function readAddr(hash) {
    const q = new URLSearchParams(/^#lab(&|$)/.test(hash || '') ? hash.slice(4) : '');
    const s = /^([a-z0-9_]+):(\d+)$/.exec(q.get('s') || '');
    if (s) await addSubject(s[1], Number(s[2]), Number(q.get('img')) || 0);
    const run = Number(q.get('run'));
    if (run > 0) {
      if (!L.runs.has(run)) { try { L.runs.set(run, await lj('/runs/' + run)); } catch (e) { /* gone: ignore */ } }
      if (L.runs.has(run)) L.selected = run;
    }
  }

  // ── tray ─────────────────────────────────────────────────────────────────────────────────────
  async function loadSubject(it) {
    const r = await lj('/subjects/' + it.entity + '/' + it.row);
    L.subj[keyOf(it)] = r;
    it.label = r.label;
    return r;
  }
  async function addSubject(entity, row, img) {
    let it = L.ws.tray.find(x => x.k === 'row' && x.entity === entity && x.row === row);
    if (!it) { it = { k: 'row', entity, row, label: entity + ' #' + row }; L.ws.tray.push(it); }
    try { await loadSubject(it); } catch (e) { fail(e); }
    selectItem(keyOf(it), img || 0);
  }
  function selectItem(key, img) {
    if (L.ws.cur !== key) { L.selected = null; L.peek = null; L.excluded.clear(); }
    L.ws.cur = key; L.ws.img = img || 0; L.ws.multi = []; L.box = null;
    saveWs();
    if (L.built) { paintTray(); paintStage(); paintForm(); if (L.ws.scope === 'subject') reloadRuns(); else paintHistory(); syncAddr(); }
  }
  function removeItem(key) {
    L.ws.tray = L.ws.tray.filter(it => keyOf(it) !== key);
    delete L.subj[key];
    delete L.ws.flags[key];
    if (L.ws.cur === key) selectItem(L.ws.tray.length ? keyOf(L.ws.tray[0]) : null, 0);
    else { saveWs(); paintTray(); }
  }
  /** A pipette token of this app → its subject; anything else is ignored. */
  function tokenSubject(text) {
    const m = /^@([a-z0-9-]+)\/([a-z0-9_]+):(\d+)$/.exec(String(text || '').trim());
    if (!m) return null;
    if (m[1] !== L.meta.app) { toast(T('token_other_app', { app: m[1] }), 'warn'); return null; }
    return { entity: m[2], row: Number(m[3]) };
  }

  // ── DOM (built once) ─────────────────────────────────────────────────────────────────────────
  const D = {};

  function build() {
    D.pill = h('span', { class: 'lab-pill', 'data-tip': 'Image Lab' }, '…');
    D.back = h('a', { class: 'btn sm lab-back', hidden: true });
    D.back.onclick = ev => {
      const s = curSubj(); if (!s || ev.button || ev.metaKey || ev.ctrlKey || ev.shiftKey) return;
      ev.preventDefault(); openDetail(s.entity, s.row, false, s.label);
    };

    // tray: subjects + uploads, the picker, the drop zone
    D.tray = h('div', { class: 'lab-tray' });
    D.strip = h('div', { class: 'lab-strip' });
    D.pickSel = h('select', { class: 'inp lab-picksel' });
    D.pickIn = h('input', { class: 'inp', placeholder: T('pick_ph') });
    D.pickList = h('div', { class: 'lab-picklist' });
    let pickT = 0;
    const runPick = async () => {
      const e = D.pickSel.value; if (!e) return;
      try {
        const d = await lj('/subjects/' + e + '?q=' + encodeURIComponent(D.pickIn.value.trim()));
        D.pickList.replaceChildren(...(d.rows || []).map(r => {
          const b = h('button', { class: 'lab-pickrow', type: 'button' },
            r.cover ? h('img', { src: '/f/' + r.cover + '?w=160', alt: '' }) : h('span', { class: 'lab-pickrow-none' }),
            h('span', {}, r.t || ('#' + r.id)));
          b.onclick = () => { D.pickList.textContent = ''; D.pickIn.value = ''; addSubject(e, r.id, 0); };
          return b;
        }));
        if (!(d.rows || []).length) D.pickList.replaceChildren(h('div', { class: 'lab-hint' }, T('pick_none')));
      } catch (err) { fail(err); }
    };
    D.pickIn.oninput = () => { clearTimeout(pickT); pickT = setTimeout(runPick, 200); };
    D.pickIn.onfocus = runPick;
    D.pickSel.onchange = runPick;
    D.picker = h('div', { class: 'lab-picker' }, h('div', { class: 'lab-pickbar' }, D.pickSel, D.pickIn), D.pickList);

    D.fileIn = h('input', { class: 'lab-filein', type: 'file', accept: 'image/*,.glb,.gltf,.obj,model/gltf-binary' });
    D.drop = h('div', { class: 'lab-drop', tabindex: 0 }, T('drop_hint'));
    D.fileIn.onchange = () => { const f = D.fileIn.files && D.fileIn.files[0]; if (f) upload(f); D.fileIn.value = ''; };
    D.drop.onclick = () => D.fileIn.click();
    ['dragenter', 'dragover'].forEach(ev => D.drop.addEventListener(ev, e => { e.preventDefault(); D.drop.classList.add('over'); }));
    D.drop.addEventListener('dragleave', () => D.drop.classList.remove('over'));
    D.drop.addEventListener('drop', e => {
      e.preventDefault(); D.drop.classList.remove('over');
      const f = e.dataTransfer && e.dataTransfer.files && e.dataTransfer.files[0];
      if (f) { upload(f); return; }
      const tok = tokenSubject(e.dataTransfer && e.dataTransfer.getData('text/plain'));
      if (tok) addSubject(tok.entity, tok.row, 0);
    });

    // tools + form
    D.tabBar = h('div', { class: 'lab-tabs' });
    D.engineSel = h('select', { class: 'inp' });
    D.engineSel.onchange = () => { L.ws.engine[L.ws.tool] = D.engineSel.value; saveWs(); };
    D.engineRow = ui.field(T('engine'), D.engineSel);
    buildFields();
    D.fieldBox = h('div', {});
    D.stepsIn = h('input', { class: 'inp', type: 'number', min: 1, max: 60, value: 16 });
    D.seedIn = h('input', { class: 'inp', type: 'number', placeholder: T('seed_random') });
    D.adv = h('details', { class: 'lab-adv' }, h('summary', {}, T('advanced')),
      h('div', { class: 'lab-advrow' }, h('label', {}, T('steps')), D.stepsIn),
      h('div', { class: 'lab-advrow' }, h('label', {}, T('seed')), D.seedIn));
    D.go = h('button', { class: 'btn primary', 'data-submit': '', title: T('start_title', { key: K('dialog.submit') }) });
    D.go.onclick = goClick;
    D.goMsg = h('p', { class: 'lab-gomsg' });

    D.left = h('div', { class: 'lab-left' }, D.tray, D.strip, D.picker, D.drop, D.fileIn, D.tabBar, D.engineRow, D.fieldBox, D.adv, D.go, D.goMsg);

    // stage
    D.stageBar = h('div', { class: 'lab-stagebar' });
    D.stageView = h('div', { class: 'lab-stageview' });
    D.info = h('div', { class: 'lab-info' });
    D.boxEl = h('div', { class: 'lab-box' });
    D.cropEl = h('div', { class: 'lab-crop' }, ...['nw', 'ne', 'sw', 'se'].map(c => h('div', { class: 'lab-crop-h ' + c, 'data-c': c })));
    D.cropEl.addEventListener('pointerdown', cropDrag);
    D.cropBg = h('div', { class: 'lab-crop-bg' });
    D.cropSize = h('span', { class: 'lab-hint' });
    if (window.ResizeObserver) new ResizeObserver(() => { placeBox(); placeCrop(); }).observe(D.stageView);
    D.main = h('div', { class: 'lab-main' }, D.stageBar, D.stageView, D.info);

    // history
    D.scopeSel = h('select', { class: 'inp' }, h('option', { value: 'subject' }, T('hist_subject')), h('option', { value: 'all' }, T('hist_all')));
    D.appsSel = h('select', { class: 'inp' }, h('option', { value: 'own' }, T('hist_own_app')), h('option', { value: 'all' }, T('hist_all_apps')));
    D.scopeSel.onchange = () => { L.ws.scope = D.scopeSel.value; saveWs(); reloadRuns(); };
    D.appsSel.onchange = () => { L.ws.apps = D.appsSel.value; saveWs(); reloadRuns(); };
    D.trashBox = h('input', { type: 'checkbox' });
    D.trashBox.onchange = () => reloadRuns();
    D.histBar = h('div', { class: 'lab-histbar' }, D.scopeSel, D.appsSel, h('label', { class: 'lab-check' }, D.trashBox, ' ' + T('hist_deleted')));
    D.queue = h('div', { class: 'lab-queue-list' });
    D.hist = h('div', { class: 'lab-queue' }, D.histBar, D.queue);

    L.root = h('div', { class: 'lab-page', 'data-keys-own': '', 'data-submit-scope': '' }, h('div', { class: 'lab-body' }, D.left, D.main, D.hist));
    L.root.addEventListener('paste', e => {
      const tg = e.target;
      if (tg && (tg.isContentEditable || /^(INPUT|TEXTAREA|SELECT)$/.test(tg.tagName))) return;
      const tok = tokenSubject(e.clipboardData && e.clipboardData.getData('text/plain'));
      if (tok) { e.preventDefault(); addSubject(tok.entity, tok.row, 0); }
    });
    L.built = true;
  }

  // ── form fields per tool ─────────────────────────────────────────────────────────────────────
  const F = {};
  function input(key, el) { F[key] = el; el.addEventListener('input', () => { L.ws.form[key] = el.value; saveWs(); }); el.addEventListener('change', () => { L.ws.form[key] = el.value; saveWs(); }); return el; }
  function flagBox(key, label, tip) {
    const box = h('input', { type: 'checkbox' });
    box.onchange = () => { const k = L.ws.cur || '_'; L.ws.flags[k] = Object.assign({}, L.ws.flags[k], { [key]: box.checked }); saveWs(); };
    F[key] = box;
    return h('label', { class: 'lab-check', title: tip }, box, ' ' + label);
  }
  function buildFields() {
    const fix = input('fix', h('textarea', { class: 'inp', rows: 2, placeholder: T('fix_ph') }));
    const nobg = h('div', { class: 'ui-stack' },
      h('p', { class: 'lab-hint' }, T('nobg_hint')),
      flagBox('no_wheels', T('no_wheels'), T('no_wheels_tip')),
      flagBox('mirror_clean', T('mirror_clean'), T('mirror_clean_tip')),
      ui.field(T('fix_label'), fix),
      h('p', { class: 'lab-hint' }, T('fix_hint')));
    const edit = h('div', { class: 'ui-stack' },
      ui.field(T('edit_label'), input('prompt', h('textarea', { class: 'inp', rows: 3, placeholder: T('edit_ph') }))),
      h('p', { class: 'lab-hint' }, T('edit_hint')));
    const hexIn = input('hex', h('input', { class: 'inp', placeholder: T('hex_ph') }));
    D.swatch = h('span', { class: 'lab-swatch', title: T('swatch_title') });
    hexIn.addEventListener('input', paintSwatch);
    const swDrop = h('div', { class: 'lab-drop' }, T('swatch_drop'));
    const swIn = h('input', { class: 'lab-filein', type: 'file', accept: 'image/*' });
    swDrop.onclick = () => swIn.click();
    swIn.onchange = () => { const f = swIn.files && swIn.files[0]; if (f) swatchFile(f); swIn.value = ''; };
    ['dragenter', 'dragover'].forEach(ev => swDrop.addEventListener(ev, e => { e.preventDefault(); e.stopPropagation(); swDrop.classList.add('over'); }));
    swDrop.addEventListener('dragleave', () => swDrop.classList.remove('over'));
    swDrop.addEventListener('drop', e => {
      e.preventDefault(); e.stopPropagation(); swDrop.classList.remove('over');
      const f = e.dataTransfer && e.dataTransfer.files && e.dataTransfer.files[0];
      if (f) swatchFile(f);
    });
    const color = h('div', { class: 'ui-stack' },
      ui.field(T('target_label'), input('target', h('input', { class: 'inp', placeholder: T('target_ph') }))),
      ui.field(T('value_label'), input('value', h('input', { class: 'inp', placeholder: T('value_ph') }))),
      ui.field(T('hex_label'), h('div', { class: 'lab-colorrow' }, D.swatch, hexIn)), swDrop, swIn,
      ui.field(T('extra_label'), input('extra', h('textarea', { class: 'inp', rows: 2, placeholder: T('optional') }))),
      h('p', { class: 'lab-hint' }, T('color_hint')));
    const factorize = h('div', { class: 'ui-stack' },
      h('p', { class: 'lab-hint' }, T('factorize_hint')),
      ui.field(T('directions'), input('directions', h('select', { class: 'inp' }, h('option', { value: '1' }, T('directions_1')), h('option', { value: '8' }, T('directions_8'))))),
      ui.field(T('target_px'), input('target_px', h('input', { class: 'inp', type: 'number', min: 16, max: 1024, value: 256 }))),
      ui.field(T('post'), input('post', h('select', { class: 'inp' }, h('option', { value: 'off' }, T('post_off')), h('option', { value: 'palette' }, T('post_palette'))))));
    D.fields = { freisteller: nobg, bearbeiten: edit, umfaerben: color, factorize };
  }
  function paintSwatch() {
    const v = (F.hex.value || '').trim();
    D.swatch.style.background = /^#([0-9a-f]{3}|[0-9a-f]{6})$/i.test(v) ? v : 'transparent';
  }
  function swatchFile(f) {
    if (!f.type || f.type.indexOf('image/') !== 0) { toast(T('swatch_not_image'), 'warn'); return; }
    const url = URL.createObjectURL(f), img = new Image();
    img.onload = () => {
      const hex = swatchHex(img);
      URL.revokeObjectURL(url);
      if (!hex) { toast(T('swatch_no_color'), 'warn'); return; }
      F.hex.value = hex; L.ws.form.hex = hex; saveWs(); paintSwatch();
    };
    img.onerror = () => { URL.revokeObjectURL(url); toast(T('swatch_unreadable'), 'warn'); };
    img.src = url;
  }
  /** Mean colour of the central 60 % of a swatch picture, transparent pixels skipped. */
  function swatchHex(img) {
    const w = img.naturalWidth, ht = img.naturalHeight, c = document.createElement('canvas');
    c.width = w; c.height = ht;
    const g = c.getContext('2d');
    g.drawImage(img, 0, 0);
    const px = g.getImageData(Math.floor(w * 0.2), Math.floor(ht * 0.2), Math.max(1, Math.floor(w * 0.6)), Math.max(1, Math.floor(ht * 0.6))).data;
    let r = 0, gg = 0, b = 0, n = 0;
    for (let i = 0; i < px.length; i += 4) { if (px[i + 3] === 0) continue; r += px[i]; gg += px[i + 1]; b += px[i + 2]; n += 1; }
    if (!n) return null;
    const x = v => Math.round(v / n).toString(16).padStart(2, '0');
    return ('#' + x(r) + x(gg) + x(b)).toUpperCase();
  }
  /** Put the stored form values and the current subject's flags into the fields. */
  function fillForm() {
    Object.entries(F).forEach(([k, el]) => {
      if (el.type === 'checkbox') el.checked = !!((L.ws.flags[L.ws.cur || '_'] || {})[k]);
      else if (L.ws.form[k] != null) el.value = L.ws.form[k];
    });
    paintSwatch();
  }

  // ── tools (GET /engines) ─────────────────────────────────────────────────────────────────────
  function paintTabs() {
    if (!toolInfo(L.ws.tool) && L.tools.length) L.ws.tool = L.tools[0].id;
    D.tabBar.textContent = '';
    L.tools.forEach(tl => {
      const b = h('button', { class: 'btn' + (tl.id === L.ws.tool ? ' on' : ''), type: 'button' }, t(tl.label_key));
      b.onclick = () => { L.ws.tool = tl.id; saveWs(); paintTabs(); paintForm(); paintStage(); };
      D.tabBar.appendChild(b);
    });
  }
  function paintForm() {
    if (!L.tools.length) { D.fieldBox.replaceChildren(h('p', { class: 'lab-hint' }, T('no_tools'))); D.engineRow.hidden = true; return; }
    if (!toolInfo(L.ws.tool)) L.ws.tool = L.tools[0].id;
    const tl = toolInfo(L.ws.tool);
    D.fieldBox.replaceChildren(D.fields[tl.id] || D.fields.bearbeiten);
    const enabled = tl.engines.filter(id => (L.engines.find(e => e.id === id) || {}).enabled);
    D.engineRow.hidden = enabled.length < 2;
    D.engineSel.replaceChildren(...enabled.map(id => h('option', { value: id }, id + (id === tl.default_engine ? ' · ' + T('default') : ''))));
    D.engineSel.value = enabled.includes(L.ws.engine[tl.id]) ? L.ws.engine[tl.id] : (tl.default_engine || enabled[0] || '');
    D.adv.hidden = tl.input === 'model3d';
    fillForm();
    paintGo();
  }

  // ── tray + source strip ──────────────────────────────────────────────────────────────────────
  const mb = n => (n >= 104857600 ? Math.round(n / 1048576) : (n / 1048576).toFixed(1)) + ' MB';
  function paintTray() {
    D.tray.textContent = '';
    if (!L.ws.tray.length) D.tray.appendChild(h('p', { class: 'lab-hint' }, T('tray_empty')));
    L.ws.tray.forEach(it => {
      const k = keyOf(it), on = k === L.ws.cur;
      let thumb;
      if (it.k === 'row') {
        const s = L.subj[k], c = s && s.images[0];
        thumb = c ? h('img', { src: '/f/' + c.sha + '.' + c.ext + '?w=160', alt: '' }) : h('div', { class: 'lab-src-none' }, T('no_image'));
      } else thumb = it.model ? h('div', { class: 'lab-src-3d' }, '3D') : h('img', { src: '/f/' + it.sha + '.' + it.ext + '?w=160', alt: '' });
      const label = it.k === 'row' ? it.label : (it.name || it.sha.slice(0, 8));
      const x = h('button', { class: 'lab-trayx', type: 'button', title: T('tray_remove') }, '×');
      x.onclick = ev => { ev.stopPropagation(); removeItem(k); };
      const cell = h('div', { class: 'lab-src' + (on ? ' cur sel' : '') + (it.model ? ' model' : ''),
        'data-q': it.k === 'row' ? qPay({ k: 'token', t: '@' + L.meta.app + '/' + it.entity + ':' + it.row }) : null,
        title: label + (it.size ? ' · ' + mb(it.size) : '') }, thumb, h('div', { class: 'lab-src-nr' }, label), x);
      cell.onclick = () => selectItem(k, 0);
      D.tray.appendChild(cell);
    });
    paintStrip();
    paintBar();
  }
  function paintStrip() {
    D.strip.textContent = '';
    const s = curSubj();
    if (!s) return;
    s.images.forEach(im => {
      const i = im.pos, inMulti = L.ws.multi.includes(i);
      const cell = h('div', { class: 'lab-src' + (L.ws.multi.length ? (inMulti ? ' sel multi' : '') : L.ws.img === i ? ' sel' : ''),
        title: T('strip_title', { n: i + 1, mod: MOD(), all: K('lab.select_all') }) }, h('img', { src: '/f/' + im.sha + '.' + im.ext + '?w=160', alt: '' }));
      cell.onclick = e => {
        if (e.metaKey || e.ctrlKey) {
          if (!L.ws.multi.length) L.ws.multi = [L.ws.img];
          L.ws.multi = L.ws.multi.includes(i) ? L.ws.multi.filter(x => x !== i) : L.ws.multi.concat(i).sort((a, b) => a - b);
          if (L.ws.multi.length === 1) { L.ws.img = L.ws.multi[0]; L.ws.multi = []; } else if (!L.ws.multi.length) L.ws.img = i;
        } else { L.ws.multi = []; L.ws.img = i; }
        L.selected = null; L.box = null; saveWs();
        paintStrip(); paintStage(); syncAddr();
      };
      D.strip.appendChild(cell);
    });
    if (!s.images.length) D.strip.appendChild(h('div', { class: 'lab-hint' }, T('subject_no_images')));
    if (L.ws.multi.length > 1) D.strip.appendChild(h('div', { class: 'lab-multi' }, T('multi_hint', { n: L.ws.multi.length, mod: MOD() })));
  }
  function paintBar() {
    if (!L.visible) return;
    const s = curSubj();
    D.back.hidden = !s;
    if (s) {
      const href = baseHash() + '&re=' + s.entity + '&row=' + s.row;
      D.back.href = href; D.back.setAttribute('data-href', href); D.back.setAttribute('data-title', s.label);
      D.back.title = t('crumb.back_to', { title: s.label }); D.back.textContent = '→ ' + s.label;
    }
    pageTitle('lab', s ? 'Image Lab — ' + s.label : 'Image Lab');
  }

  // ── upload (XHR: only it reports upload progress) ────────────────────────────────────────────
  let uploading = false;
  async function upload(f) {
    if (uploading) { warn(T('upload_busy')); return; }
    if (!f.size) { warn(T('upload_empty')); return; }
    if (f.size > MAX_UPLOAD) { warn(T('upload_too_big', { name: f.name, size: mb(f.size), max: mb(MAX_UPLOAD) })); return; }
    uploading = true;
    const pct = x => { const p = Math.round(x * 100); D.drop.textContent = T('uploading', { pct: p }); say(f.name + ' (' + mb(f.size) + ') — ' + p + ' %'); };
    pct(0);
    try {
      const d = await uploadXHR(f, pct);
      const it = { k: 'up', sha: d.sha, ext: d.ext, name: f.name, size: f.size, model: !!d.model || isModelName(f.name) };
      if (!L.ws.tray.some(x => keyOf(x) === keyOf(it))) L.ws.tray.push(it);
      selectItem(keyOf(it), 0);
      say(T(it.model ? 'uploaded_model' : 'uploaded', { name: f.name, size: mb(f.size) }), 'ok');
    } catch (e) {
      const why = T('upload_failed', { msg: (e && e.message) || e });
      say(why, 'err'); toast(why, 'err');
    } finally { uploading = false; D.drop.textContent = T('drop_hint'); }
  }
  function uploadXHR(f, onProgress) {
    return new Promise((resolve, reject) => {
      const fd = new FormData();
      fd.append('image', f, f.name);
      const xhr = new XMLHttpRequest();
      xhr.open('POST', '/api/m/lab/upload');
      xhr.setRequestHeader('x-csrf', (M && M.csrf) || '');
      xhr.upload.onprogress = ev => { if (ev.lengthComputable) onProgress(ev.loaded / ev.total); };
      xhr.onload = () => {
        if (xhr.status === 401) { location.href = '/login'; reject(new Error('login')); return; }
        let j = {};
        try { j = JSON.parse(xhr.responseText); } catch (err) { /* a plain-text error page */ }
        if (xhr.status >= 400) { reject(new Error(j.code ? errText(j) : (j.error || xhr.statusText || ('HTTP ' + xhr.status)))); return; }
        resolve(j);
      };
      xhr.onerror = () => reject(new Error(T('net_error')));
      xhr.onabort = () => reject(new Error(T('aborted')));
      xhr.send(fd);
    });
  }

  // ── stage ────────────────────────────────────────────────────────────────────────────────────
  const srcKey = () => { const c = cur(); return !c ? '' : c.k === 'up' ? 'u' + c.sha : 'p' + L.ws.img; };
  const shownRun = () => { const r = L.selected != null && L.runs.get(L.selected); return r && r.status === 'done' ? r : null; };
  const outUrl = (r, q) => '/api/m/lab/runs/' + r.id + '/out' + (q ? '?' + q : '');
  let boxImg = null;
  function placeBox() {
    const img = boxImg;
    if (!L.box || !img || !img.isConnected || !img.naturalWidth) { D.boxEl.remove(); return; }
    const r = img.getBoundingClientRect(), p = D.stageView.getBoundingClientRect(), [tp, l, b, rr] = L.box;
    D.boxEl.style.left = (r.left - p.left + l / 1000 * r.width) + 'px';
    D.boxEl.style.top = (r.top - p.top + tp / 1000 * r.height) + 'px';
    D.boxEl.style.width = ((rr - l) / 1000 * r.width) + 'px';
    D.boxEl.style.height = ((b - tp) / 1000 * r.height) + 'px';
    if (!D.boxEl.isConnected) D.stageView.appendChild(D.boxEl);
  }
  function armBox(img, key) {
    boxImg = img;
    img.classList.add('boxable');
    img.draggable = false;
    img.title = T('box_draw');
    img.addEventListener('load', placeBox);
    img.addEventListener('pointerdown', e => {
      if (e.button !== 0) return;
      e.preventDefault();
      const r = img.getBoundingClientRect();
      const g = (x, y) => [Math.round(Math.min(1000, Math.max(0, (y - r.top) / r.height * 1000))), Math.round(Math.min(1000, Math.max(0, (x - r.left) / r.width * 1000)))];
      const [y0, x0] = g(e.clientX, e.clientY);
      img.setPointerCapture(e.pointerId);
      const move = ev => { const [y1, x1] = g(ev.clientX, ev.clientY); L.box = [Math.min(y0, y1), Math.min(x0, x1), Math.max(y0, y1), Math.max(x0, x1)]; L.boxKey = key; placeBox(); };
      const up = () => {
        img.removeEventListener('pointermove', move); img.removeEventListener('pointerup', up);
        if (L.box && (L.box[2] - L.box[0] < 10 || L.box[3] - L.box[1] < 10)) L.box = null;   // a click is no box
        paintStage();
      };
      img.addEventListener('pointermove', move); img.addEventListener('pointerup', up);
    });
  }
  const clearBoxBtn = () => { const b = h('button', { class: 'btn sm', type: 'button' }, T('box_clear')); b.onclick = () => { L.box = null; paintStage(); }; return b; };
  /** Flip buttons, plus the square crop on one picture (`key` = its stage key; none on a multi-picture selection). */
  function mirrorBtns(key) {
    const mk = (label, title, fn) => { const b = h('button', { class: 'btn sm', type: 'button', title }, label); b.onclick = fn; return b; };
    const btns = [h('span', { class: 'lab-sp' }), mk(T('flip_h'), T('flip_h_title'), () => mirror('flip_h')), mk(T('flip_v'), T('flip_v_title'), () => mirror('flip_v'))];
    if (key) btns.push(mk(T('crop_square'), T('crop_square_title'), () => { L.crop = { key, x: 0, y: 0, s: null }; L.box = null; paintStage(); }));
    return btns;
  }

  // square crop: a frame on the picture, moved by dragging it and resized from a corner, always square in pixels.
  // It may grow past the picture (labd pads the canvas, a later Bearbeiten run fills it): on an axis where the frame
  // is smaller than the picture it stays inside, where it is larger the whole picture stays inside the frame.
  let cropImg = null, cropFit = null, cropDragging = false;
  const CROP_PAD_MAX = 12000;   // labd's PAD_MAX_PX
  const cropMax = (nw, nh) => Math.min(2 * Math.max(nw, nh), CROP_PAD_MAX);
  const cropPos = (v, s, n) => Math.min(Math.max(0, n - s), Math.max(Math.min(0, n - s), v));
  function placeCrop() {
    const img = cropImg, c = L.crop;
    if (!c || !img || !img.isConnected || !img.naturalWidth) { D.cropEl.remove(); D.cropBg.remove(); return; }
    const nw = img.naturalWidth, nh = img.naturalHeight;
    if (c.s == null) { c.s = Math.min(nw, nh); c.x = Math.round((nw - c.s) / 2); c.y = Math.round((nh - c.s) / 2); }
    // fit picture ∪ frame into the stage, never above natural size; the scale holds still while a drag runs
    if (!cropDragging || !cropFit) {
      const v = D.stageView, cs = getComputedStyle(v);
      const u = [Math.min(0, c.x), Math.min(0, c.y), Math.max(nw, c.x + c.s), Math.max(nh, c.y + c.s)];
      const aw = v.clientWidth - parseFloat(cs.paddingLeft) - parseFloat(cs.paddingRight), ah = v.clientHeight - parseFloat(cs.paddingTop) - parseFloat(cs.paddingBottom);
      const k = Math.min(1, aw / (u[2] - u[0]), ah / (u[3] - u[1]));
      cropFit = { k, ox: (v.clientWidth - (u[2] - u[0]) * k) / 2 - u[0] * k, oy: (v.clientHeight - (u[3] - u[1]) * k) / 2 - u[1] * k };
    }
    const { k, ox, oy } = cropFit, frame = { left: ox + c.x * k + 'px', top: oy + c.y * k + 'px', width: c.s * k + 'px', height: c.s * k + 'px' };
    Object.assign(img.style, { left: ox + 'px', top: oy + 'px', width: nw * k + 'px', height: nh * k + 'px' });
    Object.assign(D.cropEl.style, frame);
    Object.assign(D.cropBg.style, frame);
    // the side labd will cut: the box travels on the 0–1000 grid, labd takes the short side of it in pixels
    const rnd = v => Math.sign(v) * Math.round(Math.abs(v));   // Rust's f64::round
    const b = cropBox(), px = (v, n) => rnd(v / 1000 * n), side = Math.min(px(b[2], nh) - px(b[0], nh), px(b[3], nw) - px(b[1], nw));
    D.cropSize.textContent = side + ' × ' + side + ' px';
    if (!D.cropBg.isConnected) D.stageView.insertBefore(D.cropBg, img);
    if (!D.cropEl.isConnected) D.stageView.appendChild(D.cropEl);
  }
  /** The frame on the smallest square holding the whole picture (padded on its short side). */
  function cropWhole() {
    const c = L.crop, img = cropImg;
    if (!c || !img || !img.naturalWidth) return;
    const nw = img.naturalWidth, nh = img.naturalHeight;
    c.s = Math.min(Math.max(nw, nh), cropMax(nw, nh)); c.x = Math.round((nw - c.s) / 2); c.y = Math.round((nh - c.s) / 2);
    placeCrop();
  }
  /** The frame as labd's box: `[top, left, bottom, right]` on 0–1000 of the shown picture. */
  function cropBox() {
    const c = L.crop, nw = cropImg.naturalWidth, nh = cropImg.naturalHeight, g = (v, n) => Math.round(v / n * 1000);
    return [g(c.y, nh), g(c.x, nw), g(c.y + c.s, nh), g(c.x + c.s, nw)];
  }
  function cropDrag(e) {
    const c = L.crop, img = cropImg;
    if (e.button !== 0 || !c || c.s == null || !img) return;
    e.preventDefault();
    const nw = img.naturalWidth, nh = img.naturalHeight, k = cropFit.k;
    const corner = e.target.dataset.c, x0 = c.x, y0 = c.y, s0 = c.s, px0 = e.clientX, py0 = e.clientY;
    const lo = Math.min(64, nw, nh), hi = cropMax(nw, nh);
    // a corner drag keeps the opposite corner where it is (as far as the position rule lets it)
    const ex = corner && corner[1] === 'e' ? 1 : -1, sy = corner && corner[0] === 's' ? 1 : -1;
    const ax = ex > 0 ? x0 : x0 + s0, ay = sy > 0 ? y0 : y0 + s0;
    const move = ev => {
      const dx = (ev.clientX - px0) / k, dy = (ev.clientY - py0) / k;
      if (!corner) { c.x = Math.round(cropPos(x0 + dx, s0, nw)); c.y = Math.round(cropPos(y0 + dy, s0, nh)); }
      else {
        c.s = Math.round(Math.min(hi, Math.max(lo, s0 + ex * dx, s0 + sy * dy)));
        c.x = Math.round(cropPos(ex > 0 ? ax : ax - c.s, c.s, nw)); c.y = Math.round(cropPos(sy > 0 ? ay : ay - c.s, c.s, nh));
      }
      placeCrop();
    };
    const up = () => {
      D.cropEl.removeEventListener('pointermove', move); D.cropEl.removeEventListener('pointerup', up);
      cropDragging = false; placeCrop();   // refit the stage to the new frame
    };
    cropDragging = true;
    D.cropEl.setPointerCapture(e.pointerId);
    D.cropEl.addEventListener('pointermove', move); D.cropEl.addEventListener('pointerup', up);
  }
  /** Crop mode's bar and frame on `img`; true when crop mode is on for `key`. */
  function cropStage(img, key) {
    if (!L.crop) return false;
    if (L.crop.key !== key) { L.crop = null; return false; }
    cropImg = img; cropFit = null;
    img.draggable = false;
    img.classList.add('cropping');
    img.addEventListener('load', placeCrop);
    const whole = h('button', { class: 'btn sm', type: 'button', title: T('crop_whole_title') }, T('crop_whole'));
    whole.onclick = cropWhole;
    const cancel = h('button', { class: 'btn sm', type: 'button' }, t('cancel'));
    cancel.onclick = () => { L.crop = null; paintStage(); };
    const go = h('button', { class: 'btn sm primary', type: 'button' }, T('crop_apply'));
    go.onclick = cropApply;
    D.stageBar.append(h('span', { class: 'lab-hint' }, T('crop_hint')), D.cropSize, h('span', { class: 'lab-sp' }), whole, cancel, go);
    return true;
  }
  async function cropApply() {
    if (!L.crop || L.crop.s == null || !cropImg) return;
    await mirror('crop_square', cropBox());
  }

  function paintStage() {
    if (!L.built) return;
    D.stageBar.textContent = ''; D.stageView.textContent = ''; boxImg = null; cropImg = null;
    const run = shownRun(), c = cur(), s = curSubj();
    L.painted = run ? run.id : null;
    if (L.box && L.boxKey !== (run ? 'r' + run.id : srcKey())) L.box = null;
    if (run) {
      const img = h('img', { class: 'lab-stage-img on-white', src: outUrl(run), alt: '' });
      if (own(run) && cropStage(img, 'r' + run.id)) {
        D.stageView.appendChild(img);
        placeCrop();
        paintInfo('run=' + run.id);
        return;
      }
      if (own(run)) {
        D.stageBar.appendChild(h('span', { class: 'lab-hint' }, T(L.box ? 'fix_box_set' : 'fix_box_draw')));
        if (L.box) D.stageBar.appendChild(clearBoxBtn());
        mirrorBtns('r' + run.id).forEach(b => D.stageBar.appendChild(b));
        if (run.subject) D.stageBar.appendChild(replaceBtn(run));
      } else D.stageBar.appendChild(h('span', { class: 'lab-hint' }, T('readonly_hint', { app: run.app })));
      D.stageView.appendChild(img);
      if (own(run)) { armBox(img, 'r' + run.id); placeBox(); }
      paintInfo('run=' + run.id);
      return;
    }
    if (s && L.ws.multi.length > 1) {
      L.crop = null;
      mirrorBtns().forEach(b => D.stageBar.appendChild(b));
      D.stageView.appendChild(h('div', { class: 'lab-multigrid' }, ...L.ws.multi.map(i => s.images[i]).filter(Boolean).map(im =>
        h('img', { src: '/f/' + im.sha + '.' + im.ext + '?w=480', alt: '', title: T('image_n', { n: im.pos + 1 }) }))));
      D.info.textContent = T('multi_n', { n: L.ws.multi.length }); infoSeq++;
      return;
    }
    let im = null;
    if (c && c.k === 'up') im = { sha: c.sha, ext: c.ext, model: c.model };
    else if (s) im = s.images[L.ws.img] || null;
    if (!im) { D.stageView.appendChild(h('div', { class: 'lab-stage-empty' }, T(c ? 'no_image_chosen' : 'stage_empty'))); paintInfo(null); return; }
    if (im.model) { D.stageView.appendChild(h('div', { class: 'lab-stage-empty' }, T('model_stage', { name: c.name || '' }))); paintInfo('sha=' + im.sha); return; }
    const img = h('img', { class: 'lab-stage-img on-white', src: '/f/' + im.sha + '.' + im.ext, alt: '' });
    if (cropStage(img, srcKey())) {
      D.stageView.appendChild(img);
      placeCrop();
      paintInfo('sha=' + encodeURIComponent(im.sha));
      return;
    }
    const boxTool = L.ws.tool !== 'freisteller' && (toolInfo(L.ws.tool) || {}).input !== 'model3d';
    if (boxTool) {
      D.stageBar.appendChild(h('span', { class: 'lab-hint' }, T(L.box ? 'box_set' : 'box_hint')));
      if (L.box) D.stageBar.appendChild(clearBoxBtn());
    }
    mirrorBtns(srcKey()).forEach(b => D.stageBar.appendChild(b));
    D.stageView.appendChild(img);
    if (boxTool) { armBox(img, srcKey()); placeBox(); }
    paintInfo('sha=' + encodeURIComponent(im.sha));
  }
  const nf = () => S.lang === 'de' ? 'de-DE' : 'en-GB';
  const fmtBytes = n => n >= 1048576 ? (n / 1048576).toLocaleString(nf(), { maximumFractionDigits: 1 }) + ' MB' : Math.max(1, Math.round(n / 1024)).toLocaleString(nf()) + ' KB';
  let infoSeq = 0;
  function paintInfo(q) {
    const seq = ++infoSeq;
    D.info.textContent = q ? '…' : '';
    if (!q) return;
    lj('/info?' + q).then(d => {
      if (seq !== infoSeq) return;
      let line = (d.w != null ? d.w + ' × ' + d.h + ' px · ' : '') + fmtBytes(d.bytes) + ' ' + String(d.format || '').toUpperCase();
      if (d.jpg_bytes != null) line += ' · ' + T('info_as_jpg', { size: fmtBytes(d.jpg_bytes) });
      D.info.replaceChildren(h('div', {}, line), d.name ? h('div', { class: 'lab-info-file' }, h('b', {}, d.name)) : '');
    }).catch(() => { if (seq === infoSeq) D.info.textContent = ''; });
  }

  // ── requests ─────────────────────────────────────────────────────────────────────────────────
  /** The sources of a new run / flip from the current selection (or `null` + a warning). */
  function sourcesBody() {
    const c = cur();
    if (!c) { warn(T('need_subject')); return null; }
    if (c.k === 'up') return { upload_sha: c.sha };
    const s = curSubj();
    if (!s || !s.images.length) { warn(T('subject_no_images')); return null; }
    return { subject: { entity: c.entity, row: c.row }, images: L.ws.multi.length > 1 ? L.ws.multi.slice() : [L.ws.img] };
  }
  /** A local transform at labd (flip_h | flip_v | crop_square inside `box`) of the shown result or the selection. */
  async function mirror(op, box) {
    const run = shownRun();
    let body;
    if (run) body = { run_id: run.id, op, box };
    else { const src = sourcesBody(); if (!src) return; body = Object.assign(src, { op, box }); }
    try {
      const d = await lj('/transform', { body });
      L.crop = null;
      L.selected = d.run_ids[0];
      await refresh();
      toast(op === 'crop_square' ? T('cropped') : T(d.run_ids.length === 1 ? 'mirrored' : 'mirrored_n', { n: d.run_ids.length }));
    } catch (e) { fail(e); }
  }
  const say = (msg, kind) => { D.goMsg.textContent = msg; D.goMsg.className = 'lab-gomsg' + (kind ? ' ' + kind : ''); };
  function warn(msg) { say(msg, 'warn'); toast(msg, 'warn'); }

  /** Own runs of the current subject that are still queued or running (Start becomes Stop on them). */
  function curActive() {
    const c = cur(); if (!c) return [];
    return runsSorted().filter(r => own(r) && ACTIVE.has(r.status) && (c.k === 'row' ? r.subject && r.subject.entity === c.entity && r.subject.row === c.row : !r.subject && r.source_sha === c.sha));
  }
  function paintGo() {
    if (!L.built) return;
    const act = curActive();
    D.go.disabled = L.posting;
    D.go.classList.toggle('danger', !L.posting && act.length > 0);
    D.go.classList.toggle('primary', L.posting || !act.length);
    D.go.textContent = '';
    if (L.posting) D.go.appendChild(h('span', { class: 'lab-go-busy' }, loader('sm'), T('posting')));
    else if (act.length) D.go.appendChild(h('span', { class: 'lab-go-busy' }, loader('sm'), T('stop_n', { n: act.length })));
    else D.go.appendChild(document.createTextNode(T('start')));
  }
  async function goClick() {
    const act = curActive();
    if (act.length) { for (const r of act) await stopRun(r.id); return; }
    start();
  }
  async function start() {
    const tl = toolInfo(L.ws.tool);
    if (!tl) { warn(T('no_tools')); return; }
    const run = shownRun();
    const fix = L.box && /^r\d+$/.test(L.boxKey || '') && run && L.boxKey === 'r' + run.id;
    let body;
    if (fix) body = { from_run: run.id };
    else { body = sourcesBody(); if (!body) return; }
    const c = cur();
    if (tl.input === 'model3d' && !(c && c.k === 'up' && c.model)) { warn(T('need_model')); return; }
    if (tl.input !== 'model3d' && c && c.k === 'up' && c.model && !fix) { warn(T('need_image')); return; }
    const p = {}, v = k => (F[k] && F[k].value || '').trim();
    if (tl.id === 'freisteller') {
      if (fix) { p.bbox = L.box; if (v('fix')) p.prompt = v('fix'); }
      else { if (F.no_wheels.checked) p.no_wheels = true; if (F.mirror_clean.checked) p.mirror_clean = true; }
    } else if (tl.id === 'umfaerben') {
      if (!v('target')) { warn(T('need_target')); return; }
      if (!v('hex') && !v('value')) { warn(T('need_color')); return; }
      Object.assign(p, { target: v('target'), value: v('value'), hex: v('hex'), extra: v('extra') });
    } else if (tl.id === 'factorize') {
      const px = parseInt(v('target_px'), 10);
      Object.assign(p, { directions: v('directions') === '8' ? 8 : 1, target_px: px >= 16 && px <= 1024 ? px : 256, post: v('post') === 'palette' ? 'palette' : 'off' });
    } else {
      if (!v('prompt')) { warn(T('need_prompt')); return; }
      p.prompt = v('prompt');
    }
    if (L.box && tl.id !== 'freisteller') p.bbox = L.box;
    if (tl.input !== 'model3d') {
      const steps = parseInt(D.stepsIn.value, 10), seed = parseInt(D.seedIn.value, 10);
      if (steps >= 1 && steps <= 60) p.steps = steps;
      if (Number.isFinite(seed)) p.seed = seed;
    }
    body.tool = tl.id;
    if (!D.engineRow.hidden && D.engineSel.value) body.engine = D.engineSel.value;
    body.params = p;
    L.posting = true; paintGo(); say(T('posting'), ''); notifyAsk();
    try {
      const d = await lj('/runs', { body });
      const ids = d.run_ids || [];
      const what = ids.length > 1 ? T('queued_n', { n: ids.length, first: ids[0], last: ids[ids.length - 1] }) : T('queued_one', { id: ids[0] });
      say(T('queued_msg', { what, pos: d.position + 1 }), 'ok');
      toast(T('queued_toast', { what, pos: d.position + 1 }));
      await refresh();
    } catch (e) {
      const why = T('not_started', { msg: e.message || ('HTTP ' + (e.status || '?')) });
      say(why, 'err'); toast(why, 'err');
    } finally { L.posting = false; paintGo(); }
  }
  async function stopRun(id) {
    try { await lj('/runs/' + id + '/cancel', { body: {} }); await refresh(); } catch (e) { fail(e); }
  }
  async function deleteRuns(runs, btn) {
    const msg = runs.length === 1 ? T('delete_ask', { id: runs[0].id }) : T('delete_ask_n', { n: runs.length, ids: runs.map(r => '#' + r.id).join(', ') });
    if (!await ask(msg, T('delete'))) return;
    const tile = btn && btn.closest('.lab-tile');
    if (btn) { btn.disabled = true; btn.textContent = T('deleting'); }
    if (tile) tile.classList.add('deleting');
    const gone = [];
    try {
      for (const r of runs) { await lj('/runs/' + r.id, { method: 'DELETE' }); gone.push(r.id); }
    } catch (e) { fail(e); }
    gone.forEach(id => { if (!D.trashBox.checked) L.runs.delete(id); if (L.selected === id) L.selected = null; });
    if (gone.length) toast(T(gone.length === 1 ? 'deleted' : 'deleted_n', { id: gone[0], n: gone.length }), '', [t('undo.action'), () => restoreRuns(gone)]);
    paintStage(); paintHistory();
    if (gone.length < runs.length && btn) { btn.disabled = false; btn.textContent = T('delete'); if (tile) tile.classList.remove('deleting'); }
  }
  async function restoreRuns(ids) {
    try { for (const id of ids) await lj('/runs/' + id + '/restore', { body: {} }); await reloadRuns(); toast(T('restored_n', { n: ids.length })); } catch (e) { fail(e); }
  }
  /** Results of one subject onto that row (one undo batch). */
  async function applyRuns(ids, as) {
    if (!ids.length) { warn(T('none_chosen')); return; }
    try {
      const d = await lj('/apply', { body: { run_ids: ids, as } });
      const r0 = L.runs.get(ids[0]);
      pushUndo(d.batch, T(as === 'replace' ? 'replaced_n' : 'appended_n', { n: ids.length, label: r0 && r0.subject ? r0.subject.label : '' }));
      await refreshSubject(d.entity, d.id);
    } catch (e) { fail(e); }
  }
  async function runAction(run, a) {
    if (!await ask(T('action_ask', { action: t(a.label_key), id: run.id }), t(a.label_key), false)) return;
    try {
      const d = await lj('/runs/' + run.id + '/action/' + a.id, { body: {} });
      pushUndo(d.batch, T('action_done', { action: t(a.label_key) }));
      if (d.entity && d.id) openDetail(d.entity, d.id, false, '');
    } catch (e) { fail(e); }
  }
  /** The subject row changed (apply, undo): reload its pictures if it is in the tray. */
  async function refreshSubject(entity, row) {
    const it = L.ws.tray.find(x => x.k === 'row' && x.entity === entity && x.row === row);
    if (!it) return;
    try { await loadSubject(it); } catch (e) { return; }
    paintTray(); paintStage();
  }
  const replaceBtn = run => {
    const b = h('button', { class: 'btn sm primary', type: 'button', title: T('replace_title', { key: K('edit.undo') }) }, T('replace'));
    b.onclick = ev => { ev.stopPropagation(); applyRuns([run.id], 'replace'); };
    return b;
  };

  // ── history ──────────────────────────────────────────────────────────────────────────────────
  function runLabel(r) {
    if (r.tool === 'flip') return T('flipped') + ' ' + (r.params && r.params.op === 'flip_v' ? T('flip_v_short') : T('flip_h_short'));
    if (r.tool === 'crop') return T('cropped');
    const tl = toolInfo(r.tool);
    let s = tl ? t(tl.label_key) : t('lab.tool.' + r.tool);
    if (r.from_run) s += ' · ' + T('fix_of', { id: r.from_run });
    return s;
  }
  const usedText = r => {
    const p = r.params || {};
    return p.user_prompt || (r.tool === 'bearbeiten' ? p.prompt : null) || (r.tool === 'umfaerben' && p.target ? p.target + ' → ' + (p.value || p.hex || '') : null);
  };
  function subjectLine(r) {
    const bits = [];
    if (r.readonly) bits.push(h('span', { class: 'lab-app' }, r.app));
    const lbl = r.subject ? r.subject.label : T('upload_subject');
    const c = cur(), same = r.subject && c && c.k === 'row' && c.entity === r.subject.entity && c.row === r.subject.row;
    if (r.subject && !r.readonly && !same) {
      const a = h('button', { class: 'lab-subj', type: 'button', title: T('subject_open') }, lbl);
      a.onclick = ev => { ev.stopPropagation(); addSubject(r.subject.entity, r.subject.row, r.image_pos || 0); };
      bits.push(a);
    } else bits.push(h('span', { class: 'lab-subj-txt' }, lbl));
    return h('div', { class: 'lab-trow' }, ...bits);
  }
  function flagLines(r, kids) {
    const p = r.params || {}, used = usedText(r);
    if (used) kids.push(h('div', { class: 'lab-prompt', title: used }, used));
    if (p.no_wheels) kids.push(h('div', { class: 'lab-phase' }, T('flag_no_wheels')));
    if (p.mirror_clean) kids.push(h('div', { class: 'lab-phase' }, T('flag_mirror_clean')));
  }
  function delBtn(runs) {
    const b = h('button', { class: 'btn sm danger', type: 'button', title: T('delete_title') }, T('delete'));
    b.onclick = ev => { ev.stopPropagation(); deleteRuns(runs, ev.currentTarget); };
    return b;
  }
  function tile(r) {
    const kids = [];
    if (r.status === 'done') kids.push(h('div', { class: 'lab-thumb' }, h('img', { src: outUrl(r), alt: '' })));
    const top = [h('b', {}, runLabel(r)), h('span', { class: 'lab-time' }, (r.created_at || '').slice(5, 16).replace('T', ' ')),
      ui.state(T('status.' + r.status), STATUS_TONE[r.status])];
    if ((r.actor || '').indexOf('mcp:') === 0) top.push(h('span', { class: 'lab-mcp' }, T('via_mcp')));
    const info = [h('div', { class: 'lab-trow' }, ...top), subjectLine(r)];
    flagLines(r, info);
    if (r.phase && ACTIVE.has(r.status)) info.push(h('div', { class: 'lab-phase' }, phaseText(r.phase)));
    if (r.error) info.push(h('div', { class: 'lab-err' }, errText(r.error)));
    const acts = [], dls = [];
    if (own(r) && ACTIVE.has(r.status)) { const b = h('button', { class: 'btn sm danger', type: 'button' }, T('stop')); b.onclick = () => stopRun(r.id); acts.push(b); }
    if (r.status === 'done') {
      if (own(r) && r.subject && !r.deleted_at) {
        const ap = h('button', { class: 'btn sm', type: 'button' }, T('append')); ap.onclick = () => applyRuns([r.id], 'append'); acts.push(ap);
        L.meta.actions.filter(a => a.entity === r.subject.entity && (!(a.tools || []).length || a.tools.includes(r.tool))).forEach(a => {
          const b = h('button', { class: 'btn sm', type: 'button' }, t(a.label_key)); b.onclick = () => runAction(r, a); acts.push(b);
        });
        acts.push(replaceBtn(r));
      }
      const base = r.subject ? r.subject.entity + '-' + r.subject.row + '-lab-' + r.id : 'image-lab-' + r.id;
      dls.push(h('a', { class: 'btn sm', href: outUrl(r, 'dl=jpg'), download: base + '.jpg' }, 'JPG'));
      dls.push(h('a', { class: 'btn sm', href: outUrl(r, 'dl=png'), download: base + '.png' }, 'PNG'));
      (r.outputs || []).filter(o => !o.primary).forEach(o => dls.push(h('a', { class: 'btn sm', href: '/api/m/lab/runs/' + r.id + '/out/' + encodeURIComponent(o.name), download: o.name }, o.name)));
    }
    if (own(r) && !ACTIVE.has(r.status)) {
      dls.push(h('span', { class: 'lab-sp' }));
      if (r.deleted_at) { const b = h('button', { class: 'btn sm', type: 'button' }, T('restore')); b.onclick = ev => { ev.stopPropagation(); restoreRuns([r.id]); }; dls.push(b); }
      else dls.push(delBtn([r]));
    }
    if (acts.length) info.push(h('div', { class: 'lab-tacts' }, ...acts));
    if (dls.length) info.push(h('div', { class: 'lab-tacts' }, ...dls));
    kids.push(h('div', { class: 'lab-tinfo' }, ...info));
    const el = h('div', { class: 'lab-tile ' + r.status + (L.selected === r.id ? ' sel' : '') + (r.readonly ? ' ro' : '') + (r.deleted_at ? ' gone' : ''),
      'data-q': qPay({ k: 'token', t: '@' + r.app + '/lab_run:' + r.id }) }, ...kids);
    if (r.status === 'done') el.onclick = () => { L.selected = r.id; L.peek = null; paintStage(); paintHistory(); syncAddr(); };
    return el;
  }
  /** One card per multi-image run: a thumb per picture (click = inspect, ✓/✕ = in/out of the apply). */
  function groupTile(runs) {
    runs = runs.slice().sort((a, b) => a.id - b.id);
    const r0 = runs[0], mine = own(r0);
    const done = runs.filter(r => r.status === 'done'), active = runs.filter(r => ACTIVE.has(r.status));
    const picked = done.filter(r => !L.excluded.has(r.id));
    const stat = active.length ? 'running' : done.length ? 'done' : runs.some(r => r.status === 'error') ? 'error' : 'cancelled';
    const top = [h('b', {}, runLabel(r0) + ' · ' + T('n_images', { n: runs.length })), h('span', { class: 'lab-time' }, (r0.created_at || '').slice(5, 16).replace('T', ' ')),
      ui.state(T('n_done', { done: done.length, n: runs.length }), STATUS_TONE[stat])];
    if ((r0.actor || '').indexOf('mcp:') === 0) top.push(h('span', { class: 'lab-mcp' }, T('via_mcp')));
    const kids = [h('div', { class: 'lab-trow' }, ...top), subjectLine(r0)];
    flagLines(r0, kids);
    const run1 = active.find(r => r.status === 'running') || active[0];
    if (run1 && run1.phase) kids.push(h('div', { class: 'lab-phase' }, T('image_n', { n: runs.indexOf(run1) + 1 }) + ': ' + phaseText(run1.phase)));
    kids.push(h('div', { class: 'lab-gthumbs' }, ...runs.map((r, k) => {
      const nr = T('image_n', { n: (Number.isInteger(r.image_pos) ? r.image_pos : k) + 1 });
      if (r.status !== 'done') {
        return h('div', { class: 'lab-gthumb wait' + (r.status === 'error' ? ' err' : ''), title: nr + ' · ' + T('status.' + r.status) + (r.error ? ': ' + errText(r.error) : '') },
          r.status === 'error' ? T('status.error') : r.status === 'cancelled' ? '–' : '…');
      }
      const out = L.excluded.has(r.id);
      const kidsT = [h('img', { src: outUrl(r), alt: '' })];
      if (mine) {
        const pick = h('button', { class: 'lab-gpick', type: 'button', title: T(out ? 'excluded_tip' : 'included_tip') }, out ? '✕' : '✓');
        pick.onclick = ev => { ev.stopPropagation(); if (out) L.excluded.delete(r.id); else L.excluded.add(r.id); paintHistory(); };
        kidsT.push(pick);
      }
      const th = h('div', { class: 'lab-gthumb' + (L.selected === r.id ? ' sel' : '') + (out ? ' out' : ''), title: nr + ' · #' + r.id }, ...kidsT);
      th.onclick = ev => { ev.stopPropagation(); L.selected = r.id; L.peek = null; paintStage(); paintHistory(); syncAddr(); };
      return th;
    })));
    const errs = runs.filter(r => r.error);
    if (errs.length) kids.push(h('div', { class: 'lab-err' }, errs.map(r => '#' + r.id + ': ' + errText(r.error)).join(' · ')));
    const acts = [];
    if (mine && active.length) { const b = h('button', { class: 'btn sm danger', type: 'button' }, T('stop_all')); b.onclick = async () => { for (const r of active) await stopRun(r.id); }; acts.push(b); }
    if (mine && done.length && r0.subject && !r0.deleted_at) {
      const ids = picked.map(r => r.id);
      const ap = h('button', { class: 'btn sm', type: 'button', disabled: !ids.length }, T('append_n', { n: ids.length })); ap.onclick = () => applyRuns(ids, 'append');
      const rp = h('button', { class: 'btn sm primary', type: 'button', disabled: !ids.length, title: T('replace_many_title') }, T('replace_n', { n: ids.length }));
      rp.onclick = ev => { ev.stopPropagation(); applyRuns(ids, 'replace'); };
      acts.push(ap, rp);
    }
    if (acts.length) kids.push(h('div', { class: 'lab-tacts' }, ...acts));
    if (mine && !active.length) kids.push(h('div', { class: 'lab-tacts' }, h('span', { class: 'lab-sp' }), r0.deleted_at ? (() => { const b = h('button', { class: 'btn sm', type: 'button' }, T('restore')); b.onclick = () => restoreRuns(runs.map(r => r.id)); return b; })() : delBtn(runs)));
    return h('div', { class: 'lab-tile lab-gtile ' + stat + (runs.some(r => r.id === L.selected) ? ' sel' : '') + (r0.readonly ? ' ro' : '') }, ...kids);
  }
  /** History in display order: single runs and group cards (a group sits where its newest member is). */
  function historyItems() {
    const all = runsSorted().filter(matches);
    const groups = {};
    all.forEach(r => { if (r.group) (groups[r.group] = groups[r.group] || []).push(r); });
    const seen = new Set(), items = [];
    all.forEach(r => {
      if (!r.group || groups[r.group].length < 2) { items.push([r]); return; }
      if (seen.has(r.group)) return;
      seen.add(r.group); items.push(groups[r.group].slice().sort((a, b) => a.id - b.id));
    });
    return items;
  }
  function paintHistory() {
    if (!L.built) return;
    D.scopeSel.value = L.ws.scope; D.appsSel.value = L.ws.apps;
    const items = historyItems();
    D.queue.replaceChildren(...(items.length ? items.map(g => g.length > 1 ? groupTile(g) : tile(g[0])) : [ui.empty(T(L.ws.scope === 'subject' && cur() ? 'hist_empty_subject' : 'hist_empty'))]));
    paintGo();
  }

  // ── engine pill ──────────────────────────────────────────────────────────────────────────────
  function paintStatus() {
    const s = L.status;
    D.pill.classList.remove('off', 'on', 'busy');
    if (!s) return;
    if (s.unreachable) { D.pill.textContent = T('err.engine_unreachable'); D.pill.classList.add('off'); }
    else {
      let txt = T('engine_state.' + (s.engine && s.engine.state || 'stopped'));
      if (s.running || s.pending) txt += ' · ' + T('pill_runs', { running: s.running, pending: s.pending });
      if (s.phase) txt += ' · ' + phaseText(s.phase);
      if (s.cooldown_s_left) txt += ' · ' + T('phase.cooldown', { s_left: s.cooldown_s_left });
      D.pill.textContent = txt;
      D.pill.classList.add(s.running ? 'busy' : 'on');
    }
    const rows = [];
    if (s.mem) {
      rows.push([T('mem_free'), gib(s.mem.available_mib) + ' / ' + gib(s.mem.total_mib)]);
      (s.mem.top || []).forEach(c => rows.push([c.unit, gib(c.mib) + (c.swap_mib ? ' (+' + gib(c.swap_mib) + ' swap)' : '')]));
    }
    if (s.last_abort) rows.push([T('last_abort'), errText(s.last_abort)]);
    D.pill.__tip = { kind: 'object', head: 'Image Lab', body: T('keys_hint', { prev: K('lab.prev'), next: K('lab.next'), flip: K('lab.flip'), all: K('lab.select_all') }),
      sections: rows.length ? [{ head: T('engine'), rows }] : [] };
  }

  // ── polling: runs + status; badge + notification on finish ───────────────────────────────────
  const stamp = r => [r.created_at, r.finished_at].filter(Boolean).sort().pop() || '';
  function listQuery(extra) {
    const q = new URLSearchParams({ limit: '100' });
    const c = cur();
    if (L.ws.scope === 'subject' && c && c.k === 'row') { q.set('entity', c.entity); q.set('row', c.row); }
    if (L.ws.apps === 'all') q.set('all_apps', 'true');
    if (D.trashBox && D.trashBox.checked) q.set('deleted', 'true');
    Object.entries(extra || {}).forEach(([k, v]) => q.set(k, v));
    return '/runs?' + q.toString();
  }
  /** Does a run belong in the history under the current filters? */
  function matches(r) {
    const c = cur();
    if (L.ws.apps !== 'all' && r.readonly) return false;
    if (r.deleted_at && !(D.trashBox && D.trashBox.checked)) return false;
    if (L.ws.scope !== 'subject' || !c) return true;
    return c.k === 'row' ? !!r.subject && r.subject.entity === c.entity && r.subject.row === c.row : !r.subject && r.source_sha === c.sha;
  }
  function merge(runs) {
    runs.forEach(r => { L.runs.set(r.id, r); const s = stamp(r); if (s > (L.since || '')) L.since = s; });
  }
  /** Own runs that were active and are finished now: notify, count while away. */
  function noticeFinished(ownActiveNow, ended) {
    [...L.active].filter(id => !ownActiveNow.has(id)).forEach(id => {
      const r = ended.get(id) || L.runs.get(id);
      if (!r || !(r.status === 'done' || r.status === 'error')) return;
      const okRun = r.status === 'done';
      if (!L.visible) { L.unseen++; if (!okRun) L.unseenBad = true; }
      sysNotify(T(okRun ? 'notify_done' : 'notify_error'), (r.subject ? r.subject.label : T('upload_subject')) + ' · ' + runLabel(r) + ' #' + r.id);
      if (okRun && L.visible && matches(r) && !shownRun()) L.selected = r.id;
    });
    L.active = ownActiveNow;
    paintBadge();
  }
  async function reloadRuns() {
    if (!L.built) return;
    try {
      const d = await lj(listQuery());
      L.runs = new Map(); L.since = null;
      merge(d.runs || []);
      const sel = L.selected;
      if (sel != null && !L.runs.has(sel)) { try { L.runs.set(sel, await lj('/runs/' + sel)); } catch (e) { L.selected = null; } }
    } catch (e) { if (L.visible) say(e.message, 'err'); }
    paintHistory(); paintStage();
  }
  /** One poll: what changed since the last one + every active run (phases change without a timestamp). */
  async function tick() {
    if (L.busy) return;
    L.busy = true;
    try {
      const [chg, act] = await Promise.all([
        lj(L.since ? listQuery({ since: L.since }) : listQuery()),
        lj('/runs?limit=100&status=running'),
      ]);
      const pend = await lj('/runs?limit=100&status=pending');
      merge(chg.runs || []);
      const ownActive = new Set(), ended = new Map();
      (act.runs || []).concat(pend.runs || []).forEach(r => { ownActive.add(r.id); if (L.runs.has(r.id) || matches(r)) L.runs.set(r.id, r); });
      // an active run that left both lists: fetch it once to learn how it ended
      for (const id of L.active) {
        if (ownActive.has(id)) continue;
        try { const r = await lj('/runs/' + id); ended.set(id, r); if (L.runs.has(id) || matches(r)) L.runs.set(id, r); } catch (e) { /* deleted */ }
      }
      noticeFinished(ownActive, ended);
      if (L.visible) {
        try { L.status = await lj('/status'); } catch (e) { L.status = { unreachable: true }; }
        paintStatus(); paintHistory();
        if (L.selected != null && L.painted !== L.selected && shownRun()) paintStage();
      }
    } catch (e) {
      if (L.visible) { L.status = { unreachable: e.code === 'engine_unreachable' }; paintStatus(); }
    } finally { L.busy = false; schedule(); }
  }
  async function refresh() {
    for (let i = 0; i < 20 && L.busy; i++) await new Promise(r => setTimeout(r, 100));
    await tick();
    paintStage(); paintHistory();
  }
  /** Next poll: 3 s while the page shows an active run, 10 s while away with an active run, none otherwise. */
  function schedule() {
    clearTimeout(L.timer);
    if (!L.active.size && !L.visible) return;
    L.timer = setTimeout(tick, L.visible ? (L.active.size ? 3000 : 10000) : 10000);
  }
  /** The count badge on the `lab` door (the nav is rebuilt on every navigation, so it is re-stamped). */
  function paintBadge() {
    document.querySelectorAll('[data-door="lab"]').forEach(door => {
      let b = door.querySelector('.lab-navbadge');
      if (!L.unseen) { if (b) b.remove(); return; }
      if (!b) { b = h('span', { class: 'lab-navbadge' }); door.appendChild(b); }
      b.textContent = String(L.unseen);
      b.dataset.tint = L.unseenBad ? 'bad' : '';
    });
  }
  function watchNav() {
    const side = $('#side');
    if (!side) return;
    new MutationObserver(() => { if (L.unseen && !side.querySelector('.lab-navbadge')) paintBadge(); }).observe(side, { childList: true, subtree: true });
  }

  // ── keys ─────────────────────────────────────────────────────────────────────────────────────
  /** The source picture a run was made from → selects it, or false. */
  function showSourceOf(run) {
    const c = cur(), s = curSubj();
    if (s && run.subject && c.entity === run.subject.entity && c.row === run.subject.row) {
      const im = s.images.find(x => x.sha === run.source_sha) || s.images[run.image_pos];
      if (im) { L.ws.multi = []; L.ws.img = im.pos; return true; }
    }
    const up = L.ws.tray.find(x => x.k === 'up' && x.sha === run.source_sha);
    if (up) { L.ws.cur = keyOf(up); L.ws.multi = []; return true; }
    return false;
  }
  /** P: a shown result → its original; P again → back to that result; nothing shown → the newest result. */
  function togglePeek() {
    const doneId = id => { const r = L.runs.get(id); return r && r.status === 'done'; };
    if (L.selected != null) {
      const run = L.runs.get(L.selected);
      if (run && showSourceOf(run)) L.peek = { run: L.selected, key: srcKey() };
      L.selected = null;
    } else if (L.peek && L.peek.key === srcKey() && !L.ws.multi.length && doneId(L.peek.run)) {
      L.selected = L.peek.run; L.peek = null;
    } else {
      const n = historyItems().flat().find(r => r.status === 'done'); if (!n) return;
      L.selected = n.id; L.peek = null;
    }
    paintTray(); paintStage(); paintHistory(); syncAddr();
  }
  /** Arrows: a shown result walks the finished results in history order; a source walks the strip, then the tray. */
  function step(d) {
    if (L.selected != null) {
      const ids = historyItems().flat().filter(r => r.status === 'done').map(r => r.id);
      const k = ids.indexOf(L.selected);
      if (k < 0 || ids[k + d] == null) return;
      L.selected = ids[k + d]; L.box = null; L.peek = null;
      paintStage(); paintHistory(); syncAddr();
      const el = D.queue.querySelector('.lab-gthumb.sel, .lab-tile.sel');
      if (el) el.scrollIntoView({ block: 'nearest' });
      return;
    }
    const s = curSubj();
    if (s && !L.ws.multi.length && s.images[L.ws.img + d]) {
      L.ws.img += d; L.box = null; L.peek = null; saveWs();
      paintStrip(); paintStage(); syncAddr();
      return;
    }
    const k = L.ws.tray.findIndex(it => keyOf(it) === L.ws.cur);
    if (L.ws.tray[k + d]) selectItem(keyOf(L.ws.tray[k + d]), 0);
  }
  /** ⌘A: every picture of the current subject → one multi-image run. */
  function selectAll() {
    const s = curSubj();
    if (!s || s.images.length < 2) return;
    L.ws.multi = s.images.map(im => im.pos);
    L.selected = null; L.box = null; L.peek = null; saveWs();
    paintStrip(); paintStage(); paintHistory();
  }

  // ── page lifecycle ───────────────────────────────────────────────────────────────────────────
  let booted = null;   // the boot, once the page first opened — a second show() awaits the same one
  async function boot() {
    await restoreWs();
    build();
    const [meta, eng] = await Promise.all([lj('/meta').catch(() => null), lj('/engines').catch(e => { say(e.message, 'err'); return null; })]);
    if (meta) L.meta = meta;
    if (eng) { L.tools = eng.tools || []; L.engines = eng.engines || []; }
    D.pickSel.replaceChildren(...L.meta.entities.map(e => h('option', { value: e.key }, e.label)));
    D.picker.hidden = !L.meta.entities.length;
    await Promise.all(L.ws.tray.filter(it => it.k === 'row').map(it => loadSubject(it).catch(() => { it.gone = true; })));
    L.ws.tray = L.ws.tray.filter(it => !it.gone);
    if (!cur() && L.ws.tray.length) L.ws.cur = keyOf(L.ws.tray[0]);
    new MutationObserver(() => { if (L.visible && !L.root.isConnected) leave(); }).observe($('#view'), { childList: true });
    document.addEventListener('ui:undone', ev => {
      const ents = (ev.detail && ev.detail.entities) || [];
      L.ws.tray.filter(it => it.k === 'row' && ents.includes(it.entity)).forEach(it => refreshSubject(it.entity, it.row));
    });
    watchNav();
  }
  function leave() {
    L.visible = false;
    schedule();
  }
  async function showLabPage() {
    if (S.detail || $('#detail').classList.contains('open')) hideDetail();
    S.review = true; S.page = 'lab'; S.start = false; S.doc = null; renderSide();
    const hash = location.hash;
    if (!/^#lab(&|$)/.test(hash)) pageHash('#lab');
    pageTitle('lab'); $('#title').title = ''; $('#tabs').innerHTML = ''; $('#selbar').classList.remove('on'); $('#gear').hidden = true;
    if (!booted) { $('#view').replaceChildren(waitBox()); booted = boot(); }
    await booted;
    if (!onLabPage()) return;   // the user left while the page booted
    $('#bar').replaceChildren(D.back, D.pill);
    $('#view').replaceChildren(L.root);
    L.visible = true;
    L.unseen = 0; L.unseenBad = false; paintBadge();
    await readAddr(hash);
    paintTabs(); paintForm(); paintTray(); paintStage();
    await reloadRuns();
    syncAddr();
    tick();
  }
  ui.pages.lab = { title: 'Image Lab', icon: '🎨', show: showLabPage, addr: () => labAddr() };
  // another lab address while the page shows (typed, pasted, a row action) → apply it; the kernel only calls
  // show() when the page itself changes
  addEventListener('hashchange', () => {
    if (!L.visible || !onLabPage() || !/^#lab(&|$)/.test(location.hash) || /(^#|&)row=/.test(location.hash)) return;
    if (location.hash !== labAddr()) readAddr(location.hash).then(() => { paintTray(); paintStage(); paintHistory(); syncAddr(); });
  });
  // after a reload: learn whether runs of this app are still going (badge + notification while away)
  setTimeout(() => {
    if (L.visible || booted || !(M && M.me)) return;
    lj('/runs?limit=100&status=running').then(a => lj('/runs?limit=100&status=pending').then(p => {
      (a.runs || []).concat(p.runs || []).forEach(r => { L.runs.set(r.id, r); L.active.add(r.id); });
      schedule();
    })).catch(() => {});
  }, 3000);

  /** Row actions (every entity with images): open the page on that row; a selection fills the tray. */
  function openRows(entity, ids, image) {
    if (!ids.length) return;
    const go = () => openIn('#lab&s=' + entity + ':' + ids[0] + (Number.isInteger(image) && image > 0 ? '&img=' + image : ''), 'here');
    if (ids.length === 1) { go(); return; }
    ids.slice(1).forEach(id => { if (!L.ws.tray.some(x => x.k === 'row' && x.entity === entity && x.row === id)) L.ws.tray.push({ k: 'row', entity, row: id, label: entity + ' #' + id }); });
    saveWs();
    if (booted) Promise.all(L.ws.tray.filter(it => it.k === 'row' && !L.subj[keyOf(it)]).map(it => loadSubject(it).catch(() => {}))).then(() => paintTray());
    go();
  }
  ui.registerModule({
    id: 'lab',
    actions: {
      lab: c => { if (c && c.ids && c.ids.length) openRows(c.entity, [c.ids[0]], c.image); },
      'lab-set': c => { const ids = (c && c.ids) || []; openRows(c.entity, Array.from(ids), 0); },
    },
  });
}());
