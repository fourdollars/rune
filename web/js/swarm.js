import './state.js';
import { api } from './api.js';

const SWARM_KINDS = ['all', 'brief', 'update', 'question', 'review', 'handoff', 'final'];
let activeSwarmId = null;
let activeSwarmTab = 'board';
let activeKindFilter = 'all';
let activeAgentFilter = 'all';
const swarmMessagesById = new Map(); // swarm_id -> SwarmMessage[]
const swarmLastSeqById = new Map(); // swarm_id -> number
const swarmTasksById = new Map(); // swarm_id -> SwarmTaskRecord[]

function canControlSwarm(swarm) {
    if (!swarm || isGuest) return false;
    return isAdmin || swarm.root_caller === myNickname;
}

function formatSwarmTokens(n) {
    const val = Number(n || 0);
    if (val >= 1000) return `${(val / 1000).toFixed(1)}k`;
    return String(val);
}

function formatSwarmTime(ts) {
    if (!ts) return '';
    try {
        const d = new Date(ts * 1000);
        return d.toTimeString().slice(0, 8);
    } catch {
        return '';
    }
}

function stripLocalPrefix(name) {
    if (!name) return '';
    return name.startsWith('local:') ? name.slice(6) : name;
}

function formatSwarmActor(rawName, senderType = null) {
    if (!rawName || rawName === '*') return 'all';
    if (rawName === 'cloud_ai' || rawName === 'rune' || senderType === 'cloud_ai') {
        return 'ᚱ Rune';
    }
    if (senderType === 'remote_agent') {
        return `🖥 ${rawName}`;
    }
    if (senderType === 'mcp_agent') {
        return `🔌 ${stripLocalPrefix(rawName)}`;
    }
    if (senderType === 'system' || rawName === 'system') {
        return '⚙ system';
    }
    return stripLocalPrefix(rawName);
}

function inferRecipientDisplay(rawName, messages) {
    if (!rawName || rawName === '*') return 'all';
    if (rawName === 'cloud_ai' || rawName === 'rune') return 'ᚱ Rune';
    if (rawName === 'system') return '⚙ system';
    const match = messages.find(m => m.sender_name === rawName && m.sender_type);
    if (match) return formatSwarmActor(rawName, match.sender_type);
    return `🖥 ${stripLocalPrefix(rawName)}`;
}

globalThis.updateSwarmHeaderButton = function updateSwarmHeaderButton() {
    const wrapper = document.getElementById('swarm-board-wrapper');
    const countEl = document.getElementById('swarm-active-count');
    if (!wrapper || !countEl) return;
    const list = Array.isArray(swarms) ? swarms : [];
    const activeCount = list.filter(s => s.status === 'running').length;
    countEl.textContent = String(activeCount);
    wrapper.classList.toggle('hidden', swarmEnabled === false || list.length === 0);
};

function isSwarmVisibleInChat(swarm) {
    if (!swarm || !swarm.id) return false;
    if (swarm.session_id && swarm.session_id !== currentSessionId) return false;
    return !swarm.archived || swarm.status === 'running';
}

globalThis.fetchSwarms = async function fetchSwarms(noteId = currentNoteId) {
    if (!noteId || swarmEnabled === false) return;
    try {
        const res = await api(`notes/${encodeURIComponent(noteId)}/swarms`, undefined, 'GET');
        if (res && res.ok && Array.isArray(res.swarms)) {
            swarms = res.swarms;
            updateSwarmHeaderButton();
            const container = (typeof chatMessages !== 'undefined' && chatMessages)
                ? chatMessages
                : document.getElementById('chat-messages');
            const visibleIds = new Set();
            res.swarms
                .filter(isSwarmVisibleInChat)
                .forEach(s => {
                    visibleIds.add(s.id);
                    upsertSwarmChatCard(s);
                });
            if (container) {
                container.querySelectorAll('.swarm-chat-card').forEach(el => {
                    if (!visibleIds.has(el.dataset.swarmId)) el.remove();
                });
            }
            const modal = document.getElementById('swarm-modal');
            if (modal && !modal.classList.contains('hidden')) {
                renderSwarmSelector();
                renderSwarmFooter();
                if (activeSwarmId) {
                    hydrateSwarmMessages(activeSwarmId);
                    hydrateSwarmTasks(activeSwarmId);
                }
            }
        }
    } catch (e) {
        console.warn('Failed to fetch swarms:', e);
    }
};

