const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

function createHarness() {
  const listeners = new Map();
  const elements = new Map();

  class MockClassList {
    constructor() {
      this.classes = new Set();
    }
    add(...cls) { cls.forEach(c => this.classes.add(c)); }
    remove(...cls) { cls.forEach(c => this.classes.delete(c)); }
    contains(cls) { return this.classes.has(cls); }
    toggle(cls, force) {
      if (force === undefined) {
        if (this.classes.has(cls)) {
          this.classes.delete(cls);
          return false;
        }
        this.classes.add(cls);
        return true;
      }
      if (force) {
        this.classes.add(cls);
        return true;
      }
      this.classes.delete(cls);
      return false;
    }
  }

  class MockElement {
    constructor(tagName = 'div', id = '') {
      this.tagName = tagName.toUpperCase();
      this.nodeType = tagName === '#text' ? 3 : 1;
      this.id = id;
      this.attributes = new Map();
      this.classList = new MockClassList();
      this.children = [];
      this.parentElement = null;
      this.dataset = {};
      this.style = {};
      this.value = '';
      this._textContent = '';
      this.focused = false;
      this.scrolledIntoViewCount = 0;
      if (id) elements.set(id, this);
    }
    get childNodes() { return this.children; }
    get parentNode() { return this.parentElement; }
    get nodeValue() { return this.nodeType === 3 ? this._textContent : null; }
    set nodeValue(val) { this._textContent = String(val); }
    get className() { return Array.from(this.classList.classes).join(' '); }
    set className(val) {
      this.classList.classes.clear();
      if (val) val.split(/\s+/).filter(Boolean).forEach(c => this.classList.add(c));
    }
    get textContent() {
      if (this.children.length === 0) return this._textContent;
      return this._textContent + this.children.map(c => c.textContent || '').join('');
    }
    set textContent(val) {
      this.children = [];
      this._textContent = String(val);
    }
    setAttribute(k, v) { this.attributes.set(k, String(v)); }
    getAttribute(k) { return this.attributes.get(k) || null; }
    appendChild(child) {
      if (child && typeof child === 'object') child.parentElement = this;
      this.children.push(child);
      return child;
    }
    insertBefore(newNode, refNode) {
      if (newNode && typeof newNode === 'object') newNode.parentElement = this;
      const idx = this.children.indexOf(refNode);
      if (idx === -1) this.children.push(newNode);
      else this.children.splice(idx, 0, newNode);
      return newNode;
    }
    replaceChild(newNode, oldNode) {
      if (newNode && typeof newNode === 'object') newNode.parentElement = this;
      const idx = this.children.indexOf(oldNode);
      if (idx !== -1) {
        this.children.splice(idx, 1, newNode);
        if (oldNode && typeof oldNode === 'object') oldNode.parentElement = null;
      }
      return oldNode;
    }
    removeChild(child) {
      const idx = this.children.indexOf(child);
      if (idx !== -1) {
        this.children.splice(idx, 1);
        if (child && typeof child === 'object') child.parentElement = null;
      }
      return child;
    }
    contains(node) {
      let cur = node;
      while (cur) {
        if (cur === this) return true;
        cur = cur.parentElement;
      }
      return false;
    }
    scrollIntoView() { this.scrolledIntoViewCount += 1; }
    append(...nodes) { nodes.forEach(n => this.appendChild(n)); }
    replaceChildren(...nodes) {
      this.children = [];
      this._textContent = '';
      this.append(...nodes);
    }
    focus() { this.focused = true; }
    addEventListener(type, fn) {
      if (!this._listeners) this._listeners = new Map();
      if (!this._listeners.has(type)) this._listeners.set(type, []);
      this._listeners.get(type).push(fn);
    }
    dispatchLocal(type, event) {
      for (const fn of (this._listeners && this._listeners.get(type)) || []) {
        fn(event);
      }
    }
    closest(selector) {
      let cur = this;
      while (cur) {
        if (selector === '[data-action]' && cur.dataset && cur.dataset.action) return cur;
        if (selector === '.CodeMirror' && cur.classList && cur.classList.contains('CodeMirror')) return cur;
        if (selector === '[data-line]' && cur.dataset && cur.dataset.line !== undefined) return cur;
        cur = cur.parentElement;
      }
      return null;
    }
    matches() { return false; }
    querySelector() { return null; }
    querySelectorAll(selector) {
      const out = [];
      const walk = (node) => {
        for (const child of node.children || []) {
          if (selector === '[data-line]' && child.dataset && child.dataset.line !== undefined) out.push(child);
          else if (selector === 'mark.preview-search-hit' && child.tagName === 'MARK' && child.classList.contains('preview-search-hit')) out.push(child);
          else if (selector === '.preview-line-flash' && child.classList && child.classList.contains('preview-line-flash')) out.push(child);
          walk(child);
        }
      };
      walk(this);
      return out;
    }
  }

  const searchInput = new MockElement('input', 'file-search-input');
  searchInput.selected = false;
  searchInput.select = function () { this.selected = true; };
  const panelLeft = new MockElement('aside', 'panel-left');
  panelLeft.classList.add('collapsed');
  const clearBtn = new MockElement('button', 'btn-clear-file-search');
  clearBtn.classList.add('hidden');
  clearBtn.dataset.action = 'clear-file-search';
  const noteTree = new MockElement('div', 'note-tree');
  const foldAllBtn = new MockElement('button', 'btn-toggle-fold-all');
  const previewContainer = new MockElement('div', 'preview-container');
  const previewEl = new MockElement('div', 'preview');
  previewContainer.appendChild(previewEl);

  const paletteOverlay = new MockElement('div', 'command-palette');
  paletteOverlay.classList.add('hidden');
  const paletteInput = new MockElement('input', 'command-palette-input');
  const paletteList = new MockElement('div', 'command-palette-list');
  const paletteEmpty = new MockElement('div', 'command-palette-empty');
  const paletteTabs = ['commands', 'files', 'notes'].map(mode => {
    const tab = new MockElement('button');
    tab.classList.add('palette-tab');
    tab.dataset.mode = mode;
    return tab;
  });

  const document = {
    body: { classList: new MockClassList() },
    getElementById(id) { return elements.get(id) || null; },
    createElement(tag) { return new MockElement(tag); },
    createElementNS(_ns, tag) { return new MockElement(tag); },
    createTextNode(text) {
      const node = new MockElement('#text');
      node._textContent = String(text);
      return node;
    },
    addEventListener(type, fn) {
      if (!listeners.has(type)) listeners.set(type, []);
      listeners.get(type).push(fn);
    },
    querySelector(sel) { return sel === '#command-palette' ? paletteOverlay : null; },
    querySelectorAll(sel) { return sel === '#palette-tabs .palette-tab' ? paletteTabs : []; },
  };

  const fetchCalls = [];
  let fetchResponder = async () => ({
    ok: true,
    status: 200,
    async json() {
      return {
        ok: true,
        query: 'oauth',
        total_matches: 1,
        truncated: false,
        results: [
          {
            note_id: 'Rune',
            note_name: 'Rune',
            filename: 'MCP.md',
            matches: [{ line: 38, snippet: 'Complete the OAuth login flow.' }],
          },
        ],
      };
    },
  });

  const sandbox = {
    console,
    document,
    Element: MockElement,
    localStorage: { getItem: () => null, setItem: () => {}, removeItem: () => {} },
    URLSearchParams,
    AbortController,
    requestAnimationFrame: cb => cb(),
    fetch: (url, opts) => {
      fetchCalls.push({ url, opts });
      return fetchResponder(url, opts);
    },
    notes: [{ id: 'Rune', name: 'Rune', files: ['MCP.md'], public: true, fileVisibility: {} }],
    currentNoteId: 'Rune',
    currentFilename: 'README.md',
    fileList: ['MCP.md', 'README.md'],
    preview: previewEl,
    previewContainer,
    isAdmin: true,
    showEdit: false,
    showPreview: true,
    paneFocus: 'preview',
    switchNoteCalls: [],
    switchFileCalls: [],
    isDrawerViewport: () => false,
    togglePanel: side => {
      if (side === 'left') panelLeft.classList.toggle('collapsed');
    },
  };
  sandbox.globalThis = sandbox;
  sandbox.switchNote = async (n, f) => { sandbox.switchNoteCalls.push([n, f]); sandbox.currentNoteId = n; sandbox.currentFilename = f; };
  sandbox.switchFile = async (f) => { sandbox.switchFileCalls.push(f); sandbox.currentFilename = f; };
  sandbox.applyPanelLayout = () => {};

  vm.createContext(sandbox);

  const loadModule = (relPath) => {
    let code = fs.readFileSync(path.join(__dirname, '..', relPath), 'utf8');
    code = code
      .replace(/^import\s+.*?;\s*$/gm, '')
      .replace(/^export\s+function\s+/gm, 'function ');
    vm.runInContext(code, sandbox, { filename: relPath });
  };

  loadModule('web/js/icons.js');
  loadModule('web/js/tree.js');
  loadModule('web/js/file-search.js');
  loadModule('web/js/palette.js');
  loadModule('web/js/actions.js');
  loadModule('web/js/keyboard.js');
  sandbox.initActions();
  sandbox.initPalette();
  sandbox.initKeyboard();

  function dispatch(type, target, extra = {}) {
    const event = {
      type,
      target,
      defaultPrevented: false,
      immediateStopped: false,
      preventDefault() { this.defaultPrevented = true; },
      stopPropagation() {},
      stopImmediatePropagation() { this.immediateStopped = true; },
      ...extra,
    };
    for (const fn of listeners.get(type) || []) {
      fn(event);
      if (event.immediateStopped) break;
    }
    return event;
  }

  return {
    sandbox,
    searchInput,
    panelLeft,
    paletteOverlay,
    paletteInput,
    paletteTabs,
    previewEl,
    previewContainer,
    clearBtn,
    noteTree,
    foldAllBtn,
    fetchCalls,
    setFetchResponder(fn) { fetchResponder = fn; },
    dispatch,
  };
}

