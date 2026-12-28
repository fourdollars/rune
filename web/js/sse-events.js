import './state.js';
globalThis.handleMessage = function handleMessage(msg) {
    switch (msg.type) {
        case 'file_content':
            // Only accept file_content SSE for current note + current file
            // (these come from file mutations like AI edits, not from file/switch)
            if (msg.note_id && msg.note_id !== currentNoteId) break;
            if (msg.filename !== currentFilename) break;
            // If the user has unsaved local edits, the incoming content is a stale
            // echo of a previous save — discard it to prevent deleted/typed chars
            // from reappearing. Remote updates from other users are still applied
            // because they arrive when the user is idle (editorDirty === false).
            if (editorDirty) break;
            specContent = msg.content;
            setEditorValue(msg.content);
            if (showPreview) renderPreview();
            break;
        case 'session_list':
            if (msg.note_id && msg.note_id === currentNoteId) {
                sessions = (Array.isArray(msg.sessions) && msg.sessions.length > 0) ? msg.sessions : ['main'];
                if (!sessions.includes('main')) sessions.unshift('main');
                if (Array.isArray(msg.sessions_meta)) {
                    sessionsMeta = msg.sessions_meta;
                }
                updateSessionButton();
                const sessionModal = document.getElementById('session-modal');
                if (sessionModal && !sessionModal.classList.contains('hidden')) {
                    renderSessionModal(document.getElementById('session-modal-search-input')?.value || '');
                }
            }
            break;
        case 'chat_message': {
            const msgSess = msg.session_id || 'main';
            if (!sessions.includes(msgSess)) {
                sessions.push(msgSess);
            }
            if (!Array.isArray(sessionsMeta)) {
                sessionsMeta = [];
            }
            let meta = sessionsMeta.find(m => m.session_id === msgSess);
            if (!meta) {
                meta = { session_id: msgSess, note_id: currentNoteId };
                sessionsMeta.push(meta);
            }
            if (msg.session_title && !meta.title) {
                meta.title = msg.session_title;
            } else if (!meta.title && msg.nickname && msgSess.startsWith('user:')) {
                // For 1-on-1 user sessions, fallback to sender nickname if available and not a raw user ID
                const match = msg.nickname.match(/\(([^)]+)\)/);
                if (match && match[1]) {
                    meta.title = match[1].trim();
                } else if (msg.nickname.startsWith('line:')) {
                    const name = msg.nickname.slice(5).trim();
                    if (name && !name.startsWith('U')) {
                        meta.title = name;
                    }
                }
            }
            if (msgSess === currentSessionId) {
                addChatMessage(msg.nickname, msg.content);
            } else {
                if (typeof unreadSessions !== 'undefined' && unreadSessions && unreadSessions.add) {
                    unreadSessions.add(msgSess);
                }
            }
            updateSessionButton();
            const sessionModal = document.getElementById('session-modal');
            if (sessionModal && !sessionModal.classList.contains('hidden')) {
                renderSessionModal(document.getElementById('session-modal-search-input')?.value || '');
            }
            break;
        }
        case 'chat_token': {
            const tokenSess = msg.session_id || 'main';
            if (getSessionStatus(tokenSess) !== 'typing') {
                setSessionStatus(tokenSess, 'typing');
            }
            if (tokenSess === currentSessionId) {
                appendToLastAssistant(msg.content, msg.nickname || null, Boolean(msg.is_remote_agent));
            }
            break;
        }
        case 'chat_meta': {
            const metaSess = msg.session_id || 'main';
            if (metaSess === currentSessionId) {
                attachMetaToLastAssistant(msg.model, msg.tokens_in, msg.tokens_out, msg.context_tokens, msg.context_window, msg.steps, msg.tool_calls, msg.thinking, msg.duration_ms, Boolean(msg.is_remote_agent));
                if (msg.usage) {
                    providerUsage = msg.usage;
                    updateUsageIndicator();
                }
            }
            break;
        }
        case 'chat_done': {
            if (!msg.session_id) {
                if (typeof sessionStatuses !== 'undefined' && sessionStatuses instanceof Map) {
                    sessionStatuses.clear();
                }
                setSessionStatus(currentSessionId || 'main', 'idle');
                finalizeAssistantMessage();
                removeAllApprovalButtons();
                break;
            }
            const doneSess = msg.session_id;
            setSessionStatus(doneSess, 'idle');
            if (doneSess === currentSessionId) {
                finalizeAssistantMessage();
                removeAllApprovalButtons();
            }
            break;
        }
        case 'status':
            if (!msg.session_id && msg.state === 'idle') {
                if (typeof sessionStatuses !== 'undefined' && sessionStatuses instanceof Map) {
                    sessionStatuses.clear();
                }
                setSessionStatus(currentSessionId || 'main', 'idle');
            } else {
                setSessionStatus(msg.session_id || 'main', msg.state);
            }
            break;
        case 'tool_status':
            if (msg.state === 'start') {
                setSessionToolStatus(msg.session_id || 'main', msg.tool);
            } else {
                clearSessionToolStatus(msg.session_id || 'main');
            }
            break;
        case 'file_list':
            // msg.files is now Vec<FileEntry> with {name, public}
            fileList = (msg.files || []).map(f => typeof f === 'string' ? f : f.name);
            // Update per-file visibility for current note in notes array
            {
                const noteEntry = notes.find(n => n.id === currentNoteId);
                if (noteEntry) {
                    noteEntry.files = fileList;
                    noteEntry.fileVisibility = {};
                    (msg.files || []).forEach(f => {
                        if (typeof f === 'object') noteEntry.fileVisibility[f.name] = f.public;
                    });
                    renderNoteList();
                }
            }
            // Don't re-fetch current file on every file_list update — that causes SSE race.
            // Only act when file selection state needs to change.
            if (!currentFilename && fileList.length > 0) {
                // Pick saved/pending file if available in fileList, otherwise first file
                const savedFile = localStorage.getItem('rune_file');
                const targetFile = (savedFile && fileList.includes(savedFile)) ? savedFile : fileList[0];
                switchFile(targetFile);
            } else if (currentFilename && !fileList.includes(currentFilename)) {
                // Current file was deleted — fall back unless actively being moved
                if (pendingFile && pendingNoteId) {
                    break;
                }
                if (fileList.length > 0) {
                    switchFile(fileList[0]);
                } else {
                    currentFilename = '';
                    specContent = '';
                    setEditorValue('');
                }
            }
            // If current file still exists, keep showing it (content updates
            // arrive via file_content SSE from actual mutations).
            updateDocTitle(currentFilename);
            try { localStorage.setItem('rune_file', currentFilename); } catch {}
            updateEditorVisibility(fileList.length);
            break;
        case 'file_deleted':
            break;
        case 'archive_done':
            hideArchiveDialog();
            document.getElementById('chat-messages').innerHTML = '';
            addSystemMessage('Archived ' + (msg.count || 0) + ' message(s) → ' + msg.filename);
            break;
        case 'search_results':
            renderSearchResults(msg.query, msg.results || []);
            break;
        case 'auth_result':
            isAdmin = msg.is_admin;
            isGuest = !!msg.is_guest;
            personaFilesEnabled = !!msg.persona_files_enabled;
            cronJobsEnabled = !!msg.cron_jobs_enabled;
            // Set nickname from GitHub login
            if (msg.login) myNickname = msg.login;
            // If auth failed and not intentionally logged out, redirect to login
            if (!msg.ok && !loggedOut) {
                localStorage.removeItem('rune_session_id');
                window.location.href = '/?next=' + encodeURIComponent(window.location.pathname);
                break;
            }
            // Rainbow title for admin
            const runeTitle = document.getElementById('rune-title');
            if (runeTitle && isAdmin) {
                runeTitle.classList.add('rune-title-rainbow');
            }
            if (isAdmin) addSystemMessageOnce('You are connected as admin');
            if (isGuest) {
                addSystemMessageOnce('Read-only guest mode');
                if (localStorage.getItem('rune_panel_right_collapsed') === null) {
                    const panelRight = document.getElementById('panel-right');
                    if (panelRight && !panelRight.classList.contains('collapsed')) {
                        panelRight.classList.add('collapsed');
                        updateToggleIcon(panelRight, 'right');
                        applyPanelSize(panelRight, 'right');
                        const btnChat = document.getElementById('btn-chat');
                        if (btnChat) setToggleState(btnChat, false);
                    }
                }
                // Hide chat input, new-note button, and edit button
                const chatInput = document.getElementById('chat-input');
                if (chatInput) chatInput.closest('.chat-input-area').style.display = 'none';
                const newNoteBtn = document.getElementById('btn-new-note');
                if (newNoteBtn) newNoteBtn.style.display = 'none';
                const editBtn = document.getElementById('btn-edit');
                if (editBtn) editBtn.style.display = 'none';
                document.querySelectorAll('#compact-menu [data-action="toggle-edit"]')
                    .forEach(item => { item.style.display = 'none'; });
            }
            break;
        case 'model_list':
            availableModels = msg.models || [];  // [{id, context_window, reasoning_efforts}, ...]
            activeModel = msg.active || '';
            currentThinking = msg.thinking || ((activeModel && activeModel.startsWith('openrouter/auto')) ? 'low' : 'off');
            if (msg.usage) {
                providerUsage = msg.usage;
            }
            updateModelIndicator();
            updateThinkingSelect();
            updateUsageIndicator();
            break;
        case 'model_changed':
            {
                const sessId = (typeof currentSessionId !== 'undefined' && currentSessionId) ? currentSessionId : 'main';
                const currentMeta = (Array.isArray(sessionsMeta)) ? sessionsMeta.find(m => m.session_id === sessId) : null;
                if (sessId === 'main' || !currentMeta || !currentMeta.model) {
                    activeModel = msg.model || '';
                    currentThinking = msg.thinking || ((activeModel && activeModel.startsWith('openrouter/auto')) ? 'low' : 'off');
                    updateModelIndicator();
                    updateThinkingSelect();
                    addSystemMessage('Model switched to: ' + activeModel + ' ' + currentThinking);
                }
            }
            if (msg.usage !== undefined) {
                providerUsage = msg.usage;
                updateUsageIndicator();
            }
            if (lastContextTokens !== null) {
                const newModel = availableModels.find(m => m.id === activeModel);
                if (newModel && newModel.context_window) {
                    updateContextOverlay(lastContextTokens, newModel.context_window);
                }
            }
            break;
        case 'thinking_changed':
            {
                const sessId = (typeof currentSessionId !== 'undefined' && currentSessionId) ? currentSessionId : 'main';
                const currentMeta = (Array.isArray(sessionsMeta)) ? sessionsMeta.find(m => m.session_id === sessId) : null;
                if (sessId === 'main' || !currentMeta || !currentMeta.thinking) {
                    currentThinking = msg.thinking || 'off';
                    updateThinkingSelect();
                    addSystemMessage("Thinking switched to: " + currentThinking);
                }
            }
            break;
        case 'note_list':
            // Always rebuild fileVisibility from authoritative public_files in SSE payload.
            // Do NOT preserve stale prevVisibility — that caused visibility toggles from
            // other notes to have no effect on the sidebar.
            notes = msg.notes || [];
            notes.forEach(n => {
                n.fileVisibility = {};
                (n.files || []).forEach(f => { n.fileVisibility[f] = false; });
                (n.public_files || []).forEach(f => { n.fileVisibility[f] = true; });
            });
            if (msg.active && !currentNoteId) {
                currentNoteId = msg.active;
            }
            if (currentNoteId && !notes.find(s => s.id === currentNoteId)) {
                currentNoteId = '';
            }
            renderNoteList();
            updateChatInputState();
            if (!currentNoteId) {
                const saved = localStorage.getItem('rune_note');
                const target = (saved && notes.find(s => s.id === saved)) ? saved : (notes.length > 0 ? notes[0].id : '');
                if (target && target !== currentNoteId) switchNote(target);
            }
            updateDocTitle(currentFilename);
            const newBtn = document.getElementById('btn-new-note');
            if (newBtn && isAdmin) newBtn.classList.remove('hidden');
            break;
        case 'note_switched':
            currentNoteId = msg.note_id;
            updateChatInputState();
            document.getElementById('chat-messages').innerHTML = '';
            if (typeof resetSwarmStateForNote === 'function') resetSwarmStateForNote();
            renderNoteList();
            updateDocTitle(currentFilename);
            const overlay2 = document.getElementById('context-overlay');
            if (overlay2) overlay2.classList.add('hidden');
            if (typeof fetchSwarms === 'function') fetchSwarms(currentNoteId);
            break;
        case 'dir_browse_result':
            renderDirBrowser(msg.path, msg.parent, msg.entries || []);
            break;
        case 'system':
            if (msg.session_id) {
                const sysSess = msg.session_id;
                if (sysSess === currentSessionId) {
                    addPresenceSystemMessage(msg.content);
                } else {
                    if (typeof unreadSessions !== 'undefined' && unreadSessions && unreadSessions.add) {
                        unreadSessions.add(sysSess);
                    }
                    updateSessionButton();
                    const sessionModal = document.getElementById('session-modal');
                    if (sessionModal && !sessionModal.classList.contains('hidden')) {
                        renderSessionModal(document.getElementById('session-modal-search-input')?.value || '');
                    }
                }
            } else {
                addPresenceSystemMessage(msg.content);
            }
            break;
        case 'history':
            replayHistory(msg.messages);
            if (typeof fetchSwarms === 'function') {
                fetchSwarms(currentNoteId);
            }
            break;
        case 'swarm_updated':
            if (typeof handleSwarmUpdated === 'function') {
                handleSwarmUpdated(msg);
            }
            break;
        case 'swarm_message':
            if (typeof handleSwarmMessage === 'function') {
                handleSwarmMessage(msg);
            }
            break;
        case 'users_update':
            updateOnlineCount(msg.count, msg.users);
            break;
        case 'agents_update':
            if (typeof updateOnlineAgents === 'function') {
                updateOnlineAgents(msg.agents);
            }
            if (typeof updateChatActionBtn === 'function') {
                updateChatActionBtn();
            }
            break;
        case 'approval_request':
            showApprovalRequest(msg.id, msg.detail);
            break;
        case 'cron_job_status':
            if (msg.job_id) {
                if (!runningCronJobIds || !(runningCronJobIds instanceof Set)) {
                    runningCronJobIds = new Set();
                }
                if (msg.is_running) {
                    runningCronJobIds.add(msg.job_id);
                } else {
                    runningCronJobIds.delete(msg.job_id);
                }
                if (typeof settingsNoteId !== 'undefined' && (!msg.note_id || settingsNoteId === msg.note_id)) {
                    if (typeof renderCronJobsList === 'function') {
                        renderCronJobsList();
                    }
                }
            }
            break;
        case 'error':
            addSystemMessage('Error: ' + (msg.message || 'Unknown error'));
            finalizeAssistantMessage();
            if (msg.session_id) {
                clearSessionToolStatus(msg.session_id);
                setSessionStatus(msg.session_id, 'idle');
            } else {
                clearToolStatus();
                setStatus('idle');
            }
            updateChatInputState();
            break;
    }
}
