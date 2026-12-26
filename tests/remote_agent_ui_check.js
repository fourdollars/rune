// Offline mock + VM DOM check for Rune Web UI remote agent integration.
// Run with: node tests/remote_agent_ui_check.js
const assert = require('assert');
const fs = require('fs');
const path = require('path');
const vm = require('vm');

const webDir = path.join(__dirname, '..', 'web', 'js');

// 1. Regression guard: EventSource MUST subscribe to `agents_update`.
const sseSrc = fs.readFileSync(path.join(webDir, 'sse.js'), 'utf8');
assert(
    sseSrc.includes("'agents_update'"),
    'web/js/sse.js eventTypes is missing agents_update'
);

// 2. Verify sse-events.js dispatches agents_update and passes nickname/is_remote_agent.
const sseEventsSrc = fs.readFileSync(path.join(webDir, 'sse-events.js'), 'utf8');
assert(sseEventsSrc.includes("case 'agents_update':"));
assert(sseEventsSrc.includes('updateOnlineAgents(msg.agents)'));
assert(sseEventsSrc.includes('msg.nickname'));
assert(sseEventsSrc.includes('msg.is_remote_agent'));

// 3. Verify chat-history.js excludes is_remote_agent from context overlay restore, prefixes 🖥, and renders AI badge.
const historySrc = fs.readFileSync(path.join(webDir, 'chat-history.js'), 'utf8');
assert(historySrc.includes('!m.is_remote_agent'));
assert(historySrc.includes('my_queued_items'));
assert(historySrc.includes('w.allow_ai'));
assert(historySrc.includes('🖥 ${m.nickname'));

// 4. Verify chat-stream.js skips context overlay when isRemoteAgent is true and prefixes 🖥.
const streamSrc = fs.readFileSync(path.join(webDir, 'chat-stream.js'), 'utf8');
assert(streamSrc.includes('!isRemoteAgent && ctxWindow && ctxWindow > 0'));
assert(streamSrc.includes('🖥 ${nickname'));

// 5. Verify autocomplete.js triggers on line-start `!`.
const acSrc = fs.readFileSync(path.join(webDir, 'autocomplete.js'), 'utf8');
assert(acSrc.includes('/^!([a-zA-Z0-9._-]*)$/'));
assert(acSrc.includes("activeTrigger === '!'"));

// 6. Verify chat.js disables Stop button for unauthorized users.
const chatSrc = fs.readFileSync(path.join(webDir, 'chat.js'), 'utf8');
assert(chatSrc.includes('btn.disabled = !canCancel'));

// 7. VM runtime checks for Agent (1) / Agents (n) popover & 🖥 name (workspace) rendering.
function createMockDom() {
    const byId = new Map();
    class ClassList {
        constructor() { this.set = new Set(); }
        add(c) { this.set.add(c); }
        remove(c) { this.set.delete(c); }
        contains(c) { return this.set.has(c); }
        toggle(c, force) {
            if (force === undefined) {
                if (this.set.has(c)) { this.set.delete(c); return false; }
                this.set.add(c); return true;
            }
            if (force) this.set.add(c); else this.set.delete(c);
            return force;
        }
    }
    class El {
        constructor(tag = 'div', id = '') {
            this.tagName = tag.toUpperCase();
            this.id = id;
            this.className = '';
            this.classList = new ClassList();
            this.children = [];
            this.textContent = '';
            this.style = {};
            this.attributes = new Map();
            if (id) byId.set(id, this);
        }
        appendChild(ch) { this.children.push(ch); return ch; }
        replaceChildren(...nodes) { this.children = nodes; }
        setAttribute(k, v) { this.attributes.set(k, String(v)); }
        addEventListener() {}
        querySelector(sel) {
            if (sel === '.sender') return this.children.find(c => c.className === 'sender') || null;
            if (sel === '.msg-meta') return this.children.find(c => c.className === 'msg-meta') || null;
            if (sel === '.msg-time') return this.children.find(c => c.className === 'msg-time') || null;
            if (sel === '.body') return this.children.find(c => c.className === 'body') || null;
            return null;
        }
        insertBefore(node, ref) {
            const idx = this.children.indexOf(ref);
            if (idx >= 0) this.children.splice(idx, 0, node);
            else this.children.push(node);
        }
        remove() {}
    }
    new El('div', 'online-agents-wrapper');
    new El('span', 'online-agents-count');
    const popoverLabel = new El('span', 'online-agents-popover-label');
    const popoverCount = new El('span', 'online-agents-popover-count');
    const list = new El('ul', 'online-agents-list');
    const chatMessages = new El('div', 'chat-messages');

    const ctxCalls = [];
    const ctx = vm.createContext({
        document: {
            getElementById: id => byId.get(id) || null,
            createElement: tag => new El(tag),
            createTextNode: txt => ({ textContent: String(txt) }),
            addEventListener() {},
        },
        globalThis: null,
        isGuest: false,
        myNickname: 'alice',
        currentNoteId: 'TestNote',
        availableModels: [{ id: 'm-cloud', context_window: 128000 }],
        chatMessages,
        currentAssistantEl: null,
        currentAssistantDiv: null,
        currentAssistantText: '',
        addSystemMessage() {},
        fmtTime: () => '12-26 16:17',
        formatDurationMs: ms => `${ms}ms`,
        updateContextOverlay: (tok, win) => ctxCalls.push({ tok, win }),
        console,
    });
    ctx.globalThis = ctx;

    const stripImport = src => src.replace(/^\s*import\s+['"][^'"]+['"];\s*$/gm, '');
    vm.runInContext(stripImport(historySrc), ctx);
    vm.runInContext(stripImport(streamSrc), ctx);
    ctx.updateContextOverlay = (tok, win) => ctxCalls.push({ tok, win });

    return { ctx, byId, popoverLabel, popoverCount, list, chatMessages, ctxCalls };
}