globalThis.resetSwarmStateForNote = function resetSwarmStateForNote() {
    swarms = [];
    activeSwarmId = null;
    swarmMessagesById.clear();
    swarmLastSeqById.clear();
    swarmTasksById.clear();
    updateSwarmHeaderButton();
};

globalThis.upsertSwarmChatCard = function upsertSwarmChatCard(swarm) {
    const container = (typeof chatMessages !== 'undefined' && chatMessages)
        ? chatMessages
        : document.getElementById('chat-messages');
    if (!swarm || !swarm.id || !container) return;
    if (!isSwarmVisibleInChat(swarm)) {
        const existing = container.querySelector(`.swarm-chat-card[data-swarm-id="${CSS.escape(swarm.id)}"]`);
        if (existing) existing.remove();
        return;
    }

    let card = container.querySelector(`.swarm-chat-card[data-swarm-id="${CSS.escape(swarm.id)}"]`);
    if (!card) {
        card = document.createElement('div');
        card.className = 'swarm-chat-card';
        card.dataset.swarmId = swarm.id;
        container.appendChild(card);
        container.scrollTop = container.scrollHeight;
    }

    card.dataset.status = swarm.status || 'running';
    card.replaceChildren();

    const head = document.createElement('div');
    head.className = 'swarm-card-head';
    const titleWrap = document.createElement('div');
    titleWrap.className = 'swarm-card-title-wrap';
    const title = document.createElement('strong');
    title.className = 'swarm-card-title';
    title.textContent = `🐝 Swarm #${swarm.id.slice(0, 6)}`;
    const pill = document.createElement('span');
    pill.className = `swarm-status-pill status-${swarm.status || 'running'}`;
    pill.textContent = swarm.status || 'running';
    titleWrap.append(title, pill);
    const goal = document.createElement('span');
    goal.className = 'swarm-card-goal';
    goal.textContent = swarm.goal || '';
    head.append(titleWrap, goal);

    const meta = document.createElement('div');
    meta.className = 'swarm-card-meta';
    const taskPart = swarm.task_count > 0 ? `${swarm.task_count - (swarm.active_task_count || 0)}/${swarm.task_count} tasks · ` : '';
    meta.textContent = `${taskPart}${swarm.message_count || 0} msgs · ${formatSwarmTokens(swarm.tokens_used)} / ${formatSwarmTokens(swarm.token_budget)} tokens`;

    const actions = document.createElement('div');
    actions.className = 'swarm-card-actions';

    const viewBtn = document.createElement('button');
    viewBtn.type = 'button';
    viewBtn.className = 'btn-secondary btn-sm';
    viewBtn.dataset.action = 'open-swarm-board';
    viewBtn.dataset.swarmId = swarm.id;
    viewBtn.textContent = 'View Board';
    actions.appendChild(viewBtn);

    if (swarm.status === 'running' && canControlSwarm(swarm)) {
        const stopBtn = document.createElement('button');
        stopBtn.type = 'button';
        stopBtn.className = 'btn-danger btn-sm';
        stopBtn.dataset.action = 'cancel-swarm';
        stopBtn.dataset.swarmId = swarm.id;
        stopBtn.textContent = '■ Stop Swarm';
        actions.appendChild(stopBtn);
    }

    card.append(head, meta, actions);
};

globalThis.handleSwarmUpdated = function handleSwarmUpdated(msg) {
    if (!msg || !msg.swarm) return;
    if (msg.note_id && msg.note_id !== currentNoteId) return;
    const sw = msg.swarm;
    const list = Array.isArray(swarms) ? [...swarms] : [];
    const idx = list.findIndex(s => s.id === sw.id);
    if (idx >= 0) {
        list[idx] = sw;
    } else {
        list.unshift(sw);
    }
    swarms = list;
    updateSwarmHeaderButton();
    upsertSwarmChatCard(sw);

    const modal = document.getElementById('swarm-modal');
    if (modal && !modal.classList.contains('hidden')) {
        renderSwarmSelector();
        if (activeSwarmId === sw.id) {
            renderSwarmFooter();
            hydrateSwarmTasks(sw.id);
        }
    }
};

