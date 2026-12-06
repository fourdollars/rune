import './state.js';
import { icon } from './icons.js';

let contentSearchState = null;
let activeController = null;
let requestSeq = 0;
let activePreviewSearchHighlight = null;

function getPreviewRoot() {
    return document.getElementById('preview') || (typeof preview !== 'undefined' ? preview : null);
}

function shouldSkipPreviewHighlightNode(node) {
    if (!node || node.nodeType !== 1) return false;
    const tag = node.tagName;
    if (tag === 'SCRIPT' || tag === 'STYLE') return true;
    return !!(
        node.classList &&
        (node.classList.contains('mermaid-block') ||
            node.classList.contains('katex') ||
            node.classList.contains('copy-btn') ||
            node.classList.contains('preview-search-hit'))
    );
}

function collectHighlightableTextNodes(root, out = []) {
    if (!root || !root.childNodes) return out;
    for (const child of Array.from(root.childNodes)) {
        if (child.nodeType === 3) {
            if (child.nodeValue) out.push(child);
        } else if (child.nodeType === 1 && !shouldSkipPreviewHighlightNode(child)) {
            collectHighlightableTextNodes(child, out);
        }
    }
    return out;
}

function findTargetLineBlock(root, targetLine) {
    if (!root || typeof root.querySelectorAll !== 'function') return null;
    const elements = Array.from(root.querySelectorAll('[data-line]'));
    if (elements.length === 0) return null;
    let best = elements[0];
    for (const el of elements) {
        const elLine = parseInt(el.dataset.line, 10);
        if (!Number.isNaN(elLine) && elLine <= targetLine) {
            best = el;
        } else if (!Number.isNaN(elLine) && elLine > targetLine) {
            break;
        }
    }
    return best;
}

globalThis.clearPreviewSearchHighlight = function clearPreviewSearchHighlight() {
    const root = getPreviewRoot();
    if (!root || typeof root.querySelectorAll !== 'function') return;
    root.querySelectorAll('mark.preview-search-hit').forEach(mark => {
        const parent = mark.parentNode;
        if (!parent) return;
        parent.replaceChild(document.createTextNode(mark.textContent || ''), mark);
        if (typeof parent.normalize === 'function') parent.normalize();
    });
    root.querySelectorAll('.preview-line-flash').forEach(el => {
        el.classList.remove('preview-line-flash');
    });
};

globalThis.applyPreviewSearchHighlight = function applyPreviewSearchHighlight(opts = null) {
    if (opts) activePreviewSearchHighlight = opts;
    if (!activePreviewSearchHighlight) return null;
    const { noteId, filename, query, line } = activePreviewSearchHighlight;
    if (!query || noteId !== currentNoteId || filename !== currentFilename) return null;

    const root = getPreviewRoot();
    if (!root) return null;

    clearPreviewSearchHighlight();

    const targetLine = Math.max(0, (Number(line) || 1) - 1);
    const targetBlock = findTargetLineBlock(root, targetLine);

    const escaped = query.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    const regex = new RegExp(escaped, 'gi');
    const textNodes = collectHighlightableTextNodes(root);
    const marks = [];

    textNodes.forEach(textNode => {
        const text = textNode.nodeValue || '';
        regex.lastIndex = 0;
        if (!regex.test(text)) return;
        regex.lastIndex = 0;

        const parent = textNode.parentNode;
        if (!parent) return;

        let cursor = 0;
        const nodes = [];
        for (const match of text.matchAll(regex)) {
            if (match.index > cursor) {
                nodes.push(document.createTextNode(text.slice(cursor, match.index)));
            }
            const mark = document.createElement('mark');
            mark.className = 'preview-search-hit';
            mark.textContent = match[0];
            nodes.push(mark);
            marks.push(mark);
            cursor = match.index + match[0].length;
        }
        if (cursor < text.length) {
            nodes.push(document.createTextNode(text.slice(cursor)));
        }

        nodes.forEach(n => parent.insertBefore(n, textNode));
        parent.removeChild(textNode);
    });

    let activeMark = null;
    if (marks.length > 0) {
        if (targetBlock) {
            activeMark = marks.find(m => typeof targetBlock.contains === 'function' && targetBlock.contains(m)) || null;
        }
        if (!activeMark) {
            activeMark = marks.find(m => {
                const block = typeof m.closest === 'function' ? m.closest('[data-line]') : null;
                if (!block) return false;
                const elLine = parseInt(block.dataset.line, 10);
                return !Number.isNaN(elLine) && elLine >= targetLine;
            }) || marks[0];
        }
        if (activeMark) activeMark.classList.add('active');
    }

    return { activeMark, targetBlock, marks };
};

function appendHighlightedText(container, text, query) {
    if (!query) {
        container.appendChild(document.createTextNode(text));
        return;
    }
    const escaped = query.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    const regex = new RegExp(escaped, 'gi');
    let cursor = 0;
    for (const match of text.matchAll(regex)) {
        if (match.index > cursor) {
            container.appendChild(document.createTextNode(text.slice(cursor, match.index)));
        }
        const mark = document.createElement('mark');
        mark.textContent = match[0];
        container.appendChild(mark);
        cursor = match.index + match[0].length;
    }
    if (cursor < text.length) {
        container.appendChild(document.createTextNode(text.slice(cursor)));
    }
}

