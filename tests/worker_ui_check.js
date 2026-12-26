// Offline mock check for Rune Web UI remote TUI worker integration.
// Run with: node tests/worker_ui_check.js
const assert = require('assert');
const fs = require('fs');
const path = require('path');

const webDir = path.join(__dirname, '..', 'web', 'js');

// 1. Regression guard: EventSource MUST subscribe to `workers_update`.
const sseSrc = fs.readFileSync(path.join(webDir, 'sse.js'), 'utf8');
assert(
    sseSrc.includes("'workers_update'"),
    'web/js/sse.js eventTypes is missing workers_update'
);

// 2. Verify sse-events.js dispatches workers_update and passes nickname/is_worker.
const sseEventsSrc = fs.readFileSync(path.join(webDir, 'sse-events.js'), 'utf8');
assert(sseEventsSrc.includes("case 'workers_update':"));
assert(sseEventsSrc.includes('updateOnlineWorkers(msg.workers)'));
assert(sseEventsSrc.includes('msg.nickname'));
assert(sseEventsSrc.includes('msg.is_worker'));

// 3. Verify chat-history.js excludes is_worker from context overlay restore, prefixes 🖥, and renders AI badge.
const historySrc = fs.readFileSync(path.join(webDir, 'chat-history.js'), 'utf8');
assert(historySrc.includes('!m.is_worker'));
assert(historySrc.includes('my_queued_items'));
assert(historySrc.includes('w.allow_ai'));
assert(historySrc.includes('🖥 ${m.nickname'));

// 4. Verify chat-stream.js skips context overlay when isWorker is true and prefixes 🖥.
const streamSrc = fs.readFileSync(path.join(webDir, 'chat-stream.js'), 'utf8');
assert(streamSrc.includes('!isWorker && ctxWindow && ctxWindow > 0'));
assert(streamSrc.includes('🖥 ${nickname'));

// 5. Verify autocomplete.js triggers on line-start `!`.
const acSrc = fs.readFileSync(path.join(webDir, 'autocomplete.js'), 'utf8');
assert(acSrc.includes('/^!([a-zA-Z0-9._-]*)$/'));
assert(acSrc.includes("activeTrigger === '!'"));

// 6. Verify chat.js disables Stop button for unauthorized users.
const chatSrc = fs.readFileSync(path.join(webDir, 'chat.js'), 'utf8');
assert(chatSrc.includes('btn.disabled = !canCancel'));

console.log('worker_ui_check: ALL PASSED');