globalThis.handleSwarmMessage = function handleSwarmMessage(msg) {
    if (!msg || !msg.message) return;
    if (msg.note_id && msg.note_id !== currentNoteId) return;
    const m = msg.message;
    const list = swarmMessagesById.get(m.swarm_id) || [];
    if (list.some(existing => existing.seq === m.seq)) return;
    list.push(m);
    list.sort((a, b) => a.seq - b.seq);
    swarmMessagesById.set(m.swarm_id, list);
    const prevSeq = swarmLastSeqById.get(m.swarm_id) || 0;
    if (m.seq > prevSeq) swarmLastSeqById.set(m.swarm_id, m.seq);

    const modal = document.getElementById('swarm-modal');
    if (modal && !modal.classList.contains('hidden') && activeSwarmId === m.swarm_id) {
        renderSwarmAgentFilter();
        renderSwarmMessages();
    }
};

async function hydrateSwarmMessages(swarmId) {
    if (!currentNoteId || !swarmId) return;
    const afterSeq = swarmLastSeqById.get(swarmId) || 0;
    try {
        const res = await api(
            `notes/${encodeURIComponent(currentNoteId)}/swarms/${encodeURIComponent(swarmId)}/messages?after_seq=${afterSeq}&limit=500`,
            undefined,
            'GET'
        );
        if (res && res.ok) {
            if (res.swarm) {
                handleSwarmUpdated({ note_id: currentNoteId, swarm: res.swarm });
            }
            if (Array.isArray(res.messages)) {
                res.messages.forEach(m => handleSwarmMessage({ note_id: currentNoteId, message: m }));
            }
        }
    } catch (e) {
        console.warn('Failed to load swarm messages:', e);
    }
}

function renderSwarmSelector() {
    const select = document.getElementById('swarm-modal-select');
    if (!select) return;
    const list = Array.isArray(swarms) ? swarms : [];
    select.replaceChildren();
    if (list.length === 0) {
        const opt = document.createElement('option');
        opt.value = '';
        opt.textContent = 'No swarms in this note';
        select.appendChild(opt);
        return;
    }
    list.forEach(s => {
        const opt = document.createElement('option');
        opt.value = s.id;
        const archTag = s.archived ? ' · archived' : '';
        opt.textContent = `Swarm #${s.id.slice(0, 6)} (${s.status}${archTag}) — ${(s.goal || '').slice(0, 40)}`;
        if (s.id === activeSwarmId) opt.selected = true;
        select.appendChild(opt);
    });
}

function renderSwarmKindFilters() {
    const container = document.getElementById('swarm-kind-filters');
    if (!container) return;
    container.replaceChildren();
    SWARM_KINDS.forEach(kind => {
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.className = 'btn-secondary btn-chip' + (activeKindFilter === kind ? ' active' : '');
        btn.dataset.action = 'filter-swarm-kind';
        btn.dataset.kind = kind;
        btn.textContent = kind;
        container.appendChild(btn);
    });
}

function renderSwarmAgentFilter() {
    const select = document.getElementById('swarm-agent-filter');
    if (!select) return;
    const msgs = swarmMessagesById.get(activeSwarmId) || [];
    const names = new Set();
    msgs.forEach(m => {
        if (m.sender_name) names.add(m.sender_name);
        if (m.recipient && m.recipient !== '*') names.add(m.recipient);
    });
    select.replaceChildren();
    const allOpt = document.createElement('option');
    allOpt.value = 'all';
    allOpt.textContent = 'All agents';
    select.appendChild(allOpt);
    [...names].sort().forEach(n => {
        const opt = document.createElement('option');
        opt.value = n;
        opt.textContent = inferRecipientDisplay(n, msgs);
        if (activeAgentFilter === n) opt.selected = true;
        select.appendChild(opt);
    });
}

