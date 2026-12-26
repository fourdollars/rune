# Rune Chat Browser Extension

Side-panel extension for Chrome and Firefox that lets you chat with your self-hosted **Rune Notes** server about the webpage you are currently viewing.

## Directory Layout

```text
browser-extension/
├─ manifest.chrome.json     Chrome (MV3) manifest
├─ manifest.firefox.json    Firefox (MV3 / WebExtensions) manifest
├─ build.js                 Builds dist/chrome/ and dist/firefox/ (+ vendor-bundle.js)
├─ vendor/                  browser-polyfill, marked, highlight.js, katex, mermaid
├─ icons/                   16/48/128 px toolbar icons (shared)
└─ src/
    ├─ common.js            Storage (sync + local), URL normalization, auth fetch wrapper
    ├─ oauth-pkce.js        OAuth 2.1 Authorization Code + PKCE helpers
    ├─ background.js        Service worker / event page: OAuth flow, token storage,
    │                       context menu, side-panel trigger, message relay
    ├─ content-script.js    Extracts active page title, URL, and selected/full text
    ├─ options.html/.js     Settings: server URL, dynamic host permission, login/logout
    └─ sidepanel.html/.js/.css  Side-panel chat UI, SSE streaming, sessions, model/thinking pickers
```

## Installation

### Chrome Web Store (Recommended)

Install from [Chrome Web Store: ᚱᚢᚾᛖ Chat](https://chromewebstore.google.com/detail/%E1%9A%B1%E1%9A%A2%E1%9A%BE%E1%9B%96-chat/hpfpllfbdjkhpoefeepmbcoieooinioc).

### Development / Unpacked Build

```bash
node build.js           # builds both dist/chrome/ and dist/firefox/
node build.js chrome    # Chrome only
node build.js firefox   # Firefox only
```

- **Chrome:** open `chrome://extensions` → **Load unpacked** → select `dist/chrome/`.
- **Firefox:** open `about:debugging#/runtime/this-firefox` → **Load Temporary Add-on…** → select `dist/firefox/manifest.json`.

Then open the extension settings page, enter your Rune Notes server URL, and click **Save & Log In**.

## Features & Build Details

- **Multi-session chat** — Switch between notebooks in the header and create, search, or switch chat sessions within each notebook.
- **Model & thinking controls** — Searchable model picker modal and inline thinking-level switcher synced with the server.
- **Rich Markdown rendering** — `build.js` bundles `browser-polyfill.min.js`, `marked.min.js`, `highlight.min.js`, `katex.min.js`, and `mermaid.min.js` into `src/vendor-bundle.js` so MV3 CSP (`script-src 'self'`) allows all libraries cleanly.
- **Build metadata** — Chrome builds automatically inject `version_name` (`0.1.0 (<gitHash> <buildDate>)`) into `dist/chrome/manifest.json`.

## Design Notes

- **No default server URL** — The extension supports a single user-configured server (no multi-profile switching).
- **Storage split** — `storage.sync` holds the server URL and cross-device preferences; `storage.local` holds the OAuth access token (never synced across devices) and local UI state.
- **Minimal host permissions** — Uses `optional_host_permissions` plus runtime `permissions.request()` when saving a server URL rather than `<all_urls>`.
- **OAuth 2.1 PKCE** — Uses `browser.identity.launchWebAuthFlow()` against the server's dynamic client registration, authorize, and token endpoints. Token responses do not include a `refresh_token`, so expired sessions require logging in again.
- **Custom SSE reader** — Uses `fetch()` streaming instead of `EventSource` so the extension can attach the `Authorization: Bearer` header when no cookie session exists.
- **English-only UI** — Localization is intentionally deferred.
