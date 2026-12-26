import './state.js';
globalThis.replayHistory = function replayHistory(messages) {
    if (!messages || messages.length === 0) return;
    addSystemMessage('── archived ──');
    for (const m of messages) {
        if (m.role === 'user') {
            // Render history user message with original timestamp
            const isMe = m.nickname === myNickname;
            const div = document.createElement('div');
            div.className = `chat-msg ${isMe ? 'user' : 'other'}`;
            const sender = document.createElement('div');
            sender.className = 'sender';
            const nameSpan = document.createElement('span');
            nameSpan.className = 'sender-name';
            nameSpan.append(runeIcon('user'), document.createTextNode(isMe ? `${m.nickname} (you)` : m.nickname));
            const timeSpan = document.createElement('span');
            timeSpan.className = 'msg-time';
            timeSpan.textContent = fmtTime(m.created_at || null);
            sender.appendChild(nameSpan);
            sender.appendChild(timeSpan);
            const body = document.createElement('div');
            body.className = 'body';
            body.textContent = m.content;
            div.appendChild(sender);
            div.appendChild(body);
            chatMessages.appendChild(div);
        } else if (m.role === 'assistant') {
            // Render as completed assistant message
            const div = document.createElement('div');
            div.className = 'chat-msg assistant';
            const sender = document.createElement('div');
            sender.className = 'sender';
            const nameSpan = document.createElement('span');
            nameSpan.textContent = m.is_worker
                ? (m.nickname && m.nickname.startsWith('🖥') ? m.nickname : `🖥 ${m.nickname || 'agent'}`)
                : ((m.nickname && m.nickname !== 'ᚱᚢᚾᛖ') ? m.nickname : 'ᚱ');
            sender.appendChild(nameSpan);
            // Model in header
            if (m.model) {
                const meta = document.createElement('span');
                meta.className = 'msg-meta';
                meta.textContent = (m.thinking && m.thinking !== 'off') ? `${m.model} ${m.thinking}` : m.model;
                sender.appendChild(meta);
            }
            const timeSpan = document.createElement('span');
            timeSpan.className = 'msg-time';
            timeSpan.textContent = fmtTime(m.created_at || null);
            sender.appendChild(timeSpan);
            const body = document.createElement('div');
            body.className = 'body';
            if (typeof marked !== 'undefined') {
                body.replaceChildren(markdownFragment(m.content));
                renderChatMath(body);
                if (typeof renderMermaidBlocks === 'function') renderMermaidBlocks(body);
                if (typeof attachCodeCopyButtons === 'function') attachCodeCopyButtons(body);
            } else {
                body.textContent = m.content;
            }
            // Run stats at message tail
            const totalTok = (m.tokens_in||0) + (m.tokens_out||0);
            if (m.steps || totalTok || m.tool_calls || m.duration_ms) {
                const stats = document.createElement('div');
                stats.className = 'run-stats';
                const durStr = m.duration_ms ? ` · ${formatDurationMs(m.duration_ms)}` : '';
                stats.textContent = `${m.steps||0} steps · ${totalTok} tokens · ${m.tool_calls||0} tool calls${durStr}`;
                body.appendChild(stats);
            }
            div.appendChild(sender);
            div.appendChild(body);
            chatMessages.appendChild(div);
        } else if (m.role === 'system') {
            addSystemMessage(m.content);
        }
    }
    addSystemMessage('── current ──');
    chatMessages.scrollTop = chatMessages.scrollHeight;

    // Restore context overlay from the last non-worker assistant message that has context_tokens (Q1)
    const lastWithCtx = [...messages].reverse().find(
        m => m.role === 'assistant' && !m.is_worker && m.context_tokens != null && m.model
    );
    if (lastWithCtx) {
        const modelEntry = availableModels.find(m => m.id === lastWithCtx.model);
        if (modelEntry && modelEntry.context_window) {
            updateContextOverlay(lastWithCtx.context_tokens, modelEntry.context_window);
        }
    }
};

globalThis.renderChatMath = function renderChatMath(el) {
    if (typeof renderMathInElement !== 'undefined') {
        renderMathInElement(el, {
            delimiters: [
                {left: '$$', right: '$$', display: true},
                {left: '$', right: '$', display: false},
                {left: '\\(', right: '\\)', display: false},
                {left: '\\[', right: '\\]', display: true}
            ],
            throwOnError: false
        });
    }
};

let currentOnlineUsers = [];

function renderOnlineUsersList(users) {
    const listEl = document.getElementById('online-users-list');
    if (!listEl) return;
    listEl.innerHTML = '';

    if (!users || users.length === 0) {
        const emptyLi = document.createElement('li');
        emptyLi.className = 'online-user-empty';
        emptyLi.textContent = 'No users online';
        listEl.appendChild(emptyLi);
        return;
    }

    // Sort users alphabetically
    const sorted = [...users].sort((a, b) => a.localeCompare(b));
    for (const user of sorted) {
        const li = document.createElement('li');
        li.className = 'online-user-item';

        const dot = document.createElement('span');
        dot.className = 'online-user-dot';
        dot.setAttribute('aria-hidden', 'true');

        const nameSpan = document.createElement('span');
        nameSpan.className = 'online-user-name';
        const isMe = user && myNickname && user === myNickname;
        nameSpan.textContent = isMe ? `${user} (you)` : user;
        if (isMe) {
            li.classList.add('me');
        }

        li.appendChild(dot);
        li.appendChild(nameSpan);
        listEl.appendChild(li);
    }
}
globalThis.renderOnlineUsersList = renderOnlineUsersList;