function renderSwarmMessages() {
    const container = document.getElementById('swarm-messages-list');
    if (!container) return;
    const nearBottom = container.scrollHeight - container.scrollTop - container.clientHeight < 64;
    container.replaceChildren();

    const allMsgs = swarmMessagesById.get(activeSwarmId) || [];
    const msgs = allMsgs.filter(m => {
        if (activeKindFilter !== 'all' && m.kind !== activeKindFilter) return false;
        if (activeAgentFilter !== 'all' && m.sender_name !== activeAgentFilter && m.recipient !== activeAgentFilter) {
            return false;
        }
        return true;
    });

    if (msgs.length === 0) {
        const empty = document.createElement('div');
        empty.className = 'swarm-empty';
        empty.textContent = 'No messages match the current filter.';
        container.appendChild(empty);
        return;
    }

    msgs.forEach(m => {
        const row = document.createElement('div');
        row.className = `swarm-msg-row sender-${m.sender_type || 'system'}`;

        const head = document.createElement('div');
        head.className = 'swarm-msg-head';

        const seq = document.createElement('span');
        seq.className = 'swarm-msg-seq';
        seq.textContent = `#${m.seq}`;

        const fromSpan = document.createElement('span');
        fromSpan.className = 'swarm-actor';
        fromSpan.textContent = formatSwarmActor(m.sender_name, m.sender_type);

        const arrow = document.createElement('span');
        arrow.className = 'swarm-route-arrow';
        arrow.textContent = '→';

        const toSpan = document.createElement('span');
        toSpan.className = 'swarm-actor';
        toSpan.textContent = inferRecipientDisplay(m.recipient, allMsgs);

        const badge = document.createElement('span');
        badge.className = `swarm-kind-badge kind-${m.kind}`;
        badge.textContent = m.kind;

        const time = document.createElement('span');
        time.className = 'swarm-msg-time';
        time.textContent = formatSwarmTime(m.created_at);

        head.append(seq, fromSpan, arrow, toSpan, badge, time);

        const body = document.createElement('div');
        body.className = 'swarm-msg-body';
        if (typeof marked !== 'undefined' && typeof markdownFragment === 'function') {
            body.replaceChildren(markdownFragment(m.content || ''));
            if (typeof renderChatMath === 'function') renderChatMath(body);
            if (typeof renderMermaidBlocks === 'function') renderMermaidBlocks(body);
            if (typeof attachCodeCopyButtons === 'function') attachCodeCopyButtons(body);
        } else {
            body.textContent = m.content || '';
        }

        row.append(head, body);

        if (m.artifact_ref) {
            const artBtn = document.createElement('button');
            artBtn.type = 'button';
            artBtn.className = 'swarm-artifact-chip';
            artBtn.dataset.action = 'open-swarm-artifact';
            artBtn.dataset.filename = m.artifact_ref;
            artBtn.textContent = `📎 ${m.artifact_ref}`;
            row.appendChild(artBtn);
        }

        container.appendChild(row);
    });

    if (nearBottom) {
        container.scrollTop = container.scrollHeight;
    }
}

function renderSwarmFooter() {
    const stopBtn = document.getElementById('swarm-modal-stop-btn');
    const exportBtn = document.getElementById('swarm-modal-export-btn');
    const banner = document.getElementById('swarm-goal-banner');
    const statusEl = document.getElementById('swarm-goal-status');
    const goalTextEl = document.getElementById('swarm-goal-text');
    const goalStatsEl = document.getElementById('swarm-goal-stats');
    const sw = (Array.isArray(swarms) ? swarms : []).find(s => s.id === activeSwarmId);
    const controllable = Boolean(sw && canControlSwarm(sw));
    if (banner) {
        banner.classList.toggle('hidden', !sw);
        if (sw) {
            if (statusEl) {
                statusEl.className = `swarm-status-pill status-${sw.status || 'running'}`;
                statusEl.textContent = sw.status || 'running';
            }
            if (goalTextEl) goalTextEl.textContent = sw.goal || '';
            if (goalStatsEl) {
                goalStatsEl.textContent = `${formatSwarmTokens(sw.tokens_used)} / ${formatSwarmTokens(sw.token_budget)} tok · ${sw.message_count || 0} msgs`;
            }
        }
    }
    if (stopBtn) {
        stopBtn.classList.toggle('hidden', !(controllable && sw.status === 'running'));
        stopBtn.dataset.swarmId = sw ? sw.id : '';
    }
    if (exportBtn) {
        exportBtn.classList.toggle('hidden', !controllable);
        exportBtn.dataset.swarmId = sw ? sw.id : '';
    }
    const metaEl = document.getElementById('swarm-modal-meta');
    if (metaEl) {
        metaEl.textContent = 'Observer mode · Send prompts or replies in the main chat';
    }
}