globalThis.hasActiveFileContentSearch = function hasActiveFileContentSearch() {
    return contentSearchState !== null;
};

globalThis.updateFileSearchClearButton = function updateFileSearchClearButton() {
    const input = document.getElementById('file-search-input');
    const btn = document.getElementById('btn-clear-file-search');
    if (!btn) return;
    const hasValue = !!(input && input.value.length > 0);
    btn.classList.toggle('hidden', !hasValue && contentSearchState === null);
};

globalThis.clearFileContentSearchState = function clearFileContentSearchState() {
    if (activeController) {
        activeController.abort();
        activeController = null;
    }
    requestSeq += 1;
    contentSearchState = null;
    activePreviewSearchHighlight = null;
    clearPreviewSearchHighlight();
    updateFileSearchClearButton();
};

globalThis.clearFileSearch = function clearFileSearch() {
    const input = document.getElementById('file-search-input');
    if (input) input.value = '';
    clearFileContentSearchState();
    if (typeof renderNoteList === 'function') renderNoteList();
    if (input) input.focus();
};

globalThis.focusFileSearch = function focusFileSearch() {
    if (typeof isCommandPaletteOpen === 'function' && isCommandPaletteOpen() && typeof closeCommandPalette === 'function') {
        closeCommandPalette();
    }
    if (typeof isDrawerViewport === 'function' && isDrawerViewport()) {
        if (!document.body.classList.contains('tree-open') && typeof toggleTreeDrawer === 'function') {
            toggleTreeDrawer();
        }
    } else {
        const panelLeft = document.getElementById('panel-left');
        if (panelLeft && panelLeft.classList.contains('collapsed') && typeof togglePanel === 'function') {
            togglePanel('left');
        }
    }
    const input = document.getElementById('file-search-input');
    if (!input) return;
    if (input.style.display === 'none') input.style.display = '';
    input.focus();
    if (typeof input.select === 'function') input.select();
    if (typeof requestAnimationFrame === 'function') {
        requestAnimationFrame(() => {
            input.focus();
            if (typeof input.select === 'function') input.select();
        });
    }
};

globalThis.renderFileSearchResults = function renderFileSearchResults() {
    const tree = document.getElementById('note-tree');
    if (!tree || !contentSearchState) return;
    if (typeof closeRowMenu === 'function') closeRowMenu();
    tree.replaceChildren();

    const { query, loading, results, totalMatches, truncated, error } = contentSearchState;

    const summary = document.createElement('div');
    summary.className = 'file-search-summary';
    const summaryText = document.createElement('span');
    if (loading) {
        summaryText.textContent = `Searching “${query}”…`;
    } else if (error) {
        summaryText.textContent = 'Search failed';
    } else if (!results.length) {
        summaryText.textContent = `0 matches for “${query}”`;
    } else {
        const countLabel = truncated ? `${totalMatches}+` : `${totalMatches}`;
        const fileWord = results.length === 1 ? 'file' : 'files';
        const matchWord = totalMatches === 1 ? 'match' : 'matches';
        summaryText.textContent = `${countLabel} ${matchWord} in ${results.length} ${fileWord}`;
    }

    const clearBtn = document.createElement('button');
    clearBtn.type = 'button';
    clearBtn.className = 'file-search-summary-clear';
    clearBtn.textContent = 'Clear';
    clearBtn.dataset.action = 'clear-file-search';
    summary.append(summaryText, clearBtn);
    tree.appendChild(summary);

    if (loading) {
        const status = document.createElement('div');
        status.className = 'file-search-status';
        status.textContent = 'Searching markdown files…';
        tree.appendChild(status);
        return;
    }

    if (error) {
        const status = document.createElement('div');
        status.className = 'file-search-status';
        status.textContent = error;
        tree.appendChild(status);
        return;
    }

    if (!results.length) {
        const status = document.createElement('div');
        status.className = 'file-search-status';
        status.textContent = `No content matches for “${query}”`;
        tree.appendChild(status);
        return;
    }

    results.forEach(group => {
        const section = document.createElement('div');
        section.className = 'file-search-group';

        const firstLine = group.matches && group.matches.length ? group.matches[0].line : 1;
        const fileRow = document.createElement('div');
        fileRow.className = 'file-search-file-row';
        fileRow.dataset.action = 'open-search-match';
        fileRow.dataset.note = group.note_id;
        fileRow.dataset.file = group.filename;
        fileRow.dataset.line = String(firstLine);

        const iconSpan = document.createElement('span');
        iconSpan.className = 'icon';
        iconSpan.appendChild(icon('file-text'));

        const titleSpan = document.createElement('span');
        titleSpan.className = 'file-search-file-title';
        titleSpan.textContent = group.filename + ' ';
        const noteTag = document.createElement('span');
        noteTag.className = 'file-search-note-tag';
        noteTag.textContent = (group.note_icon ? group.note_icon + ' ' : '') + (group.note_name || group.note_id);
        titleSpan.appendChild(noteTag);

        const badge = document.createElement('span');
        badge.className = 'file-search-count-badge';
        badge.textContent = String((group.matches || []).length);

        fileRow.append(iconSpan, titleSpan, badge);
        section.appendChild(fileRow);

        (group.matches || []).forEach(match => {
            const matchRow = document.createElement('div');
            matchRow.className = 'file-search-match';
            matchRow.dataset.action = 'open-search-match';
            matchRow.dataset.note = group.note_id;
            matchRow.dataset.file = group.filename;
            matchRow.dataset.line = String(match.line);

            const lineEl = document.createElement('span');
            lineEl.className = 'file-search-line';
            lineEl.textContent = `L${match.line}`;

            const snippetEl = document.createElement('span');
            snippetEl.className = 'file-search-snippet';
            appendHighlightedText(snippetEl, match.snippet || '', query);

            matchRow.append(lineEl, snippetEl);
            section.appendChild(matchRow);
        });

        tree.appendChild(section);
    });
};

