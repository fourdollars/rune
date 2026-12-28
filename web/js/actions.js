const actions = {
    'hide-archive-dialog': () => hideArchiveDialog(),
    'confirm-archive': () => confirmArchive(),
    search: () => doSearch(),
    'hide-search-dialog': () => hideSearchDialog(),
    'hide-logout-dialog': () => hideLogoutDialog(),
    'confirm-logout': () => confirmLogout(),
    'hide-new-note-dialog': () => hideNewNoteDialog(),
    'create-note': () => createNote(),
    'show-session-modal': () => showSessionModal(),
    'hide-session-modal': () => hideSessionModal(),
    'prompt-new-session': () => promptNewSession(),
    'create-session-from-modal': () => promptNewSession(),
    'switch-session-from-modal': element => { switchSession(element.dataset.session); hideSessionModal(); },
    'delete-session': element => deleteSession(element.dataset.session),
    'archive-session-from-modal': element => deleteSession(element.dataset.session),
    'show-new-session-dialog': () => showSessionModal(),
    'hide-new-session-dialog': () => hideSessionModal(),
    'create-session': () => promptNewSession(),
    'switch-session': element => switchSession(element.dataset.session),
    'close-session': element => deleteSession(element.dataset.session),
    'navigate-dir': () => navigateDir(document.getElementById('dir-browser-path').value),
    'hide-dir-browser': () => hideDirBrowser(),
    'select-dir': () => selectDir(),
    'delete-note': () => deleteCurrentNote(),
    'hide-note-settings': () => hideNoteSettings(),
    'save-note-settings': () => saveNoteSettings(),
    'switch-settings-tab': element => switchSettingsTab(element.dataset.tab),
    'init-persona-files': () => initPersonaFiles(),
    'new-cron-job': () => showCronJobModal(),
    'hide-cron-job-modal': () => hideCronJobModal(),
    'save-cron-job': () => saveCronJob(),
    'change-cron-schedule-type': element => setCronScheduleType(element.value),
    'apply-cron-preset': element => applyCronPreset(element.dataset.preset),
    'select-interval-chip': element => selectIntervalChip(element.dataset.val),
    'run-cron-job': element => runCronJob(element.dataset.id),
    'edit-cron-job': element => editCronJob(element.dataset.id),
    'toggle-cron-job': (element, event) => toggleCronJob(element.dataset.id, element.checked),
    'delete-cron-job': element => deleteCronJob(element.dataset.id),
    'view-cron-logs': element => viewCronLogs(element.dataset.id),
    'hide-cron-logs-modal': () => hideCronLogsModal(),
    'toggle-log-detail': element => toggleLogDetail(element),
    'copy-log-output': element => copyLogOutput(element),
    'hide-model-dialog': () => hideModelDialog(),
    'show-thinking-dialog': () => showThinkingDialog(),
    'hide-thinking-dialog': () => hideThinkingDialog(),
    'show-new-note-dialog': () => showNewNoteDialog(),
    'show-logout-dialog': () => showLogoutDialog(),
    'toggle-edit': () => toggleEdit(),
    'toggle-sync-scroll': () => toggleSyncScroll(),
    'toggle-preview': () => togglePreview(),
    'toggle-chat': () => toggleChatPanel(),
    format: element => insertFormat(element.dataset.format),
    'show-model-dialog': () => showModelDialog(),
    'switch-thinking': element => switchThinking(element.value),
    'select-thinking-level': element => { switchThinking(element.dataset.level); hideThinkingDialog(); },
    'show-search-dialog': () => showSearchDialog(),
    'show-archive-dialog': () => showArchiveDialog(),
    'send-message': () => sendMessage(),
    'respond-approval': element => respondApproval(element.dataset.id, element.dataset.approved === 'true'),
    'copy-code': element => copyCodeBlock(element),
    'copy-search': element => copySearchResult(element),
    'restore-search': element => restoreSearchResult(element),
    'clear-file-search': () => clearFileSearch(),
    'open-search-match': element => openSearchMatch(element.dataset.note, element.dataset.file, Number(element.dataset.line || 1)),
    'switch-model': element => { switchModel(element.dataset.model); hideModelDialog(); },
    'toggle-note': element => toggleNoteRow(element),
    'toggle-fold-all': () => toggleFoldAllNotes(),
    'toggle-note-visibility': element => toggleNoteVisibility(element),
    'create-file': element => createFileForNote(element),
    'note-settings': element => showNoteSettings(element.dataset.note),
    'toggle-file-visibility': element => toggleFileVisibility(element),
    'rename-file': element => renameFileFromTree(element),
    'move-file': element => moveFileFromTree(element),
    'delete-file': element => deleteFileFromTree(element),
    'switch-file': element => switchFileFromTree(element),
    'emoji-category': element => scrollEmojiCategory(element.dataset.category),
    'select-emoji': element => selectEmoji(element.dataset.emoji || null),
    'toggle-emoji-picker': () => toggleEmojiPicker(),
    'navigate-entry': element => navigateDir(element.dataset.path),
    'toggle-tree-drawer': () => toggleNotesPanel(),
    'close-tree-drawer': () => closeTreeDrawer(),
    'toggle-compact-menu': () => toggleCompactMenu(),
    'toggle-toolbar-overflow': () => toggleToolbarOverflow(),
    'show-pane': element => showPane(element.dataset.pane),
    'toggle-online-users': () => toggleOnlineUsers(),
    'close-online-users': () => closeOnlineUsers(),
    'toggle-online-agents': () => toggleOnlineAgents(),
    'open-swarm-board': element => showSwarmModal(element.dataset.swarmId || null),
    'hide-swarm-modal': () => hideSwarmModal(),
    'switch-swarm-tab': element => switchSwarmTab(element.dataset.tab),
    'cancel-swarm': element => cancelSwarm(element.dataset.swarmId),
    'export-swarm': element => exportSwarm(element.dataset.swarmId),
    'cancel-swarm-task': element => cancelSwarmTask(element.dataset.swarmId, element.dataset.taskId),
    'filter-swarm-kind': element => filterSwarmKind(element.dataset.kind),
    'open-swarm-artifact': element => openSwarmArtifact(element.dataset.filename),
    'toggle-quota-popover': () => toggleQuotaPopover(),
    'row-menu': element => toggleRowMenu(element),
    'open-command-palette': () => openCommandPalette(),
    'switch-palette-mode': element => switchPaletteTab(element.dataset.mode),
    'run-command': element => runCommand(element),
    'show-admin-settings': () => showAdminSettings(),
    'hide-admin-settings': () => hideAdminSettings(),
    'switch-admin-tab': element => switchAdminSettingsTab(element.dataset.adminTab),
    'toggle-admin-auth-sections': () => toggleAdminAuthSections(),
    'admin-provider-change': () => updateAdminCopilotVisibility(),
    'start-admin-copilot': () => startAdminCopilotFlow(),
    'cancel-admin-copilot': () => cancelAdminCopilotFlow(),
    'copy-admin-copilot-code': () => copyAdminCopilotCode(),
    'detect-admin-models': () => detectAdminModels(),
    'save-admin-settings': () => saveAdminSettings(),
};

