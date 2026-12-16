/** Shortcut labels in the platform's own notation. The bindings themselves use Mod / metaKey||ctrlKey. */
export const isMac = /Mac|iPhone|iPad/.test(navigator.platform || navigator.userAgent);

export const KEYS = isMac
  ? { newSql: "⌘T", run: "⌘↵", script: "⇧⌘↵", stop: "⌘." }
  : { newSql: "Ctrl+T", run: "Ctrl+Enter", script: "Ctrl+Shift+Enter", stop: "Ctrl+." };