globalThis.searchMarkdownFiles = async function searchMarkdownFiles(rawQuery) {
    const query = (rawQuery || '').trim();
    if (!query) {
        clearFileSearch();
        return;
    }

    if (activeController) activeController.abort();
    const controller = new AbortController();
    activeController = controller;
    const seq = ++requestSeq;

    contentSearchState = {
        query,
        loading: true,
        results: [],
        totalMatches: 0,
        truncated: false,
        error: null,
    };
    updateFileSearchClearButton();
    renderFileSearchResults();

    try {
        const params = new URLSearchParams({ q: query });
        if (typeof currentNoteId === 'string' && currentNoteId) {
            params.set('note', currentNoteId);
        }
        const resp = await fetch('/api/notes/search?' + params.toString(), {
            credentials: 'include',
            signal: controller.signal,
        });
        const data = await resp.json().catch(() => ({ ok: false, error: `HTTP ${resp.status}` }));
        if (seq !== requestSeq) return;
        if (activeController === controller) activeController = null;

        if (!resp.ok || !data.ok) {
            contentSearchState = {
                query,
                loading: false,
                results: [],
                totalMatches: 0,
                truncated: false,
                error: data.error || `HTTP ${resp.status}`,
            };
        } else {
            contentSearchState = {
                query: data.query || query,
                loading: false,
                results: Array.isArray(data.results) ? data.results : [],
                totalMatches: data.total_matches || 0,
                truncated: !!data.truncated,
                error: null,
            };
        }
        renderFileSearchResults();
    } catch (err) {
        if (err && err.name === 'AbortError') return;
        if (seq !== requestSeq) return;
        if (activeController === controller) activeController = null;
        contentSearchState = {
            query,
            loading: false,
            results: [],
            totalMatches: 0,
            truncated: false,
            error: err ? err.message : 'Search failed',
        };
        renderFileSearchResults();
    }
};

function jumpToFileLine(line) {
    const targetLine = Math.max(0, (Number(line) || 1) - 1);
    requestAnimationFrame(() => {
        if (showEdit && typeof editorInstance !== 'undefined' && editorInstance) {
            const maxLine = Math.max(0, editorInstance.lineCount() - 1);
            const clamped = Math.min(targetLine, maxLine);
            editorInstance.setCursor({ line: clamped, ch: 0 });
            editorInstance.scrollIntoView({ line: clamped, ch: 0 }, 80);
        }
        if (showPreview && typeof previewContainer !== 'undefined' && previewContainer) {
            const hit = applyPreviewSearchHighlight();
            if (hit && hit.activeMark) {
                hit.activeMark.scrollIntoView({ behavior: 'smooth', block: 'center' });
            } else {
                const best = (hit && hit.targetBlock) || findTargetLineBlock(previewContainer, targetLine);
                if (best) {
                    best.classList.remove('preview-line-flash');
                    void best.offsetWidth;
                    best.classList.add('preview-line-flash');
                    best.scrollIntoView({ behavior: 'smooth', block: 'center' });
                }
            }
        }
    });
}

globalThis.openSearchMatch = async function openSearchMatch(noteId, filename, line) {
    if (!noteId || !filename) return;
    const query = (contentSearchState && contentSearchState.query) ||
        (document.getElementById('file-search-input')?.value || '').trim();
    activePreviewSearchHighlight = query ? { noteId, filename, query, line } : null;

    if (noteId !== currentNoteId) {
        await switchNote(noteId, filename);
    } else if (filename !== currentFilename) {
        await switchFile(filename);
    }
    if (!showEdit && !showPreview) {
        showPreview = true;
        paneFocus = 'preview';
        applyPanelLayout();
    }
    jumpToFileLine(line);
    if (typeof closeTreeDrawer === 'function') closeTreeDrawer();
    if (typeof isCompactViewport === 'function' && isCompactViewport()) {
        showPane(paneFocus === 'preview' ? 'preview' : 'editor');
    }
};
