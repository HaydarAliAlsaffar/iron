import { mount } from 'svelte';
import './app.css';

// One bundle, two pages: the popover webview (overlay.rs) mounts only the popover, the chrome the app.
const label = (window as unknown as { __TAURI_INTERNALS__: { metadata: { currentWebview: { label: string } } } }).__TAURI_INTERNALS__.metadata.currentWebview.label;
const root = label === 'overlay' ? import('./Overlay.svelte') : import('./App.svelte');
root.then((m) => mount(m.default, { target: document.getElementById('app')! }));