const dom = createMockDom();

// 7a. Singular vs plural header & row format
dom.ctx.updateOnlineAgents([
    { name: 'weather', workspace: 'mini', status: 'idle', allow_others: false, allow_ai: true, queue_len: 0 },
]);
assert.strictEqual(dom.popoverLabel.textContent, 'Agent');
assert.strictEqual(dom.popoverCount.textContent, '1');
assert.strictEqual(dom.list.children[0].children[0].textContent, '🟢 weather (mini) · only you · AI');

dom.ctx.updateOnlineAgents([
    { name: 'weather', workspace: 'mini', status: 'busy', allow_others: true, allow_ai: true, queue_len: 2 },
    { name: 'lab', workspace: 'ops', status: 'idle', allow_others: true, allow_ai: false, queue_len: 0 },
]);
assert.strictEqual(dom.popoverLabel.textContent, 'Agents');
assert.strictEqual(dom.popoverCount.textContent, '2');
assert.strictEqual(dom.list.children[0].children[0].textContent, '🟡 weather (mini) · +2 queued · shared · AI');

dom.ctx.updateOnlineAgents([]);
assert.strictEqual(dom.popoverLabel.textContent, 'Agents');
assert.strictEqual(dom.popoverCount.textContent, '0');
assert.strictEqual(dom.list.children[0].textContent, 'No agents online');

// 7b. replayHistory: 🖥 prefix, legacy (TUI), no double-prefix, and context overlay isolation
dom.ctx.replayHistory([
    { role: 'assistant', nickname: 'ᚱᚢᚾᛖ', content: 'cloud', model: 'm-cloud', context_tokens: 100, is_remote_agent: false },
    { role: 'assistant', nickname: 'weather (mini)', content: 'new', model: 'openrouter/auto', thinking: 'low', context_tokens: 999, is_remote_agent: true },
    { role: 'assistant', nickname: 'weather (TUI)', content: 'old', model: 'openrouter/auto', context_tokens: 888, is_remote_agent: true },
    { role: 'assistant', nickname: '🖥 weather (mini)', content: 'prefixed', model: 'openrouter/auto', context_tokens: 777, is_remote_agent: true },
]);
const msgSenders = dom.chatMessages.children.map(d => d.querySelector('.sender').children[0].textContent);
assert.deepStrictEqual(msgSenders, ['ᚱ', '🖥 weather (mini)', '🖥 weather (TUI)', '🖥 weather (mini)']);
assert.deepStrictEqual(dom.ctxCalls, [{ tok: 100, win: 128000 }], 'replayHistory must restore context overlay from last non-remote-agent message only');

// 7c. Live streaming: appendToLastAssistant & attachMetaToLastAssistant skip context overlay for remote agents
dom.chatMessages.children = [];
dom.ctx.currentAssistantEl = null;
dom.ctx.currentAssistantDiv = null;
dom.ctx.appendToLastAssistant('hi', 'weather (mini)', true);
assert.strictEqual(
    dom.chatMessages.children[0].querySelector('.sender').children[0].textContent,
    '🖥 weather (mini)'
);
const beforeCalls = dom.ctxCalls.length;
dom.ctx.attachMetaToLastAssistant('openrouter/auto', 10, 5, 500, 128000, 1, 0, 'low', 120, true);
assert.strictEqual(dom.ctxCalls.length, beforeCalls, 'remote agent meta must not update context overlay');

console.log('remote_agent_ui_check: ALL PASSED');