export function initActions() {
    document.addEventListener('click', event => {
        const target = event.target.closest('[data-action]');
        if (target && target.tagName !== 'SELECT' && target.type !== 'radio' && target.type !== 'checkbox') {
            const handler = actions[target.dataset.action];
            if (handler) {
                event.preventDefault();
                event.stopPropagation();
                handler(target, event);
                return;
            }
        }
        if (!event.target.closest('#btn-online-users, #online-users-popover')) {
            if (typeof closeOnlineUsers === 'function') closeOnlineUsers();
        }
        if (!event.target.closest('#quota-indicator, #quota-popover')) {
            if (typeof closeQuotaPopover === 'function') closeQuotaPopover();
        }
    });
    document.addEventListener('change', event => {
        const target = event.target.closest('[data-action]');
        if (target && actions[target.dataset.action]) actions[target.dataset.action](target, event);
    });
    document.addEventListener('input', event => {
        if (event.target.id === 'chat-input') {
            if (typeof updateChatActionBtn === 'function') updateChatActionBtn();
        }
        if (event.target.id === 'file-search-input') {
            if (typeof clearFileContentSearchState === 'function') clearFileContentSearchState();
            renderNoteList();
        }
        if (event.target.id === 'model-search-input') filterModels(event.target.value);
        if (event.target.id === 'emoji-search-input') filterEmojis(event.target.value);
        if (event.target.id === 'session-modal-search-input') renderSessionModal(event.target.value);
        if (event.target.id === 'admin-model-search' && typeof renderAdminModelList === 'function') renderAdminModelList();
    });
    document.addEventListener('keydown', event => {
        if (event.key === 'Escape') {
            if (event.target.id === 'file-search-input') {
                const hasQuery = event.target.value.length > 0;
                const hasContentResults = typeof hasActiveFileContentSearch === 'function' && hasActiveFileContentSearch();
                if (hasQuery || hasContentResults) {
                    event.preventDefault();
                    event.stopImmediatePropagation();
                    if (typeof clearFileSearch === 'function') clearFileSearch();
                    return;
                }
            }
            if (typeof closeOnlineUsers === 'function') closeOnlineUsers();
            if (typeof closeQuotaPopover === 'function') closeQuotaPopover();
        }
        if (event.key !== 'Enter') return;
        if (event.target.id === 'file-search-input') {
            if (event.isComposing || event.keyCode === 229) return;
            event.preventDefault();
            if (typeof searchMarkdownFiles === 'function') searchMarkdownFiles(event.target.value);
            return;
        }
        if (event.target.id === 'emoji-search-input') {
            event.preventDefault();
            if (typeof commitEmojiSearch === 'function') commitEmojiSearch(event.target.value);
            return;
        }
        if (event.target.id === 'new-note-name') {
            event.preventDefault();
            createNote();
            return;
        }
        if (event.target.id === 'new-session-name' || event.target.id === 'session-modal-new-name') {
            event.preventDefault();
            createSessionFromModal();
            return;
        }
        if (event.target.matches('[data-action="search-input"]')) doSearch();
        if (event.target.matches('[data-action="dir-path"]')) navigateDir(event.target.value);
    });
}