test('pressing Enter in #file-search-input triggers /api/notes/search and renders matches', async () => {
  const h = createHarness();

  // Type into #file-search-input
  h.searchInput.value = 'oauth';
  h.dispatch('input', h.searchInput);
  assert.equal(h.fetchCalls.length, 0);
  assert.equal(h.clearBtn.classList.contains('hidden'), false);

  // Press Enter (non-composing)
  const enterEvt = h.dispatch('keydown', h.searchInput, { key: 'Enter', isComposing: false, keyCode: 13 });
  assert.equal(enterEvt.defaultPrevented, true);

  // Allow async fetch handler to flush
  await new Promise(r => setTimeout(r, 10));

  assert.equal(h.fetchCalls.length, 1);
  assert.match(h.fetchCalls[0].url, /\/api\/notes\/search\?q=oauth&note=Rune/);
  assert.match(h.noteTree.textContent, /1 match in 1 file/);
  assert.match(h.noteTree.textContent, /MCP\.md/);
  assert.match(h.noteTree.textContent, /L38/);
  assert.match(h.noteTree.textContent, /Complete the OAuth login flow\./);
});

test('IME composing Enter does not trigger search, Escape clears search', async () => {
  const h = createHarness();
  h.searchInput.value = '中文';

  const imeEvt = h.dispatch('keydown', h.searchInput, { key: 'Enter', isComposing: true, keyCode: 229 });
  assert.equal(imeEvt.defaultPrevented, false);
  assert.equal(h.fetchCalls.length, 0);

  const escEvt = h.dispatch('keydown', h.searchInput, { key: 'Escape' });
  assert.equal(escEvt.defaultPrevented, true);
  assert.equal(h.searchInput.value, '');
  assert.equal(h.clearBtn.classList.contains('hidden'), true);
});

