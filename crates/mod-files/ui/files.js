/* TriebWerk Files page (crate mod-files, ADR 0024) — a page in the kernel shell at #files&r=<root>&p=<path>.
   A lazy folder tree (one level per request) on the left, a folder or viewer pane on the right. Markdown, CSV and
   code arrive as server-rendered HTML (/api/m/files/file); this file frames it, adds copy/zoom/reload controls and
   the source editor (ADR 0039; a markdown file opens in the kernel note editor, ADR 0065). Wiki-links are plain `#files&…` hrefs, so a click changes the hash and the
   hashchange listener below opens the target (Back/Forward and reload land on the same file). No inline handlers,
   no <script> (CSP script-src 'self'). */
(function () {
  'use strict';
  ui.pages.files = { title: 'Files', icon: '📁', show: showFiles };

  /* The editor's keys (editKeys below and the note editor's keymap) stay the editor's own element listeners; these
     display-only entries list them under the page in the `?` sheet and the Keyboard tab (ADR 0068), never remappable. */
  ui.keys.register({ id: 'files.edit_save', combo: 'mod+s', title: 'Save the file (editor)', scope: 'page:files', fixed: true, why: 'keys.why.note' });
  ui.keys.register({ id: 'files.edit_done', combo: ['shift+Enter', 'mod+Enter'], title: 'Save and close the editor', scope: 'page:files', fixed: true, why: 'keys.why.note' });
  ui.keys.register({ id: 'files.edit_close', combo: 'Escape', title: 'Close the editor', scope: 'page:files', fixed: true, why: 'keys.why.note' });

  /* ⌘E (kernel binding edit.toggle, tower-web app.js): the open file's read view ↔ source editor. Toggling out
     saves unsaved text first — the ⌘Enter confirm chord and the record note's autosave contract, not a discard
     (Philip 2026-12-23); Esc and Cancel stay the explicit discard. False when Files is not the surface or the
     open file is not editable here, so the keypress stays unclaimed. */
  ui.registerModule({
    id: 'files',
    editToggle() {
      if (S.page !== 'files' || !S.review || !F.main?.isConnected) return false;
      if (F.edit) { saveEdit(false); if (!dirty()) leaveEdit(); return true; }
      const root = F.roots?.find(x => x.key === F.info?.root);
      if (F.info && root?.writable && EDITABLE.has(F.info.kind)) { startEdit(); return true; }
      return false;
    },
  });

  const F = {
    roots: null,        // [{key,label,obsidian,writable,abs}]
    home: null,         // {r, p} of TW_FILES_HOME: the file a bare #files opens (null = first root)
    root: null,         // current root key
    open: new Set(),    // expanded dirs of the current root ('' = root)
    kids: new Map(),    // dir → entries (cache for this page visit)
    file: null,         // current file path (null while a folder is shown)
    folder: null,       // current folder path (null while a file is shown)
    info: null,         // /file payload of the open file — its `kind` decides whether Edit is offered
    edit: null,         // the open editor (see renderEditor), null while the read-only view shows (ADR 0039)
    sel: null,          // selected tree path (keyboard)
    h: '',              // current heading anchor (for the hashchange duplicate check)
    l: 0,               // current line anchor (content search hit)
    seq: 0,             // request sequence for the viewer (drop stale answers)
    sort: 'newest',     // tree/folder sort preference (localStorage)
    bm: null,           // /bookmarks payload {enabled, items:[{root,path,title,dir,added,missing}]}; null/!enabled = no stars
    bmOpen: null,       // Bookmarks section expanded? (localStorage; null = open while it has entries)
    list: null, main: null, search: null, mode: 'name', modeBox: null, rootSel: null, bmBox: null,
  };
  const EDITABLE = new Set(['markdown', 'code', 'text', 'csv', 'canvas']);   // /source answers for exactly these /file kinds
  const SORTS = [['newest', 'Newest first'], ['name', 'Name A–Z'], ['modified', 'Modified'], ['size', 'Size']];
  const SORT_KEY = 'ui-files-sort';
  const BM_KEY = 'ui-files-bm-open';
  const MOBILE = '(hover: none), (pointer: coarse), (max-width: 820px)';
  const q = (o) => Object.entries(o).map(([k, v]) => `${k}=${encodeURIComponent(v ?? '')}`).join('&');
  const enc = s => encodeURIComponent(s).replace(/%2F/g, '/');
  const addr = (r, p, hd, ln) => `#files&r=${encodeURIComponent(r)}${p ? '&p=' + enc(p) : ''}${hd ? '&h=' + encodeURIComponent(hd) : ''}${ln ? '&l=' + encodeURIComponent(ln) : ''}`;
  const parent = p => p.includes('/') ? p.slice(0, p.lastIndexOf('/')) : '';
  const splitPath = p => { const i = p.lastIndexOf('/'); return i < 0 ? { dir: '', name: p } : { dir: p.slice(0, i), name: p.slice(i + 1) }; };
  const fmtSize = n => n == null ? '' : n < 1024 ? `${n} B` : n < 1048576 ? `${(n / 1024).toFixed(1)} KB` : `${(n / 1048576).toFixed(1)} MB`;
  const fmtTime = s => s ? new Date(s * 1000).toLocaleString('en-GB', { dateStyle: 'medium', timeStyle: 'short' }) : '';
  const extOf = name => { const i = name.lastIndexOf('.'); return i <= 0 || i === name.length - 1 ? '' : name.slice(i + 1).toLowerCase(); };
  const badgeFor = name => {
    const ext = extOf(name);
    if (!ext) return 'TXT';
    if (ext === 'md' || ext === 'markdown') return 'MD';
    if (ext === 'csv') return 'CSV';
    if (ext === 'tsv') return 'TSV';
    if (ext === 'canvas') return 'CANV';
    if (/^(png|jpe?g|gif|webp|avif|bmp|ico|svg)$/.test(ext)) return 'IMG';
    if (ext === 'pdf') return 'PDF';
    return ext.toUpperCase().slice(0, 4);
  };
  const entryBadge = e => e.dir ? 'DIR' : badgeFor(e.name);
  const qIcon = (name, ent) => ent?.dir ? 'DIR' : badgeFor(ent?.name || name);
  /* plain fetch for reads: a 404 is an answer here ("not viewable"), not an error toast */
  const get = (path, o) => fetch(`/api/m/files/${path}?${q(o)}`).then(r => r.ok ? r.json() : r.status === 401 ? api('/api/meta') : null).catch(() => null);
  /* plain fetch for the write too: a 409 carries the sha the conflict bar needs, which kernel api() would only
     bury in a thrown Error. `x-csrf` is the header auth_mw demands on every non-GET (tower-web ADR 0007). */
  const putJson = (o, body) => fetch(`/api/m/files/file?${q(o)}`, {
    method: 'PUT',
    headers: { 'content-type': 'application/json', 'x-csrf': M?.csrf || '' },
    body: JSON.stringify(body),
  }).then(async r => ({ status: r.status, body: await r.json().catch(() => ({})) })).catch(() => ({ status: 0, body: {} }));

  /** The syntax-theme classes (generated server-side, `@layer modules`); the page's own rules are in /modules.css. */
  function css() {
    if (!document.getElementById('fv-style')) document.head.append(h('link', { id: 'fv-style', rel: 'stylesheet', href: '/api/m/files/style.css' }));
  }

  function hashArgs() {
    const v = new URLSearchParams(location.hash.slice(1));
    const abs = v.get('a');
    if (abs) return fromAbs(abs);
    const ln = parseInt(v.get('l') || '0', 10);
    return { r: v.get('r'), p: v.get('p') || '', h: v.get('h') || '', l: Number.isFinite(ln) && ln > 0 ? ln : 0 };
  }

  /** `#files&a=<absolute path>` (a terminal link via tw-desktop's triebwerk://open): the deepest root holding the
   *  path. Under no root → `r: null`, which opens the home file like a bare #files. */
  function fromAbs(abs) {
    const root = (F.roots || []).filter(x => abs.startsWith(x.abs + '/')).sort((x, y) => y.abs.length - x.abs.length)[0];
    return { r: root ? root.key : null, p: root ? abs.slice(root.abs.length + 1) : '', h: '', l: 0 };
  }

  async function showFiles() {
    // read the address before anything rewrites it: the roots fetch below yields, and a wiki-link click would
    // otherwise land on the root's start folder instead of the linked file
    const a = hashArgs();
    if (S.detail || $('#detail').classList.contains('open')) hideDetail();   // the record's entry stays: Back returns to it
    S.review = true; S.page = 'files'; S.start = false; S.doc = null; renderSide();
    css();
    pageTitle('files'); $('#tabs').innerHTML = ''; $('#bar').innerHTML = ''; $('#selbar').classList.remove('on'); $('#gear').hidden = true;
    const v = $('#view'); v.innerHTML = ''; v.append(waitBox());
    F.edit = null; F.file = null; F.folder = null; F.info = null;   // a page (re)show replaces the pane
    const [rv, bm] = await Promise.all([F.roots ? null : get('roots', {}), get('bookmarks', {})]);
    if (!F.roots) { F.roots = rv?.roots || []; F.home = rv?.home || null; }
    F.bm = bm;
    if (F.bmOpen === null) { const o = localStorage.getItem(BM_KEY); F.bmOpen = o === null ? null : o === '1'; }
    v.innerHTML = '';
    if (!F.roots.length) { v.append(h('div', { class: 'fv-note' }, 'No roots configured (TW_FILES_ROOTS).')); return; }
    // a bare #files (nav click, first open, reload of that address) opens the home file, not an empty pane
    if (!a.r && F.home && F.roots.some(r => r.key === F.home.r)) { a.r = F.home.r; a.p = F.home.p; a.h = ''; a.l = 0; }
    if (!a.r || !F.roots.some(r => r.key === a.r)) a.r = F.root && F.roots.some(r => r.key === F.root) ? F.root : F.roots[0].key;
    const hsh = addr(a.r, a.p, a.h, a.l);
    if (location.hash !== hsh) pageHash(hsh);
    frame(v);
    await go(a.r, a.p, a.h, a.l);
  }

  function frame(v) {
    const sel = h('select', { title: 'Root', 'aria-label': 'Root', onchange: async e => {
      const to = e.target.value;
      if (await guardLeave(`Switching to root "${to}"`)) location.hash = addr(to, '');
      else e.target.value = F.root;
    } },
      ...F.roots.map(r => h('option', { value: r.key, title: r.label }, `${r.key} — ${r.label}`)));
    F.rootSel = sel;
    const homeBtn = F.home ? h('button', { type: 'button', class: 'btn sm', title: `Open the home file (${F.home.p})`, onclick: () => { location.hash = addr(F.home.r, F.home.p); } }, 'Home') : null;
    const refreshBtn = h('button', { type: 'button', class: 'btn sm', title: 'Reload the folder tree', 'aria-label': 'Reload folder tree', onclick: () => refreshTree() }, '↻');
    F.mode = 'name';
    F.search = h('input', { type: 'search', class: 'fv-search', placeholder: 'Filter file names…', title: 'Filter file names in this root (Enter: content search)', oninput: onSearch, onkeydown: searchKeys });
    F.modeBox = h('input', { type: 'checkbox', onchange: e => setMode(e.target.checked ? 'text' : 'name') });
    F.modeBox.checked = false;
    const modeBtn = h('label', { class: 'fv-mode', title: 'Search inside file contents (full text)' }, F.modeBox, h('span', {}, 'Search contents'));
    const sortSel = h('select', { class: 'fv-sort', title: 'Sort folders and files', 'aria-label': 'Sort folders and files', onchange: e => {
      F.sort = e.target.value;
      localStorage.setItem(SORT_KEY, F.sort);
      renderTree();
      if (F.file === null && F.folder != null) showFolder(F.root, F.folder);
    } }, ...SORTS.map(([value, label]) => h('option', { value }, label)));
    if (!SORTS.some(([value]) => value === F.sort)) F.sort = 'newest';
    sortSel.value = F.sort;
    F.list = h('div', { class: 'fv-list', tabindex: '0', role: 'tree', 'aria-label': 'Folders and files' });
    F.tc = ui.cursor.attach(F.list, treeCursor());
    F.bmBox = h('div', { class: 'fv-bms', hidden: true, 'aria-label': 'Bookmarks' });
    F.main = h('div', { class: 'fv-main' });
    v.append(h('div', { class: 'fv' },
      h('div', { class: 'fv-tree' },
        h('div', { class: 'fv-tools' },
          h('div', { class: 'fv-rootrow' }, sel, homeBtn, refreshBtn),
          F.search,
          h('div', { class: 'fv-toolrow' }, modeBtn, sortSel)),
        F.bmBox,
        F.list),
      F.main));
    renderBookmarks();
  }

  // ── bookmarks (TW_FILES_BOOKMARKS; off = no section, no stars) ─────────────────────────────────
  const bmOn = () => !!F.bm?.enabled;
  const isBm = (r, p) => !!F.bm?.items?.some(b => b.root === r && b.path === p);

  /** The Bookmarks section above the tree: starred files and folders of every root, in the order they were
   *  added (Obsidian's order for imported ones). A click opens the target like a wiki-link (the hashchange
   *  listener switches root and expands the ancestors); a missing target is dimmed and only offers ✕. */
  function renderBookmarks() {
    if (!F.bmBox) return;
    if (!bmOn()) { F.bmBox.hidden = true; F.bmBox.replaceChildren(); return; }
    const items = F.bm.items || [];
    const open = F.bmOpen ?? items.length > 0;
    const head = h('div', { class: 'fv-bmhead' },
      h('button', {
        type: 'button', class: 'fv-bmtoggle', 'aria-expanded': open ? 'true' : 'false',
        title: open ? 'Collapse the bookmarks' : 'Expand the bookmarks',
        onclick: () => { F.bmOpen = !open; localStorage.setItem(BM_KEY, F.bmOpen ? '1' : '0'); renderBookmarks(); },
      }, h('span', { class: 'fv-twisty' }, open ? '▾' : '▸'), h('span', {}, 'Bookmarks'), h('span', { class: 'fv-bmcount' }, String(items.length))),
      F.roots.some(r => r.obsidian) ? h('button', {
        type: 'button', class: 'btn sm', onclick: importBm,
        title: "Import Obsidian's file and folder bookmarks (.obsidian/bookmarks.json) — run it again any time, nothing is added twice",
      }, 'Import') : null);
    const rows = !open ? [] : items.length ? items.map(bmRow) : [h('div', { class: 'fv-empty' }, 'Star a file or folder (☆) to pin it here.')];
    F.bmBox.hidden = false;
    F.bmBox.replaceChildren(head, ...rows);
  }

  function bmRow(b) {
    const name = b.title || b.path.slice(b.path.lastIndexOf('/') + 1) || b.root;
    const where = `${b.root}:${b.path}`;
    return h('div', {
      class: `fv-row fv-bm${b.missing ? ' fv-missing' : ''}`,
      'data-q': b.missing ? null : qPath(b.path, 0, { dir: b.dir, name: b.path.slice(b.path.lastIndexOf('/') + 1) }, b.root),
      title: b.missing ? `${where} · missing — gone, renamed or not viewable here` : `${where}${b.dir ? ' · folder' : ''}`,
      onclick: b.missing ? null : () => { location.hash = addr(b.root, b.path); },
    },
      h('span', { class: 'fv-badge' }, b.dir ? 'DIR' : badgeFor(b.path)),
      h('span', { class: 'nm' }, name),
      F.roots.length > 1 ? h('span', { class: 'fv-bmroot' }, b.root) : null,
      h('button', {
        type: 'button', class: 'fv-bmx', title: 'Remove this bookmark', 'aria-label': `Remove the bookmark ${name}`,
        onclick: ev => { ev.stopPropagation(); setBm(b.root, b.path, false); },
      }, '✕'));
  }

  /** A star toggle for root `r`, path `p` — on tree rows (shown on hover, always once starred) and in the file and
   *  folder heads (`lbl` adds the word). Its click is its own: it never also opens the row. */
  function starBtn(r, p, cls, lbl) {
    const b = h('button', {
      type: 'button', class: `fv-star${cls ? ' ' + cls : ''}`, 'data-sr': r, 'data-sp': p, 'data-lbl': lbl ? '1' : null,
      onclick: ev => { ev.preventDefault(); ev.stopPropagation(); setBm(r, p, !isBm(r, p)); },
      ondblclick: ev => ev.stopPropagation(),
    });
    paintStar(b);
    return b;
  }

  function paintStar(b) {
    const on = isBm(b.dataset.sr, b.dataset.sp);
    b.classList.toggle('on', on);
    b.textContent = (on ? '★' : '☆') + (b.dataset.lbl ? (on ? ' Bookmarked' : ' Bookmark') : '');
    b.title = on ? 'Remove from the bookmarks' : 'Bookmark — pin it above the tree';
    b.setAttribute('aria-pressed', on ? 'true' : 'false');
    b.setAttribute('aria-label', b.title);
  }

  function bmRepaint() {
    renderBookmarks();
    document.querySelectorAll('.fv .fv-star').forEach(paintStar);
  }

  async function setBm(r, p, on) {
    try {
      F.bm = on ? await api('/api/m/files/bookmarks', { body: { root: r, path: p } })
        : await api(`/api/m/files/bookmarks?${q({ root: r, path: p })}`, { method: 'DELETE' });
    } catch (e) { toast(e.status === 404 ? 'Not bookmarked — the file is gone or not viewable here' : e.message); return; }
    bmRepaint();
  }

  async function importBm(ev) {
    ev.currentTarget.disabled = true;
    try {
      const r = await api('/api/m/files/bookmarks/import', { method: 'POST' });
      F.bm = { enabled: r.enabled, items: r.items };
      toast(r.added ? `${r.added} bookmark${r.added === 1 ? '' : 's'} imported from Obsidian` : 'No new bookmarks in Obsidian');
    } catch (e) { toast(e.message); }
    bmRepaint();
  }

  /** Sort one folder level: directories first, then by the chosen preference (name/number-aware tie break). */
  function sortEntries(list) {
    const mode = F.sort;
    const byName = (a, b) => a.name.localeCompare(b.name, undefined, { numeric: true, sensitivity: 'base' });
    return [...list].sort((a, b) => {
      const d = (b.dir ? 1 : 0) - (a.dir ? 1 : 0);
      if (d) return d;
      if (mode === 'name') return byName(a, b);
      if (mode === 'modified') return ((b.mtime || 0) - (a.mtime || 0)) || byName(a, b);
      if (mode === 'size') return ((b.size || 0) - (a.size || 0)) || byName(a, b);
      return ((b.created || b.mtime || 0) - (a.created || a.mtime || 0)) || byName(a, b);
    });
  }

  /** Open root `r` at path `p`: a file opens in the viewer, a folder in the folder pane (and expands its tree). */
  async function go(r, p, hd, l) {
    p = (p || '').replace(/^\/+|\/+$/g, '');
    if (r !== F.root) {
      F.root = r; F.open = new Set(['']); F.kids = new Map();
      F.file = null; F.folder = null; F.info = null; F.edit = null; F.h = ''; F.l = 0; F.sel = null;
      if (F.search) { clearTimeout(sTimer); sSeq++; F.search.value = ''; setMode('name', false); }
    }
    if (F.rootSel) F.rootSel.value = r;
    // expand every ancestor of the target so the tree shows where we are
    const parts = p ? p.split('/') : [];
    for (let i = 0; i < parts.length; i++) F.open.add(parts.slice(0, i).join('/'));
    await Promise.all([...F.open].map(d => loadDir(d)));
    // the parent listing (loaded above) says whether the target is a folder
    const ent = p ? (F.kids.get(parent(p))?.entries || []).find(e => e.path === p) : null;
    if (p === '' || ent?.dir) {
      if (p) { F.open.add(p); await loadDir(p); }
      F.sel = p || null;
      renderTree();
      await showFolder(r, p);
      return;
    }
    F.sel = p || null;
    renderTree();
    if (p) await openFile(r, p, hd, l); else await showFolder(r, p);
  }

  async function loadDir(dir, force = false) {
    if (!force && F.kids.has(dir)) return F.kids.get(dir);
    const r = F.root;
    const t = await get('tree', { r, p: dir });
    if (r !== F.root) return null;
    const out = t || { entries: [], more: 0, path: dir };
    F.kids.set(dir, out);
    return out;
  }

  /** Flat list of visible rows (depth-first over expanded dirs). */
  function rows() {
    const out = [];
    const walk = (dir, depth) => {
      const t = F.kids.get(dir); if (!t) return;
      for (const e of sortEntries(t.entries)) {
        out.push({ e, depth });
        if (e.dir && F.open.has(e.path)) walk(e.path, depth + 1);
      }
      if (t.more) out.push({ more: t.more, depth });
    };
    walk('', 0);
    return out;
  }

  /** Pipette (Q) on a tree row / folder row / search hit / the open path: a kernel `link` payload (tower-core
   *  v0.8.27). The clipboard still gets the absolute path on the Tower (`path:line` for a content hit) — paste it
   *  straight into a terminal; a click on a quickbar slot then binds the page address `#files&r=<root>&p=<path>`,
   *  so the slot (or its 1–8 key) reopens that file or folder. Root without `abs` → no payload. */
  function qPath(rel, line, ent, root = F.root) {
    const abs = F.roots.find(r => r.key === root)?.abs; if (!abs) return null;
    const name = rel.slice(rel.lastIndexOf('/') + 1) || root;
    const full = rel ? `${abs}/${rel}` : abs;
    return qPay({ k: 'link', href: addr(root, rel, '', line), t: name, i: qIcon(name, ent), tok: `${full}${line ? ':' + line : ''}` });
  }

  function renderTree() {
    if (!F.list || (F.search?.value || '').trim().length >= 2) return;
    const frag = document.createDocumentFragment();
    const rs = rows();
    if (!rs.length) frag.append(h('div', { class: 'fv-empty' }, 'Empty folder'));
    for (const { e, depth, more } of rs) {
      if (more) { frag.append(h('div', { class: 'fv-more', vars: { '--fv-depth': depth } }, `… ${more} more`)); continue; }
      const isOpen = e.dir && F.open.has(e.path);
      frag.append(h('div', {
        class: `fv-row${e.path === F.sel ? ' sel' : ''}${e.ignored ? ' ign' : ''}`,
        'data-p': e.path, 'data-q': qPath(e.path, 0, e),
        role: 'treeitem', 'aria-level': depth + 1, 'aria-selected': e.path === F.sel ? 'true' : 'false',
        ...(e.dir ? { 'aria-expanded': isOpen ? 'true' : 'false' } : {}),
        vars: { '--fv-depth': depth },
        title: `${e.path}${e.size != null ? ' · ' + fmtSize(e.size) : ''}${e.ignored ? ' · gitignored' : ''}${e.link ? ' · symlink' : ''}${e.dir ? ' · double-click to open folder' : ''}`,
        onclick: ev => { ev.preventDefault(); F.sel = e.path; e.dir ? toggle(e.path) : (location.hash = addr(F.root, e.path)); },
        ondblclick: e.dir ? ev => { ev.preventDefault(); location.hash = addr(F.root, e.path); } : null,
      }, h('span', { class: 'fv-twisty' }, e.dir ? (isOpen ? '▾' : '▸') : ''),
        h('span', { class: 'fv-badge' }, entryBadge(e)),
        h('span', { class: 'nm' }, e.name),
        bmOn() ? starBtn(F.root, e.path) : null));
    }
    F.list.replaceChildren(frag);
    F.list.querySelector('.fv-row.sel')?.scrollIntoView({ block: 'nearest' });
    syncTree();
  }

  async function toggle(p) {
    if (F.open.has(p)) F.open.delete(p); else { F.open.add(p); await loadDir(p); }
    renderTree();
  }

  /* The tree — or, while a search shows, its hit list — is a kernel cursor (ADR 0068, scope `page:files`): ↑/↓ and
     j/k move, Home/End, Enter opens a file or hit and folds a folder, → unfolds (else the next row), ← folds (else
     the parent folder). Ids: '/' + path for a tree row (a path never starts with '/'), 'hit:<n>' for a hit. The
     tree's selection (F.sel, `.sel`) follows the keyboard cursor, not the pointer. */
  const searching = () => (F.search?.value || '').trim().length >= 2;
  const hitEls = () => [...F.list.querySelectorAll('.fv-hit')];
  const rowEl = p => F.list.querySelector(`.fv-row[data-p="${CSS.escape(p)}"]`);
  const entryAt = p => rows().find(x => x.e && x.e.path === p)?.e;
  function treeCursor() {
    return {
      key: 'files:tree', scope: 'page:files', mode: 'index', role: 'tree',
      items: () => searching() ? hitEls().map((_, i) => 'hit:' + i) : rows().filter(x => x.e).map(x => '/' + x.e.path),
      el: id => id.startsWith('hit:') ? hitEls()[+id.slice(4)] || null : rowEl(id.slice(1)),
      hit: n => {
        const r = n.closest?.('.fv-hit, .fv-row[data-p]');
        if (!r || !F.list.contains(r)) return null;
        return { id: r.classList.contains('fv-hit') ? 'hit:' + hitEls().indexOf(r) : '/' + r.dataset.p };
      },
      onMove: (id, col, how) => {
        if (how?.pointer) return;
        if (id.startsWith('hit:')) { hitEls().forEach((x, i) => x.classList.toggle('sel', i === +id.slice(4))); return; }
        if (F.sel === id.slice(1)) return;
        F.sel = id.slice(1);
        for (const r of F.list.querySelectorAll('.fv-row[data-p]')) {
          const on = r.dataset.p === F.sel;
          r.classList.toggle('sel', on);
          r.setAttribute('aria-selected', on ? 'true' : 'false');
        }
      },
      onOpen: id => {
        if (id.startsWith('hit:')) {
          const el = hitEls()[+id.slice(4)]; if (!el) return false;
          location.hash = addr(F.root, el.dataset.p, '', +el.dataset.l || 0);
          return true;
        }
        const e = entryAt(id.slice(1)); if (!e) return false;
        if (e.dir) toggle(e.path); else location.hash = addr(F.root, e.path);
        return true;
      },
      onH: (id, d) => {
        if (id.startsWith('hit:')) return false;
        const e = entryAt(id.slice(1)); if (!e) return false;
        const open = e.dir && F.open.has(e.path);
        if (d > 0) { if (e.dir && !open) toggle(e.path); else F.tc.move(1); }
        else if (open) toggle(e.path);
        else if (parent(e.path) !== '') F.tc.set('/' + parent(e.path));
        return true;
      },
    };
  }
  /** After a tree render: the cursor sits on the selected row (the ring shows only in keyboard mode). */
  function syncTree() {
    const c = F.tc; if (!c) return;
    if (F.sel && c.get()?.id !== '/' + F.sel && rowEl(F.sel)) c.set('/' + F.sel, null, { scroll: false, focus: false });
    else c.apply();
  }

  async function refreshTree() {
    F.open.add('');
    await Promise.all([...F.open].map(d => loadDir(d, true)));
    renderTree();
    if (F.file === null && F.folder != null) await showFolder(F.root, F.folder, true);
  }

  // ── search ────────────────────────────────────────────────────────────────────────────────────
  let sTimer = null, sSeq = 0;
  function setMode(mode, rerun = true) {
    F.mode = mode === 'text' ? 'text' : 'name';
    if (F.modeBox) F.modeBox.checked = F.mode === 'text';
    if (F.search) {
      F.search.placeholder = F.mode === 'text' ? 'Search file contents…' : 'Filter file names…';
      F.search.title = F.mode === 'text' ? 'Full-text search in this root (min. 2 characters)' : 'Filter file names in this root (Enter: content search)';
    }
    if (!rerun) return;
    const val = (F.search?.value || '').trim();
    if (val.length >= 2) runSearch(); else renderTree();
  }
  function onSearch() {
    clearTimeout(sTimer);
    const val = (F.search?.value || '').trim();
    if (val.length < 2) { sSeq++; renderTree(); return; }
    sTimer = setTimeout(runSearch, F.mode === 'text' ? 400 : 150);
  }
  function searchKeys(ev) {
    const val = (F.search?.value || '').trim();
    if (ev.key === 'Enter') {
      ev.preventDefault();
      if (val.length >= 2) {
        if (F.mode !== 'text') setMode('text', false);
        runSearch();
      }
      return;
    }
    if (ev.key === 'Escape') {
      ev.preventDefault();
      clearTimeout(sTimer); sSeq++;
      F.search.value = '';
      setMode('name', false);
      renderTree();
      return;
    }
    if (ev.key === 'ArrowDown') {
      ev.preventDefault();
      F.list.focus();
      F.tc.move(1);
    }
  }
  function highlightMatch(text, qs) {
    const frag = document.createDocumentFragment();
    const hay = text.toLowerCase(), needle = qs.toLowerCase();
    let i = 0;
    if (needle) {
      for (;;) {
        const j = hay.indexOf(needle, i);
        if (j < 0) break;
        if (j > i) frag.append(text.slice(i, j));
        frag.append(h('mark', {}, text.slice(j, j + needle.length)));
        i = j + needle.length;
      }
    }
    if (i < text.length) frag.append(text.slice(i));
    return frag;
  }
  async function runSearch() {
    const qs = (F.search?.value || '').trim();
    if (qs.length < 2) { renderTree(); return; }
    const my = ++sSeq;
    F.list.replaceChildren(h('div', { class: 'fv-empty' }, F.mode === 'text' ? 'Searching contents…' : 'Filtering…'));
    const r = await get('search', { r: F.root, q: qs, mode: F.mode });
    if (my !== sSeq) return;
    const hits = r?.hits || [];
    const frag = document.createDocumentFragment();
    if (!hits.length) frag.append(h('div', { class: 'fv-empty' }, r?.error || 'No matches'));
    hits.forEach((x, i) => {
      const { dir, name } = splitPath(x.path);
      const hp = h('div', { class: 'hp' },
        h('span', { class: 'fv-badge' }, badgeFor(name)),
        dir ? h('span', { class: 'hdir' }, `${dir}/`) : null,
        h('b', { class: 'hname' }, name),
        x.line ? h('span', { class: 'hlno' }, `:${x.line}`) : null);
      frag.append(h('div', {
        class: `fv-hit${i === 0 ? ' sel' : ''}`, 'data-p': x.path, 'data-l': x.line || 0,
        'data-q': qPath(x.path, x.line),
        onclick: () => { location.hash = addr(F.root, x.path, '', x.line || 0); },
      }, hp, x.text ? h('div', { class: 'ht' }, highlightMatch(x.text, qs)) : null));
    });
    if (r?.truncated) frag.append(h('div', { class: 'fv-more' }, 'Showing the first 200 matches — refine the query'));
    F.list.replaceChildren(frag);
    if (hits.length) F.tc.set('hit:0', null, { scroll: false, focus: false }); else F.tc.apply();
  }

  // ── folder view ────────────────────────────────────────────────────────────────────────────────
  async function showFolder(r, dir, force = false) {
    const my = ++F.seq;
    F.file = null; F.folder = dir; F.info = null; F.edit = null; F.h = ''; F.l = 0;
    if (F.search && (F.search.value || '').trim().length >= 2) { clearTimeout(sTimer); sSeq++; F.search.value = ''; setMode('name', false); }
    F.sel = dir || null;
    renderTree();
    const t = await loadDir(dir, force);
    if (my !== F.seq || r !== F.root) return;
    if (force) renderTree();
    renderFolderView(r, dir, sortEntries(t?.entries || []), t?.more || 0);
  }

  function pathCrumb(r, p, isFile) {
    const root = F.roots.find(x => x.key === r);
    const parts = p ? p.split('/') : [];
    const kids = [];
    const sep = () => kids.push(h('span', { class: 'sep' }, '/'));
    if (!parts.length) {
      kids.push(h('b', {}, root?.key || r));
    } else {
      kids.push(h('a', { href: addr(r, ''), title: root?.label || r }, root?.key || r));
      for (let i = 0; i < parts.length; i++) {
        const seg = parts[i];
        const last = i === parts.length - 1;
        sep();
        if (last) kids.push(h('b', {}, seg));
        else kids.push(h('a', { href: addr(r, parts.slice(0, i + 1).join('/')), title: parts.slice(0, i + 1).join('/') }, seg));
      }
    }
    const abs = root ? (p ? `${root.abs}/${p}` : root.abs) : p;
    return h('div', { class: 'fp', title: abs, 'data-q': qPath(p, 0, p ? { dir: !isFile } : { dir: true }) }, ...kids);
  }

  function renderFolderView(r, dir, entries, more) {
    const root = F.roots.find(x => x.key === r);
    const abs = root ? (dir ? `${root.abs}/${dir}` : root.abs) : dir;
    let dirs = 0; for (const e of entries) if (e.dir) dirs++;
    const files = entries.length - dirs;
    const counts = [];
    if (dirs) counts.push(`${dirs} folder${dirs === 1 ? '' : 's'}`);
    if (files) counts.push(`${files} file${files === 1 ? '' : 's'}`);
    if (!entries.length) counts.push('Empty');
    if (more) counts.push(`+${more} more`);
    const head = h('div', { class: 'fv-head' },
      pathCrumb(r, dir, false),
      h('span', { class: 'meta' }, counts.join(' · ')),
      h('button', { type: 'button', class: 'btn sm', title: 'Reload this folder', onclick: () => showFolder(F.root, F.folder, true) }, '↻'),
      bmOn() && dir ? starBtn(r, dir, 'btn sm', true) : null,
      root ? h('button', { type: 'button', class: 'btn sm', title: 'Copy the absolute folder path', onclick: () => copyToClipboard(abs, 'Path copied') }, 'Copy path') : null);
    let content;
    if (!entries.length) {
      content = h('div', { class: 'fv-empty' }, 'This folder is empty.');
    } else {
      const openEntry = e => { location.hash = addr(F.root, e.path); };
      const trs = entries.map(e => h('tr', {
        class: e.ignored ? 'dim' : null, 'data-open': '', 'data-p': e.path, 'data-q': qPath(e.path, 0, e),
        title: `${e.path}${e.size != null ? ' · ' + fmtSize(e.size) : ''}${e.ignored ? ' · gitignored' : ''}${e.link ? ' · symlink' : ''}`,
        onclick: () => openEntry(e),
      },
        h('td', {}, h('div', { class: 'fv-fname' }, h('span', { class: 'fv-badge' }, entryBadge(e)), h('span', {}, e.name))),
        h('td', { class: 'num fv-col-s' }, e.dir ? '—' : fmtSize(e.size)),
        h('td', { class: 'num fv-col-m' }, fmtTime(e.mtime))));
      const tbl = h('table', { class: 'ui-table auto sticky fv-ftable' },
        h('thead', {}, h('tr', {}, h('th', {}, 'Name'), h('th', { class: 'num fv-col-s' }, 'Size'), h('th', { class: 'num fv-col-m' }, 'Modified'))),
        h('tbody', {}, ...trs));
      // the folder table is a kernel cursor too (scope `page:files`): ↑/↓ and j/k move, Enter opens
      const byPath = new Map(entries.map(e => [e.path, e]));
      ui.cursor.attach(tbl, {
        key: `files:folder:${r}:${dir}`, scope: 'page:files', mode: 'index', role: 'grid',
        items: () => entries.map(e => e.path),
        el: p => tbl.querySelector(`tr[data-p="${CSS.escape(p)}"]`),
        hit: n => { const tr = n.closest?.('tr[data-p]'); return tr && tbl.contains(tr) ? { id: tr.dataset.p } : null; },
        scroller: () => F.main,
        insets: () => ({ top: tbl.tHead?.offsetHeight || 0 }),
        onOpen: p => { const e = byPath.get(p); if (!e) return false; openEntry(e); return true; },
      });
      content = [tbl, more ? h('div', { class: 'fv-more' }, `… ${more} more entries in this folder`) : null];
    }
    viewer(h('div', {}, head, h('div', { class: 'fv-body fv-folderbody' }, content)));
    F.main.scrollTop = 0;
  }

  // ── viewer ────────────────────────────────────────────────────────────────────────────────────
  function viewer(node) {
    if (!F.main) return;
    F.main.replaceChildren(node || h('div', { class: 'fv-note' }, 'Pick a file on the left.'));
  }

  async function reloadFile() {
    const f = F.info;
    if (!f) return;
    await openFile(f.root, f.path, F.h, F.l);
  }

  function decorateMarkdown(root) {
    for (const pre of [...root.querySelectorAll('pre.sy-code')]) {
      const wrap = h('div', { class: 'fv-codewrap' });
      const lang = pre.dataset.lang || '';
      const bar = h('div', { class: 'fv-codebar' },
        h('span', { class: 'fv-codelang' }, lang || 'code'),
        h('button', { type: 'button', class: 'btn sm', title: 'Copy this code block', onclick: () => copyToClipboard((pre.textContent || '').replace(/\n$/, ''), 'Code copied') }, 'Copy'));
      pre.replaceWith(wrap);
      wrap.append(bar, pre);
    }
  }

  function hexView(f) {
    if (!f.hex?.length) return null;
    const rows = f.hex.map(r => h('tr', {}, h('td', { class: 'ho' }, r.offset), h('td', { class: 'hb' }, r.bytes), h('td', { class: 'ha' }, r.ascii)));
    const p = ui.panel(f.hex_truncated ? 'First 256 bytes' : 'Preview', null,
      h('table', { class: 'ui-table auto fv-hexv' },
        h('thead', {}, h('tr', {}, h('th', {}, 'Offset'), h('th', {}, 'Bytes'), h('th', {}, 'ASCII'))),
        h('tbody', {}, ...rows)));
    p.classList.add('fv-hex');
    return p;
  }

  function imageView(f, name) {
    const img = h('img', { class: 'fv-img', alt: name });
    const zoomLbl = h('span', { class: 'fv-zoomlbl' }, '');
    const dim = h('span', { class: 'fv-dim' }, '');
    const wrap = h('div', { class: 'fv-imgwrap' });
    let nw = 0, fitScale = 1, scale = 1;
    const apply = () => {
      if (!nw) return;
      img.style.width = `${Math.max(1, Math.round(nw * scale))}px`;
      zoomLbl.textContent = `${Math.round(scale * 100)}%`;
    };
    const fit = () => {
      if (!nw) return;
      const avail = Math.max(80, wrap.clientWidth - 24);
      fitScale = Math.min(1, avail / nw);
      scale = fitScale;
      apply();
    };
    const actual = () => { if (!nw) return; scale = 1; apply(); };
    const zoomBy = d => {
      if (!nw) return;
      scale = Math.max(0.1, Math.min(8, scale * d));
      apply();
    };
    const ready = () => {
      if (!img.naturalWidth) return;
      nw = img.naturalWidth;
      dim.textContent = `${img.naturalWidth} × ${img.naturalHeight}`;
      fit();
    };
    img.addEventListener('load', ready);
    img.addEventListener('error', () => { wrap.replaceChildren(h('div', { class: 'fv-note' }, 'The image could not be displayed.')); });
    img.src = f.raw;
    wrap.append(img);
    const bar = h('div', { class: 'fv-imgbar' },
      h('button', { type: 'button', class: 'btn sm', title: 'Fit the image to the pane', onclick: fit }, 'Fit'),
      h('button', { type: 'button', class: 'btn sm', title: 'Show at 100%', onclick: actual }, '1:1'),
      h('button', { type: 'button', class: 'btn sm', title: 'Zoom out', 'aria-label': 'Zoom out', onclick: () => zoomBy(1 / 1.25) }, '−'),
      zoomLbl,
      h('button', { type: 'button', class: 'btn sm', title: 'Zoom in', 'aria-label': 'Zoom in', onclick: () => zoomBy(1.25) }, '+'),
      h('span', { class: 'grow' }), dim);
    return {
      body: h('div', { class: 'fv-imgview' }, bar, wrap),
      mount: () => { if (img.complete && img.naturalWidth) ready(); },
    };
  }

  /* ── canvas view (Obsidian .canvas) ─────────────────────────────────────────────────────────── */
  /* Node colours 1–6 are Obsidian's own canvas palette; edges and groups take them as-is. */
  const CV_COLORS = { 1: '#e03e3e', 2: '#f5a623', 3: '#fde74c', 4: '#4fb37f', 5: '#27a2e3', 6: '#9b59b6' };
  const cvNum = (v, d) => (Number.isFinite(+v) ? +v : d);

  /** Anchor point of `n` on `side` (or, when the edge omits it, the side facing `other`). */
  function cvAnchor(n, side, other) {
    const cx = n.x + n.w / 2, cy = n.y + n.h / 2;
    if (!side) {
      const dx = other.x + other.w / 2 - cx, dy = other.y + other.h / 2 - cy;
      side = Math.abs(dx) > Math.abs(dy) ? (dx > 0 ? 'right' : 'left') : (dy > 0 ? 'bottom' : 'top');
    }
    if (side === 'top') return [cx, n.y];
    if (side === 'bottom') return [cx, n.y + n.h];
    if (side === 'left') return [n.x, cy];
    return [n.x + n.w, cy];
  }

  function cvNode(n, minX, minY) {
    const col = CV_COLORS[n.color];
    const style = `left:${n.x - minX}px;top:${n.y - minY}px;width:${n.w}px;height:${n.h}px${col ? `;--cv-col:${col}` : ''}`;
    if (n.type === 'group') return h('div', { class: 'fv-cv-node', style }, h('div', { class: 'fv-cv-group' }, h('div', { class: 'fv-cv-glabel' }, n.label || '')));
    if (n.type === 'file') {
      const p = n.file || '';
      return h('div', { class: 'fv-cv-node', style }, h('div', { class: 'fv-cv-card' },
        h('a', { href: addr(F.root, p), title: p }, splitPath(p).name || n.id)));
    }
    if (n.type === 'link') {
      return h('div', { class: 'fv-cv-node', style }, h('div', { class: 'fv-cv-card' },
        h('a', { href: n.url || '#', target: '_blank', rel: 'noopener' }, n.url || String(n.id))));
    }
    // text (markdown rendered server-side into n.html) and anything unknown: a plain card
    return h('div', { class: 'fv-cv-node', style }, h('div', { class: 'fv-cv-card fv-md', html: n.html || esc(n.label || n.id) }));
  }

  /** A .canvas as a pan/zoom stage: groups behind cards, one SVG layer for edges (arrowheads + labels),
   *  drag to pan, wheel to zoom around the pointer, Fit/1:1/± in a corner bar. */
  function canvasView(f) {
    const cv = f.canvas || {};
    const nodes = (Array.isArray(cv.nodes) ? cv.nodes : []).filter(n => n && n.id != null)
      .map(n => ({ ...n, x: cvNum(n.x, 0), y: cvNum(n.y, 0), w: cvNum(n.width, 400), h: cvNum(n.height, 200) }));
    const edges = Array.isArray(cv.edges) ? cv.edges : [];
    const byId = new Map(nodes.map(n => [String(n.id), n]));
    let minX = 0, minY = 0, maxX = 1, maxY = 1;
    for (const n of nodes) { minX = Math.min(minX, n.x); minY = Math.min(minY, n.y); maxX = Math.max(maxX, n.x + n.w); maxY = Math.max(maxY, n.y + n.h); }
    const bw = maxX - minX, bh = maxY - minY;
    const stage = h('div', { class: 'fv-canvas-stage' });
    for (const n of [...nodes.filter(x => x.type === 'group'), ...nodes.filter(x => x.type !== 'group')]) stage.append(cvNode(n, minX, minY));
    // edges as one SVG string: h() has no namespace, and innerHTML on an <svg> parses in the SVG namespace
    const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    svg.setAttribute('class', 'fv-canvas-edges');
    svg.setAttribute('width', bw); svg.setAttribute('height', bh);
    svg.setAttribute('aria-hidden', 'true');
    let s = '<defs><marker id="fv-cv-arrow" viewBox="0 0 8 8" refX="7" refY="4" markerWidth="7" markerHeight="7" orient="auto-start-reverse"><path d="M0,0L8,4L0,8z" fill="context-stroke"/></marker></defs>';
    for (const e of edges) {
      const a = byId.get(String(e.fromNode)), b = byId.get(String(e.toNode));
      if (!a || !b) continue;
      const [x1, y1] = cvAnchor(a, e.fromSide, b);
      const [x2, y2] = cvAnchor(b, e.toSide, a);
      const col = e.color && CV_COLORS[e.color];
      s += `<line class="fv-cv-edge"${col ? ` style="--cv-col:${col}"` : ''} x1="${x1 - minX}" y1="${y1 - minY}" x2="${x2 - minX}" y2="${y2 - minY}" marker-end="url(#fv-cv-arrow)"/>`;
      if (e.label) s += `<text class="fv-cv-elabel" x="${(x1 + x2) / 2 - minX}" y="${(y1 + y2) / 2 - minY - 5}" text-anchor="middle">${esc(e.label)}</text>`;
    }
    svg.innerHTML = s;
    stage.prepend(svg);
    const wrap = h('div', { class: 'fv-canvaswrap', 'aria-label': `Canvas ${f.name}` });
    wrap.append(stage);
    let scale = 1, tx = 0, ty = 0;
    const lbl = h('span', { class: 'fv-zoomlbl' }, '100%');
    const apply = () => { stage.style.transform = `translate(${tx}px, ${ty}px) scale(${scale})`; lbl.textContent = `${Math.round(scale * 100)}%`; };
    const fit = () => {
      const w = wrap.clientWidth, ht = wrap.clientHeight;
      if (!w || !ht) return;
      scale = Math.min(w / bw, ht / bh, 1);
      tx = (w - bw * scale) / 2; ty = (ht - bh * scale) / 2;
      apply();
    };
    const zoomAt = (px, py, k) => {
      const s2 = Math.max(0.1, Math.min(4, scale * k));
      k = s2 / scale;
      tx = px - (px - tx) * k; ty = py - (py - ty) * k; scale = s2;
      apply();
    };
    wrap.addEventListener('wheel', ev => {
      ev.preventDefault();
      const r = wrap.getBoundingClientRect();
      zoomAt(ev.clientX - r.left, ev.clientY - r.top, Math.exp(-ev.deltaY * 0.0015));
    }, { passive: false });
    let down = false, moved = false, px = 0, py = 0;
    wrap.addEventListener('pointerdown', ev => { if (ev.button !== 0) return; down = true; moved = false; px = ev.clientX; py = ev.clientY; });
    wrap.addEventListener('pointermove', ev => {
      if (!down) return;
      if (!moved && Math.hypot(ev.clientX - px, ev.clientY - py) < 3) return;   // a click, not a pan
      moved = true;
      wrap.classList.add('panning');
      tx += ev.clientX - px; ty += ev.clientY - py; px = ev.clientX; py = ev.clientY;
      apply();
    });
    const up = () => { down = false; wrap.classList.remove('panning'); };
    wrap.addEventListener('pointerup', up);
    wrap.addEventListener('pointercancel', up);
    const bar = h('div', { class: 'fv-cv-bar' },
      h('button', { type: 'button', class: 'btn sm', title: 'Fit the canvas to the pane', onclick: fit }, 'Fit'),
      h('button', { type: 'button', class: 'btn sm', title: 'Show at 100%', onclick: () => { scale = 1; tx = 0; ty = 0; apply(); } }, '1:1'),
      h('button', { type: 'button', class: 'btn sm', title: 'Zoom out', 'aria-label': 'Zoom out', onclick: () => zoomAt(wrap.clientWidth / 2, wrap.clientHeight / 2, 1 / 1.25) }, '−'),
      lbl,
      h('button', { type: 'button', class: 'btn sm', title: 'Zoom in', 'aria-label': 'Zoom in', onclick: () => zoomAt(wrap.clientWidth / 2, wrap.clientHeight / 2, 1.25) }, '+'));
    wrap.append(bar);
    return { body: h('div', { class: 'fv-canvasview' }, wrap), mount: fit };
  }

  function scrollToLine(line) {
    const code = F.main.querySelector('.fv-code .sy-code'); if (!code) return;
    const cs = getComputedStyle(code);
    const lh = parseFloat(cs.lineHeight) || 18;
    const pad = parseFloat(cs.paddingTop) || 8;
    const top = code.getBoundingClientRect().top - F.main.getBoundingClientRect().top + F.main.scrollTop + pad + (line - 1) * lh;
    F.main.scrollTop = Math.max(0, top - 70);
  }

  async function openFile(r, p, hd, l) {
    const my = ++F.seq;
    F.file = p; F.folder = null; F.h = hd || ''; F.l = l || 0;
    F.edit = null; F.info = null;   // the viewer replaces whatever pane was there
    viewer(waitBox());
    const f = await get('file', { r, p });
    if (my !== F.seq) return;
    if (!f) {
      viewer(h('div', { class: 'fv-note' }, `Not found or not viewable: ${p}`));
      return;
    }
    F.info = f;
    const root = F.roots.find(x => x.key === r);
    const meta = [f.lang, f.lines != null ? `${f.lines} lines` : null, fmtSize(f.size), fmtTime(f.mtime)].filter(Boolean).join(' · ');
    const metaEl = h('span', { class: 'meta' }, meta);
    if (f.created || f.mtime) metaEl.title = [f.created ? `Created ${fmtTime(f.created)}` : '', f.mtime ? `Modified ${fmtTime(f.mtime)}` : ''].filter(Boolean).join(' · ');
    const head = h('div', { class: 'fv-head' },
      pathCrumb(r, f.path, true),
      metaEl,
      h('button', { type: 'button', class: 'btn sm', title: 'Reload this file from disk', 'aria-label': 'Reload file', onclick: () => reloadFile() }, '↻'),
      root?.writable && EDITABLE.has(f.kind) ? h('button', { type: 'button', class: 'btn sm primary', title: 'Edit the source here; ⌘S / Ctrl+S, Shift+Enter or ⌘Enter writes it back (ADR 0039)', onclick: () => startEdit() }, 'Edit') : null,
      bmOn() ? starBtn(r, f.path, 'btn sm', true) : null,
      root?.obsidian ? h('a', { class: 'btn sm', href: `obsidian://open?vault=cmd-center&file=${encodeURIComponent(f.path.replace(/\.(md|canvas)$/, ''))}`, title: 'Open the file in Obsidian (edit it there)' }, 'Open in Obsidian') : null,
      ['markdown', 'code', 'text', 'csv', 'image', 'pdf', 'canvas'].includes(f.kind) ? h('a', { class: 'btn sm', href: f.raw, target: '_blank', rel: 'noopener', title: 'Open the file itself in a new tab' }, 'Open raw') : null,
      h('button', { type: 'button', class: 'btn sm', title: 'Copy the absolute path on the Tower', onclick: () => copyToClipboard(f.abs, 'Path copied') }, 'Copy path'));
    let body, mount = null;
    switch (f.kind) {
      case 'markdown': {
        const fm = f.frontmatter?.length ? h('div', { class: 'fv-fm' }, ui.kv(f.frontmatter.map(([k, v]) => [k, h('span', { html: v })]))) : null;
        const md = h('div', { class: 'fv-md', html: f.html });
        decorateMarkdown(md);
        body = h('div', {}, fm, md);
        break;
      }
      case 'code': case 'text': case 'csv':
        body = h('div', { html: f.html });
        break;
      case 'image': {
        const iv = imageView(f, f.name);
        body = iv.body; mount = iv.mount;
        break;
      }
      case 'canvas': {
        const cv = canvasView(f);
        body = cv.body; mount = cv.mount;
        break;
      }
      case 'pdf':
        body = ui.panel(f.name, null, h('div', { class: 'ui-panel-b' },
          h('div', { class: 'muted' }, `PDF document · ${fmtSize(f.size)}`),
          h('a', { class: 'btn primary', href: f.raw, target: '_blank', rel: 'noopener' }, 'Open PDF in a new tab')));
        body.classList.add('fv-pdf');
        break;
      case 'too_large':
        body = h('div', { class: 'fv-panelwrap' },
          h('div', { class: 'fv-note' }, `Too large to show here (${fmtSize(f.size)}).`),
          hexView(f));
        break;
      default:
        body = h('div', { class: 'fv-panelwrap' },
          h('div', { class: 'fv-note' }, `Binary file — not shown as text (${fmtSize(f.size)}).`),
          hexView(f));
    }
    const fvBody = h('div', { class: f.kind === 'canvas' ? 'fv-body fv-canvasbody' : 'fv-body' }, body);
    // Double-click on the view enters the source editor (Philip 2026-12-22) — the same door as the Edit
    // button and ⌘E; links and buttons inside the rendered file keep their own clicks.
    if (root?.writable && EDITABLE.has(f.kind)) fvBody.addEventListener('dblclick', ev => { if (!ev.target.closest('a, button')) startEdit(); });
    const fvRoot = h('div', { class: f.kind === 'canvas' ? 'fv-croot' : null }, head, fvBody);
    viewer(fvRoot);
    F.main.scrollTop = 0;
    if (mount) mount();
    if (hd) {
      const t = F.main.querySelector(`#h-${CSS.escape(hd)}`);
      if (t) { t.scrollIntoView({ block: 'start' }); t.classList.add('hl-target'); }
    } else if (l && ['code', 'text'].includes(f.kind)) {
      scrollToLine(l);
    }
  }

  // ── editor (ADR 0039: writable roots, existing files, sha256 base) ─────────────────────────────
  const dirty = () => !!F.edit && F.edit.get() !== F.edit.base;
  const say = (e, text, kind) => { if (e.status.isConnected) { e.status.textContent = text; e.status.className = `st${kind ? ' ' + kind : ''}`; } };

  /** Ask before an action throws away unsaved text; true = the action may go ahead (editor dropped). */
  async function guardLeave(what) {
    if (!F.edit) return true;
    if (!dirty()) { F.edit = null; return true; }
    const ok = await ask(`${what} discards your unsaved changes in ${F.edit.name}.`, 'Discard', true);
    if (ok) F.edit = null;
    return ok;
  }

  async function startEdit() {
    const cur = F.info;
    if (!cur) return;
    const s = await get('source', { r: cur.root, p: cur.path });
    if (!s) { viewer(h('div', { class: 'fv-note' }, `No editable source for ${cur.path} — the editor takes UTF-8 text up to 2 MB on a writable root.`)); return; }
    renderEditor(s);
  }

  function refreshParent(p) {
    const par = parent(p);
    F.kids.delete(par);
    loadDir(par).then(() => renderTree()).catch(() => {});
  }

  /** The editor over the source, with no transformation of what is written back: a markdown file opens in the
   *  kernel's live-preview note editor (noteEditor, ADR 0065 — the record note's editor), every other text kind in
   *  a plain full-height monospace <textarea>. The save base is the sha256 the server handed out; the bytes on disk
   *  must still match it. The address keeps pointing at the file (&p=...), so a reload lands on the file, not on
   *  unsaved text. */
  function renderEditor(s) {
    const name = s.path.split('/').pop();
    const live = F.info?.kind === 'markdown';
    const mark = h('span', { class: 'dirty', hidden: true }, 'unsaved');
    const status = h('span', { class: 'st' }, 'Ready');
    const pos = h('span', { class: 'pos' }, '');
    const ta = live ? null : h('textarea', {
      class: 'fv-edit', spellcheck: 'false', wrap: F.info?.kind === 'code' ? 'off' : 'soft',
      'aria-label': `Source of ${s.path}`, oninput: changed, onclick: place, onkeyup: place,
    });
    if (ta) ta.value = s.text;   // the browser hands a textarea's value back with LF endings, whatever the file had
    const area = ta || h('div', { class: 'fv-live', 'aria-label': `Source of ${s.path}` });
    const src = s.text.replace(/\r\n?/g, '\n');   // LF in the editor, like the textarea; saveEdit restores CRLF
    let ed = null;   // the live editor, once loaded
    const bar = h('div', { class: 'fv-conflict', hidden: true });
    const saveBtn = h('button', { type: 'button', class: 'btn sm primary', title: 'Write the file on the Tower (⌘S / Ctrl+S, Shift+Enter or ⌘Enter)', disabled: true, onclick: () => saveEdit(false) }, 'Save');
    const cancelBtn = h('button', { type: 'button', class: 'btn sm', title: 'Back to the view (Esc)', onclick: () => leaveEdit() }, 'Cancel');
    const get = () => ta ? ta.value : ed ? ed.get() : src;
    const e = { r: s.root, p: s.path, name, sha: s.sha, eol: s.eol, base: get(), disk: null, busy: false, get, mark, status, bar, saveBtn };
    const box = h('div', { class: 'fv-ed' },
      h('div', { class: 'fv-head' },
        h('div', { class: 'fp', title: F.info?.abs || s.path, 'data-q': qPath(s.path) }, parent(s.path) ? `${parent(s.path)}/` : '', h('b', {}, name), ' ', mark),
        h('span', { class: 'meta' }, `${s.eol === 'crlf' ? 'CRLF' : 'LF'} · ${fmtSize(s.size)}`),
        status, saveBtn, cancelBtn),
      bar, area,
      h('div', { class: 'fv-edit-foot' }, pos, h('span', { class: 'grow' }),
        h('span', { class: 'hint' }, 'Shift+Enter or ⌘Enter saves · Enter newline · Esc closes')));
    box.addEventListener('keydown', editKeys);
    F.main.replaceChildren(box);
    F.main.scrollTop = 0;
    F.edit = e;                // after the swap: openFile() and showFiles() clear it
    if (ta) {
      ta.selectionStart = ta.selectionEnd = 0;
      ta.scrollTop = 0;
      ta.focus();
      place();
    } else {
      // Shift+Enter / ⌘Enter and Esc are the editor's own keys (its keymap); ⌘S stays editKeys'
      noteEditor(area, src, { save: () => { saveEdit(false); if (!dirty()) leaveEdit(); }, cancel: () => leaveEdit(), change: changed })
        .then(x => { ed = x; if (F.edit === e) ed.focus(); else ed.destroy(); })
        .catch(err => say(e, String(err?.message || err), 'err'));
    }

    function changed() {
      const d = get() !== e.base;
      e.mark.hidden = !d;
      e.saveBtn.disabled = !d || e.busy;
      say(e, d ? 'Unsaved changes' : 'Ready', d ? 'warn' : '');
      if (e.bar && !e.bar.hidden) { e.bar.hidden = true; e.bar.textContent = ''; }
    }
    function place() {
      const start = ta.selectionStart || 0;
      const upTo = ta.value.slice(0, start).split('\n');
      const selLen = Math.abs((ta.selectionEnd || 0) - start);
      pos.textContent = `Ln ${upTo.length}, Col ${upTo[upTo.length - 1].length + 1}${selLen ? ` · ${selLen} selected` : ''}`;
    }
  }

  /** Keys inside the editor. ⌘S / Ctrl+S saves from anywhere in it (the browser's own save-page dialog is the
   *  wrong answer here); Shift+Enter and ⌘Enter / Ctrl+Enter save and close back to the view — the confirm
   *  chord, Philip 2026-12-22 — Enter inserts a newline (reversing his 2026-12-04 Enter-saves call); Esc
   *  closes it. Plain S stays the kernel's: WASD hold-to-scroll is inert inside a textarea and no kernel
   *  binding owns 's' (keys.js), so the keystroke reaches the file untouched. */
  function editKeys(ev) {
    const e = F.edit;
    if (!e || ev.defaultPrevented) return;   // the live editor's keymap took it (Esc, Shift+Enter, ⌘Enter)
    if ((ev.ctrlKey || ev.metaKey) && !ev.altKey && ev.key.toLowerCase() === 's') { ev.preventDefault(); ev.stopPropagation(); saveEdit(false); return; }
    if (ev.key === 'Escape') { ev.preventDefault(); ev.stopPropagation(); leaveEdit(); return; }
    if (ev.target !== e.ta) return;
    if (ev.key === 'Enter' && (ev.shiftKey || ev.ctrlKey || ev.metaKey) && !ev.altKey) { ev.preventDefault(); ev.stopPropagation(); saveEdit(false); if (!dirty()) leaveEdit(); }
  }

  async function saveEdit(overwrite) {
    const e = F.edit;
    if (!e || e.busy) return;
    if (!overwrite && !dirty()) { say(e, 'No changes yet', ''); return; }
    e.busy = true;
    e.saveBtn.disabled = true;
    say(e, 'Saving…', '');
    const text = e.eol === 'crlf' ? e.get().replace(/\r?\n/g, '\r\n') : e.get();
    const res = await putJson({ r: e.r, p: e.p }, { text, base: overwrite ? e.disk : e.sha });
    if (F.edit !== e) return;                       // the pane moved on while the request was out
    e.busy = false;
    e.saveBtn.disabled = !dirty();
    if (res.status === 200) {
      // the save is an undo step (ADR 0062); a save that changed no byte has no batch, so only the plain toast
      if (res.body.batch) pushUndo(res.body.batch, `${e.name} saved`); else toast(`${e.name} saved`);
      await openFile(e.r, e.p, '');
      refreshParent(e.p);
      return;
    }
    if (res.status === 409) { e.disk = res.body.sha || null; showConflict(e, res.body.mtime); return; }
    say(e, res.status === 413 ? (res.body.error || 'Text is larger than 2 MB')
      : res.status === 404 ? 'Not saved — the file is gone or this root went read-only'
      : res.status === 403 ? 'Not saved — session expired, reload the page'
      : `Not saved (${res.status || 'no answer from the Tower'})`, 'err');
  }

  function showConflict(e, mtime) {
    e.bar.replaceChildren(
      h('span', {}, `This file changed on disk${mtime ? ` (${fmtTime(mtime)})` : ''} after you opened it. Your text is still here.`),
      h('span', { class: 'grow' }),
      h('button', { type: 'button', class: 'btn sm', title: 'Drop your text, load the version on disk', onclick: () => reloadSource(e) }, 'Reload'),
      h('button', { type: 'button', class: 'btn sm danger-fill', title: 'Write your text over the version on disk', onclick: () => saveEdit(true) }, 'Overwrite'));
    e.bar.hidden = false;
    say(e, 'Not saved — changed on disk', 'err');
  }

  async function reloadSource(e) {
    const s = await get('source', { r: e.r, p: e.p });
    if (!s) { say(e, 'Not there anymore', 'err'); return; }
    renderEditor(s);       // fresh source and fresh base: the user chose to drop their text
  }

  async function leaveEdit() {
    const e = F.edit;
    if (!e) return;
    if (!(await guardLeave('Closing the editor'))) return;
    openFile(e.r, e.p, '');
  }

  /* An undo put a saved file back (Cmd+Z or the toast's Undo): the open view shows stale bytes and the editor a stale
     sha. A clean editor reloads its source; a dirty one keeps the user's text, and its next save meets the 409
     conflict bar instead of writing over the restored file. The tree reloads the folder (size, mtime). */
  document.addEventListener('ui:undone', ev => {
    if (!ev.detail?.entities?.includes('_files')) return;
    if (S.page !== 'files' || !S.review || !F.main?.isConnected || F.file == null) return;
    const e = F.edit;
    if (e) { if (!dirty()) reloadSource(e); }
    else openFile(F.root, F.file, F.h, F.l);
    refreshParent(F.file);
  });

  /* Leaving a dirty editor is never silent. Three doors: another target inside #files (the hash change below —
     the kernel does not re-show the page for it, so this listener is the only one acting), a click that takes
     the app elsewhere (nav entries are divs with their own onclick: no hash change to catch), and the browser
     unloading the page. */
  addEventListener('beforeunload', ev => { if (dirty()) { ev.preventDefault(); ev.returnValue = ''; } });
  addEventListener('click', ev => {
    if (!dirty() || ev.button !== 0) return;
    const el = ev.target?.closest?.('[data-href]');
    if (!el || F.main?.contains(el)) return;
    ev.preventDefault();
    ev.stopPropagation();
    guardLeave('Leaving the Files page').then(ok => { if (ok) el.click(); });   // the answer was "go": replay it
  }, true);

  /* Q (pipette) while a field owns the keyboard. quickbar.js drops Q inside input/textarea/select (busy()), so
     typing 'q' must keep typing — the kernel listener cannot tell a parked pointer from a deliberate one. Ours
     runs right after it (window capture, registered later) and takes the key only when the pointer moved onto a
     [data-q] row AFTER the last keystroke into that field. The desktop test is the kernel's own: Q is dropped on
     a touch/small screen, quickbar.js MOBILE below verbatim. */
  let qEl = null, qMove = 0, qKey = 0;
  addEventListener('pointermove', ev => {
    const el = ev.target?.closest?.('[data-q]');
    // rows of the tree on the left (.fv-list) and the path line / folder table of the pane — both inside .fv
    if (el && S.page === 'files' && el.closest('.fv')) { qEl = el; qMove = performance.now(); }
  }, { passive: true, capture: true });
  // keys-lint: allow pipette gesture — Q inside a field grabs only after a pointer move (kernel qbar.pipette, window capture)
  addEventListener('keydown', ev => {
    if (!ev.target?.closest?.('input,textarea,select') || ev.ctrlKey || ev.metaKey || ev.altKey) return;
    if ((ev.key === 'q' || ev.key === 'Q') && !ev.repeat && S.page === 'files'
      && qMove > qKey && qEl?.isConnected && !window.matchMedia(MOBILE).matches) {
      let p = null;
      try { p = JSON.parse(qEl.dataset.q); } catch { p = null; }
      if (p) { ev.preventDefault(); ev.stopImmediatePropagation(); qMove = 0; ui.q.grab(p); return; }
    }
    qKey = performance.now();   // a plain keystroke into the field: a parked pointer is no intent to grab
  }, true);

  /* Wiki-links, tree clicks, folder rows and search hits all just set the hash; this opens the target while
     #files is the open page (the kernel's own listener only calls show() when another page was open). */
  addEventListener('hashchange', () => {
    if (S.page !== 'files' || !S.review || !F.main?.isConnected) return;
    if (!/^#files(&|$)/.test(location.hash)) return;
    const a = hashArgs();
    if (!a.r) return;
    // a terminal link's #files&a=… address becomes the file's own, so Back/reload and the pipette see r/p
    if (new URLSearchParams(location.hash.slice(1)).has('a')) history.replaceState(null, '', addr(a.r, a.p, a.h, a.l));
    if (F.edit) {                                   // an editor is open: it holds the file the address points at
      if (a.r === F.edit.r && a.p === F.edit.p && !a.h && !a.l) return;
      guardLeave(`Opening ${a.p || `the ${a.r} folder`}`).then(ok => {
        if (ok) go(a.r, a.p, a.h, a.l);
        // stay on the edited file — replaceState rewrites the address and fires no hashchange, so this cannot
        // re-enter the listener above (pageHash would leave a flag set that nothing ever clears)
        else history.replaceState(null, '', addr(F.edit.r, F.edit.p));
      });
      return;
    }
    if (a.r === F.root && a.p === F.file && (a.h || '') === (F.h || '') && (+a.l || 0) === (+F.l || 0)) return;
    if (F.file === null && a.r === F.root && a.p === (F.folder || '') && !a.h && !a.l) return;
    go(a.r, a.p, a.h, a.l);
  });
})();