async function hydrateSwarmTasks(swarmId) {
    if (!currentNoteId || !swarmId) return;
    try {
        const res = await api(
            `notes/${encodeURIComponent(currentNoteId)}/swarms/${encodeURIComponent(swarmId)}/tasks`,
            undefined,
            'GET'
        );
        if (res && res.ok && Array.isArray(res.tasks)) {
            swarmTasksById.set(swarmId, res.tasks);
            const countEl = document.getElementById('swarm-tasks-tab-count');
            if (countEl && activeSwarmId === swarmId) {
                countEl.textContent = String(res.tasks.length);
            }
            if (activeSwarmId === swarmId) {
                renderSwarmTasks();
            }
        }
    } catch (e) {
        console.warn('Failed to load swarm tasks:', e);
    }
}

function renderSwarmTasks() {
    const listEl = document.getElementById('swarm-tasks-list');
    if (!listEl) return;
    const tasks = swarmTasksById.get(activeSwarmId) || [];
    const sw = (Array.isArray(swarms) ? swarms : []).find(s => s.id === activeSwarmId);
    const countEl = document.getElementById('swarm-tasks-tab-count');
    if (countEl) countEl.textContent = String(tasks.length);

    listEl.replaceChildren();
    if (tasks.length === 0) {
        const empty = document.createElement('div');
        empty.className = 'swarm-empty';
        empty.textContent = 'No delegated tasks yet in this Swarm.';
        listEl.appendChild(empty);
    } else {
        tasks.forEach(t => {
            const row = document.createElement('div');
            row.className = 'swarm-task-row' + (t.depth >= 2 ? ' swarm-task-depth-2' : '');

            const agent = document.createElement('span');
            agent.className = 'swarm-task-agent';
            agent.textContent = `🖥 ${t.agent_name}`;

            const depthTag = document.createElement('span');
            depthTag.className = 'swarm-depth-tag';
            depthTag.textContent = `d${t.depth || 1}`;

            const status = document.createElement('span');
            status.className = `swarm-status-pill status-${t.status || 'queued'}`;
            status.textContent = t.status;

            const meta = document.createElement('span');
            meta.className = 'swarm-task-meta';
            const totalTok = (t.tokens_in || 0) + (t.tokens_out || 0);
            meta.textContent = `${formatSwarmTokens(totalTok)} tok`;

            row.append(agent, depthTag, status, meta);

            if (t.artifact_ref) {
                const art = document.createElement('button');
                art.type = 'button';
                art.className = 'swarm-artifact-chip';
                art.dataset.action = 'open-swarm-artifact';
                art.dataset.filename = t.artifact_ref;
                art.textContent = `📎 ${t.artifact_ref}`;
                row.appendChild(art);
            }

            if ((t.status === 'running' || t.status === 'queued') && canControlSwarm(sw)) {
                const cBtn = document.createElement('button');
                cBtn.type = 'button';
                cBtn.className = 'btn-danger btn-sm';
                cBtn.dataset.action = 'cancel-swarm-task';
                cBtn.dataset.swarmId = t.swarm_id;
                cBtn.dataset.taskId = t.task_id;
                cBtn.textContent = 'Cancel';
                row.appendChild(cBtn);
            }

            listEl.appendChild(row);
        });
    }

    const fill = document.getElementById('swarm-budget-fill');
    const label = document.getElementById('swarm-budget-label');
    if (fill && label && sw) {
        const used = Number(sw.tokens_used || 0);
        const budget = Number(sw.token_budget || 1);
        const pct = Math.min(100, Math.round((used / budget) * 100));
        fill.style.width = `${pct}%`;
        fill.classList.toggle('warn', pct >= 70 && pct < 90);
        fill.classList.toggle('danger', pct >= 90);
        label.textContent = `${formatSwarmTokens(used)} / ${formatSwarmTokens(budget)} tokens · Tasks: ${sw.task_count || tasks.length} / ${sw.max_tasks || 10}`;
    }
}

globalThis.switchSwarmTab = function switchSwarmTab(tab) {
    activeSwarmTab = tab === 'tasks' ? 'tasks' : 'board';
    const bBtn = document.getElementById('swarm-tab-btn-board');
    const tBtn = document.getElementById('swarm-tab-btn-tasks');
    const bPanel = document.getElementById('swarm-panel-board');
    const tPanel = document.getElementById('swarm-panel-tasks');
    const isTasks = activeSwarmTab === 'tasks';
    if (bBtn) { bBtn.classList.toggle('active', !isTasks); bBtn.setAttribute('aria-selected', String(!isTasks)); }
    if (tBtn) { tBtn.classList.toggle('active', isTasks); tBtn.setAttribute('aria-selected', String(isTasks)); }
    if (bPanel) bPanel.classList.toggle('hidden', isTasks);
    if (tPanel) tPanel.classList.toggle('hidden', !isTasks);
    if (isTasks && activeSwarmId) {
        hydrateSwarmTasks(activeSwarmId);
    }
};