test('Ctrl+Shift+F expands collapsed left panel and focuses/selects #file-search-input', () => {
  const h = createHarness();
  h.searchInput.value = 'existing';
  assert.equal(h.panelLeft.classList.contains('collapsed'), true);

  const evt = h.dispatch('keydown', new (h.sandbox.Element)('div'), {
    key: 'F',
    ctrlKey: true,
    shiftKey: true,
    altKey: false,
    metaKey: false,
  });

  assert.equal(evt.defaultPrevented, true);
  assert.equal(h.panelLeft.classList.contains('collapsed'), false);
  assert.equal(h.searchInput.focused, true);
  assert.equal(h.searchInput.selected, true);
});

test('Ctrl+Shift+O switches files and Ctrl+Shift+G switches notes even inside CodeMirror, and Tab cycles palette modes', () => {
  const h = createHarness();
  const cmEditor = new (h.sandbox.Element)('div');
  cmEditor.classList.add('CodeMirror');
  const cmTextarea = new (h.sandbox.Element)('textarea');
  cmEditor.appendChild(cmTextarea);

  // Ctrl+Shift+O inside CodeMirror opens Files mode
  const fileEvt = h.dispatch('keydown', cmTextarea, {
    key: 'O',
    ctrlKey: true,
    shiftKey: true,
    altKey: false,
    metaKey: false,
  });
  assert.equal(fileEvt.defaultPrevented, true);
  assert.equal(h.paletteOverlay.classList.contains('hidden'), false);
  assert.equal(h.sandbox.getPaletteMode(), 'files');
  assert.equal(h.paletteTabs[1].classList.contains('active'), true);

  // Ctrl+Shift+G inside CodeMirror switches to Notes mode
  const noteEvt = h.dispatch('keydown', cmTextarea, {
    key: 'G',
    ctrlKey: true,
    shiftKey: true,
    altKey: false,
    metaKey: false,
  });
  assert.equal(noteEvt.defaultPrevented, true);
  assert.equal(h.sandbox.getPaletteMode(), 'notes');
  assert.equal(h.paletteTabs[2].classList.contains('active'), true);

  // Tab preserves typed query and cycles modes: notes -> commands -> files
  h.paletteInput.value = 'MCP';
  h.paletteInput.dispatchLocal('keydown', { key: 'Tab', shiftKey: false, preventDefault() {} });
  assert.equal(h.sandbox.getPaletteMode(), 'commands');
  assert.equal(h.paletteInput.value, 'MCP');

  h.paletteInput.dispatchLocal('keydown', { key: 'Tab', shiftKey: false, preventDefault() {} });
  assert.equal(h.sandbox.getPaletteMode(), 'files');
  assert.equal(h.paletteInput.value, 'MCP');
});