function updateOnlineCount(count, users) {
    const safeCount = count ?? (Array.isArray(users) ? users.length : 0);
    const el = document.getElementById('online-count');
    if (el) el.textContent = safeCount;
    const popoverCount = document.getElementById('online-users-popover-count');
    if (popoverCount) popoverCount.textContent = safeCount;

    if (Array.isArray(users)) {
        currentOnlineUsers = [...users];
        renderOnlineUsersList(currentOnlineUsers);
    }
}
globalThis.updateOnlineCount = updateOnlineCount;

function toggleOnlineUsers() {
    const popover = document.getElementById('online-users-popover');
    if (!popover) return;
    const isHidden = popover.classList.toggle('hidden');
    const btn = document.getElementById('btn-online-users');
    if (btn) {
        btn.setAttribute('aria-expanded', String(!isHidden));
    }
}
globalThis.toggleOnlineUsers = toggleOnlineUsers;

function closeOnlineUsers() {
    const popover = document.getElementById('online-users-popover');
    if (popover && !popover.classList.contains('hidden')) {
        popover.classList.add('hidden');
        const btn = document.getElementById('btn-online-users');
        if (btn) btn.setAttribute('aria-expanded', 'false');
    }
}
globalThis.closeOnlineUsers = closeOnlineUsers;

function updateOnlineWorkers(workers) {
    const list = Array.isArray(workers) ? workers : [];
    globalThis.onlineWorkers = list;
    const wrapper = document.getElementById('online-workers-wrapper');
    const guest = typeof isGuest !== 'undefined' && isGuest;
    if (wrapper) {
        wrapper.classList.toggle('hidden', guest || list.length === 0);
    }
    const countEl = document.getElementById('online-workers-count');
    if (countEl) countEl.textContent = String(list.length);
    const popoverLabel = document.getElementById('online-workers-popover-label');
    if (popoverLabel) popoverLabel.textContent = list.length === 1 ? 'Agent' : 'Agents';
    const popoverCount = document.getElementById('online-workers-popover-count');
    if (popoverCount) popoverCount.textContent = String(list.length);

    const ul = document.getElementById('online-workers-list');
    if (!ul) return;
    ul.replaceChildren();
    if (list.length === 0) {
        const li = document.createElement('li');
        li.className = 'online-user-empty';
        li.textContent = 'No agents online';
        ul.appendChild(li);
        return;
    }
    list.forEach(w => {
        const li = document.createElement('li');
        li.className = 'online-user-item';
        const header = document.createElement('div');
        const statusEmoji = w.status === 'busy' ? '🟡' : '🟢';
        const vis = w.allow_others ? 'shared' : 'only you';
        const ai = w.allow_ai ? ' · AI' : '';
        const q = w.queue_len > 0 ? ` · +${w.queue_len} queued` : '';
        header.textContent = `${statusEmoji} ${w.name} (${w.workspace})${q} · ${vis}${ai}`;
        li.appendChild(header);
        if (w.description) {
            const desc = document.createElement('div');
            desc.style.cssText = 'font-size:11px;opacity:0.75;';
            desc.textContent = w.description;
            li.appendChild(desc);
        }
        if (Array.isArray(w.my_queued_items) && w.my_queued_items.length > 0) {
            w.my_queued_items.forEach(item => {
                const qRow = document.createElement('div');
                qRow.style.cssText = 'display:flex;justify-content:space-between;align-items:center;font-size:11px;margin-top:4px;gap:6px;';
                const qText = document.createElement('span');
                qText.textContent = `#${item.position} ${item.prompt_preview}`;
                const cancelBtn = document.createElement('button');
                cancelBtn.type = 'button';
                cancelBtn.textContent = 'Cancel';
                cancelBtn.style.cssText = 'font-size:11px;padding:1px 6px;cursor:pointer;';
                cancelBtn.addEventListener('click', async () => {
                    if (!currentNoteId) return;
                    const res = await fetch(
                        `/api/notes/${encodeURIComponent(currentNoteId)}/workers/${encodeURIComponent(w.name)}/queue/${encodeURIComponent(item.task_id)}`,
                        { method: 'DELETE', credentials: 'same-origin' }
                    );
                    if (!res.ok) {
                        const err = await res.json().catch(() => ({}));
                        addSystemMessage(err.error || 'Failed to cancel queued task');
                    }
                });
                qRow.append(qText, cancelBtn);
                li.appendChild(qRow);
            });
        }
        ul.appendChild(li);
    });
}
globalThis.updateOnlineWorkers = updateOnlineWorkers;

function toggleOnlineWorkers() {
    const popover = document.getElementById('online-workers-popover');
    if (!popover) return;
    const isHidden = popover.classList.toggle('hidden');
    const btn = document.getElementById('btn-online-workers');
    if (btn) btn.setAttribute('aria-expanded', String(!isHidden));
}
globalThis.toggleOnlineWorkers = toggleOnlineWorkers;