globalThis.cancelSwarmTask = async function cancelSwarmTask(swarmId, taskId) {
    if (!currentNoteId || !swarmId || !taskId) return;
    try {
        await api(
            `notes/${encodeURIComponent(currentNoteId)}/swarms/${encodeURIComponent(swarmId)}/tasks/${encodeURIComponent(taskId)}/cancel`,
            {},
            'POST'
        );
        await hydrateSwarmTasks(swarmId);
    } catch (e) {
        console.warn('Failed to cancel swarm task:', e);
    }
};

globalThis.showSwarmModal = async function showSwarmModal(swarmId = null) {
    const modal = document.getElementById('swarm-modal');
    if (!modal) return;
    await fetchSwarms(currentNoteId);
    const list = Array.isArray(swarms) ? swarms : [];
    activeSwarmId = swarmId || (activeSwarmId && list.some(s => s.id === activeSwarmId) ? activeSwarmId : (list[0]?.id || null));
    activeKindFilter = 'all';
    activeAgentFilter = 'all';
    switchSwarmTab(activeSwarmTab);
    renderSwarmSelector();
    renderSwarmKindFilters();
    renderSwarmAgentFilter();
    renderSwarmMessages();
    renderSwarmTasks();
    renderSwarmFooter();
    modal.classList.remove('hidden');
    if (activeSwarmId) {
        await Promise.all([hydrateSwarmMessages(activeSwarmId), hydrateSwarmTasks(activeSwarmId)]);
    }
};

globalThis.hideSwarmModal = function hideSwarmModal() {
    const modal = document.getElementById('swarm-modal');
    if (modal) modal.classList.add('hidden');
};

globalThis.selectSwarmInModal = async function selectSwarmInModal(swarmId) {
    activeSwarmId = swarmId || null;
    activeAgentFilter = 'all';
    renderSwarmAgentFilter();
    renderSwarmMessages();
    renderSwarmTasks();
    renderSwarmFooter();
    if (activeSwarmId) {
        await Promise.all([hydrateSwarmMessages(activeSwarmId), hydrateSwarmTasks(activeSwarmId)]);
    }
};

globalThis.filterSwarmKind = function filterSwarmKind(kind) {
    activeKindFilter = kind || 'all';
    renderSwarmKindFilters();
    renderSwarmMessages();
};

globalThis.filterSwarmAgent = function filterSwarmAgent(agentName) {
    activeAgentFilter = agentName || 'all';
    renderSwarmMessages();
};

globalThis.cancelSwarm = async function cancelSwarm(swarmId) {
    if (!currentNoteId || !swarmId) return;
    try {
        const res = await api(
            `notes/${encodeURIComponent(currentNoteId)}/swarms/${encodeURIComponent(swarmId)}/cancel`,
            {},
            'POST'
        );
        if (res && res.ok && res.swarm) {
            handleSwarmUpdated({ note_id: currentNoteId, swarm: res.swarm });
        }
    } catch (e) {
        console.warn('Failed to cancel swarm:', e);
    }
};

globalThis.exportSwarm = async function exportSwarm(swarmId) {
    if (!currentNoteId || !swarmId) return;
    try {
        const res = await api(
            `notes/${encodeURIComponent(currentNoteId)}/swarms/${encodeURIComponent(swarmId)}/export`,
            {},
            'POST'
        );
        if (res && res.ok && res.filename) {
            hideSwarmModal();
            if (typeof switchFile === 'function') {
                switchFile(res.filename);
            }
        }
    } catch (e) {
        console.warn('Failed to export swarm report:', e);
    }
};

globalThis.openSwarmArtifact = function openSwarmArtifact(filename) {
    if (!filename) return;
    hideSwarmModal();
    if (typeof switchFile === 'function') {
        switchFile(filename);
    }
};

if (typeof document !== 'undefined') {
    document.addEventListener('change', (e) => {
        if (e.target && e.target.id === 'swarm-modal-select') {
            selectSwarmInModal(e.target.value);
        } else if (e.target && e.target.id === 'swarm-agent-filter') {
            filterSwarmAgent(e.target.value);
        }
    });
}