test('clicking search result highlights matches inside #preview, scrolls to active match, and clearFileSearch unwraps them', async () => {
  const h = createHarness();
  h.searchInput.value = 'oauth';

  // Populate preview DOM with two matching paragraphs on different lines
  const p1 = h.sandbox.document.createElement('p');
  p1.dataset.line = '4';
  p1.appendChild(h.sandbox.document.createTextNode('Intro mentions oauth lightly.'));
  const p2 = h.sandbox.document.createElement('p');
  p2.dataset.line = '37';
  p2.appendChild(h.sandbox.document.createTextNode('Complete the OAuth login flow.'));
  h.previewEl.append(p1, p2);

  await h.sandbox.openSearchMatch('Rune', 'MCP.md', 38);

  const marks = h.previewEl.querySelectorAll('mark.preview-search-hit');
  assert.equal(marks.length, 2);
  assert.equal(marks[0].classList.contains('active'), false);
  assert.equal(marks[1].classList.contains('active'), true);
  assert.equal(marks[1].textContent, 'OAuth');
  assert.equal(marks[1].scrolledIntoViewCount, 1);

  h.sandbox.clearFileSearch();
  assert.equal(h.previewEl.querySelectorAll('mark.preview-search-hit').length, 0);
  assert.equal(p2.textContent, 'Complete the OAuth login flow.');
});
