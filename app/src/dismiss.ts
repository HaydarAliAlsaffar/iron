// How a popover closes: Escape, a press outside it, and (for 'all') the window losing focus, which
// a click on the page does. 'none': only the popover's own buttons close it. Used by the chrome (the
// popover's button counts as inside) and by the popover webview (its own box counts as inside).
// `viaKey`: it was Escape, so the keyboard should go back to the button.
export type Dismiss = 'none' | 'chrome' | 'all';

export function watchDismiss(mode: Dismiss, inside: (t: Node) => boolean, close: (viaKey: boolean) => void): () => void {
  if (mode === 'none') return () => {};
  const keys = (e: KeyboardEvent) => {
    if (e.key === 'Escape') {
      e.preventDefault();
      close(true);
    }
  };
  const down = (e: PointerEvent) => {
    if (!inside(e.target as Node)) close(false);
  };
  // Not in the first moments: a native menu closing (the shield's log item opens this) can blur the window.
  const born = Date.now();
  const blur = () => mode === 'all' && Date.now() - born > 700 && close(false);
  addEventListener('keydown', keys);
  addEventListener('pointerdown', down, true);
  addEventListener('blur', blur);
  return () => {
    removeEventListener('keydown', keys);
    removeEventListener('pointerdown', down, true);
    removeEventListener('blur', blur);
  };
}
