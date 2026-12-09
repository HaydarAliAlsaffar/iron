// Multi-window: a chrome hears only its own window's events. Tauri's event bus cannot promise that (a
// listener names its own target, so any webview could ask for another chrome's events), so a chrome gets
// no event listening at all: it hands Iron one Channel (`chrome_events`) and Iron sends that chrome's
// events there only. The popover keeps Tauri's bus, for events sent to it. Every listener in this
// bundle goes through here.
import { Channel, invoke } from '@tauri-apps/api/core';
import { listen as apiListen, type EventCallback, type Event, type UnlistenFn } from '@tauri-apps/api/event';

const label = (window as unknown as { __TAURI_INTERNALS__: { metadata: { currentWebview: { label: string } } } }).__TAURI_INTERNALS__.metadata.currentWebview.label;

type Msg = { event: string; payload: unknown };
const handlers = new Map<string, Set<EventCallback<unknown>>>();
let ready: Promise<void> | null = null;

function channel(): Promise<void> {
  if (!ready) {
    const ch = new Channel<Msg>();
    ch.onmessage = (m) => {
      for (const h of [...(handlers.get(m.event) ?? [])]) {
        try {
          h({ event: m.event, id: 0, payload: m.payload } as Event<unknown>);
        } catch (e) {
          console.error(e);
        }
      }
    };
    ready = invoke<void>('chrome_events', { channel: ch });
  }
  return ready;
}

export async function listen<T>(event: string, handler: EventCallback<T>): Promise<UnlistenFn> {
  if (label === 'overlay') {
    return apiListen<T>(event, handler, { target: { kind: 'Webview', label } });
  }
  const h = handler as EventCallback<unknown>;
  let set = handlers.get(event);
  if (!set) handlers.set(event, (set = new Set()));
  set.add(h);
  await channel();
  return () => {
    handlers.get(event)?.delete(h);
  };
}
