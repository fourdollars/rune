import './state.js';

// Topmost-first. Escape unwinds exactly one layer per press and never touches
// the editor buffer, so unsaved content is safe.
const LAYERS = [
    ['#command-palette', () => closeCommandPalette()],
    ['#row-menu', () => closeRowMenu(true)],
    ['#emoji-picker-popover', () => closeEmojiPicker(true)],
    ['#generic-dialog-modal', () => document.getElementById('generic-dialog-cancel')?.click()],
    ['#dir-browser-modal', () => hideDirBrowser()],
    ['#note-settings-modal', () => hideNoteSettings()],
    ['#model-modal', () => hideModelDialog()],
    ['#thinking-modal', () => hideThinkingDialog()],
    ['#search-modal', () => hideSearchDialog()],
    ['#archive-modal', () => hideArchiveDialog()],
    ['#new-note-modal', () => hideNewNoteDialog()],
    ['#logout-modal', () => hideLogoutDialog()],
    ['#editor-toolbar-menu', () => closeToolbarOverflow()],
    ['#compact-menu', () => closeCompactMenu()],
];

function closeTopmostOverlay() {
    for (const [selector, close] of LAYERS) {
        const node = document.querySelector(selector);
        if (node && !node.classList.contains('hidden')) {
            close();
            return true;
        }
    }
    if (document.body.classList.contains('tree-open')) {
        closeTreeDrawer();
        return true;
    }
    return false;
}

function inEditor(target) {
    return target instanceof Element && !!target.closest('.CodeMirror');
}

function isToggleNotesChord(event) {
    if (event.key !== 'b' && event.key !== 'B') return false;
    return (event.ctrlKey || event.metaKey) && event.shiftKey && !event.altKey;
}

function isToggleChatChord(event) {
    if (event.key !== 'l' && event.key !== 'L') return false;
    return (event.ctrlKey || event.metaKey) && event.shiftKey && !event.altKey;
}

function isSwapEditorPreviewChord(event) {
    if (event.key !== 'e' && event.key !== 'E') return false;
    return (event.ctrlKey || event.metaKey) && event.shiftKey && !event.altKey;
}

function isSearchFilesChord(event) {
    if (event.key !== 'f' && event.key !== 'F') return false;
    return (event.ctrlKey || event.metaKey) && event.shiftKey && !event.altKey;
}

// CodeMirror owns Ctrl-K inside the editor (insert link); everywhere else
// Ctrl+K opens the command palette. Ctrl+Shift+O / Ctrl+Shift+G switch files / notes everywhere.
function isCommandPaletteChord(event) {
    if (event.key !== 'k' && event.key !== 'K') return false;
    if (!(event.ctrlKey || event.metaKey) || event.altKey || event.shiftKey) return false;
    return !inEditor(event.target);
}

function isSwitchFileChord(event) {
    if (event.key !== 'o' && event.key !== 'O') return false;
    return (event.ctrlKey || event.metaKey) && event.shiftKey && !event.altKey;
}

function isSwitchNoteChord(event) {
    if (event.key !== 'g' && event.key !== 'G') return false;
    return (event.ctrlKey || event.metaKey) && event.shiftKey && !event.altKey;
}

function activatesLikeButton(target) {
    if (!(target instanceof Element)) return null;
    const node = target.closest('[role="button"], [role="option"]');
    // Resize handles run off mousedown/mouseup and own their key handling.
    if (!node || node.tagName === 'BUTTON' || node.classList.contains('resize-handle')) return null;
    return node;
}

export function initKeyboard() {
    document.addEventListener('keydown', event => {
        if (event.key === 'Escape') {
            if (closeTopmostOverlay()) event.preventDefault();
            return;
        }
        if (isToggleNotesChord(event)) {
            event.preventDefault();
            if (typeof toggleNotesPanel === 'function') toggleNotesPanel();
            return;
        }
        if (isToggleChatChord(event)) {
            event.preventDefault();
            if (typeof toggleChatPanel === 'function') toggleChatPanel();
            return;
        }
        if (isSwapEditorPreviewChord(event)) {
            event.preventDefault();
            if (typeof swapEditorPreview === 'function') swapEditorPreview();
            return;
        }
        if (isSearchFilesChord(event)) {
            event.preventDefault();
            if (typeof focusFileSearch === 'function') focusFileSearch();
            return;
        }
        if (isCommandPaletteChord(event)) {
            event.preventDefault();
            if (isCommandPaletteOpen() && getPaletteMode() === 'commands') closeCommandPalette();
            else openCommandPalette();
            return;
        }
        if (isSwitchFileChord(event)) {
            event.preventDefault();
            if (isCommandPaletteOpen() && getPaletteMode() === 'files') closeCommandPalette();
            else openSwitchFile();
            return;
        }
        if (isSwitchNoteChord(event)) {
            event.preventDefault();
            if (isCommandPaletteOpen() && getPaletteMode() === 'notes') closeCommandPalette();
            else openSwitchNote();
            return;
        }
        if (event.key !== 'Enter' && event.key !== ' ') return;
        const node = activatesLikeButton(event.target);
        if (!node) return;
        event.preventDefault();
        node.click();
    });
}
